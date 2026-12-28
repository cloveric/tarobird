//! OMP's Fast, Ultrafast and Slow modes.
use std::cell::OnceCell;

use tb_config::settings_write::assert_settings_write_active;
use tb_engine_api::SettingsCancellation;
use tb_engine_api::{ObservedSpeed, SetSpeed, SpeedFailure, SpeedTier};
use tb_js::json::ValueExt;
use tb_js::time::now_ms;
use tb_js::{JsError, Res, Value, obj, re};
use tb_protocol::speed::normalize_omp_service_tier;

use super::types::Worker;
use super::wire::{is_omp_state_busy, omp_fast_mode_supported, omp_model_service_tiers, omp_speed_model};
use super::*;
use crate::omp_rpc_client::{OMP_RPC_COMMAND_ERROR, QUICK_COMMAND_TIMEOUT_MS};

type Changed = Result<(), SpeedFailure>;

fn failed(error: &'static str) -> SpeedFailure {
    SpeedFailure { error, detail: None }
}

fn failed_with(error: &'static str, detail: impl Into<String>) -> SpeedFailure {
    SpeedFailure { error, detail: Some(detail.into()) }
}

fn saved_tier(tier: SpeedTier) -> Option<Value> {
    Some(Value::from(tier.as_str()))
}

/// One change of the speed of a live session.
struct SpeedChange<'a> {
    adapter: &'a OmpRpcAdapter,
    session_id: &'a str,
    worker: &'a Worker,
    cancel: Option<&'a SettingsCancellation>,
    opening_model: Option<String>,
    /// What the caller wants called when the change has gone through or failed.
    commit: OnceCell<Option<Box<dyn FnOnce()>>>,
}

impl Drop for SpeedChange<'_> {
    fn drop(&mut self) {
        if let Some(end) = self.commit.take().flatten() {
            end();
        }
    }
}

impl SpeedChange<'_> {
    fn assert_active(&self) -> Res {
        assert_settings_write_active(self.cancel)
    }

    /// Milliseconds that one more command may take.
    fn command_budget(&self) -> Res<Option<u64>> {
        self.assert_active()?;
        let left = self.cancel.and_then(|cancel| cancel.deadline_at).map(|deadline| (deadline - now_ms()).max(1) as u64);
        Ok(Some(left.unwrap_or(QUICK_COMMAND_TIMEOUT_MS).min(QUICK_COMMAND_TIMEOUT_MS)))
    }

    // Dedicated Fast/Slow RPCs are independent of prompt streaming. Ultrafast
    // uses a prompt whose command_output would mix into a running answer.
    fn can_change_during_run(&self) -> bool {
        let state = self.worker.state();
        state.bool_prop("isCompacting") != Some(true)
    }

    fn is_available(&self) -> bool {
        self.adapter.live_worker(self.session_id).is_some_and(|current| Rc::ptr_eq(&current, self.worker))
    }

    fn model_matches(&self) -> bool {
        self.opening_model == omp_speed_model(&self.worker.state())
    }

    async fn refresh(&self) -> Res {
        let state = self.worker.client.get_state(self.command_budget()?).await?;
        self.worker.set_state(state);
        Ok(())
    }

    fn begin_live_commit(&self) -> Res<Option<u64>> {
        let budget = self.command_budget()?;
        if !self.can_change_during_run() {
            return Err(JsError::new("speed_session_busy"));
        }
        if !self.is_available() {
            return Err(JsError::new("speed_session_unavailable"));
        }
        if !self.model_matches() {
            return Err(JsError::new("speed_conflict"));
        }
        // Native commands cannot be recalled after submission. The gateway must
        // distinguish losing that acknowledgement from a pre-commit timeout.
        self.commit.get_or_init(|| self.cancel.and_then(|cancel| cancel.on_commit_start.as_ref()).map(|start| start()));
        Ok(budget)
    }

    /// Asks OMP for the tier and checks that it took effect.
    async fn apply(&self, tier: SpeedTier) -> Res<Changed> {
        let client = &self.worker.client;
        let before = self.worker.state();
        let is_on = |state: &Value, key: &str| state.bool_prop(key) == Some(true);
        let model_tiers = omp_model_service_tiers(&before).unwrap_or_default();
        let offers = |tier: &str| model_tiers.iter().any(|offered| offered == tier);
        match tier {
            SpeedTier::Priority => {
                const UNAVAILABLE: &str = "Fast mode is unavailable for the current model.";
                match omp_fast_mode_supported(&before) {
                    Some(false) => return Ok(Err(failed_with("speed_model_unsupported", UNAVAILABLE))),
                    None if model_tiers.is_empty() && before.prop("fastModeEnabled").is_some() => {
                        return Ok(Err(failed_with("speed_model_unsupported", UNAVAILABLE)));
                    }
                    None if !model_tiers.is_empty() && !offers("priority") => return Ok(Err(failed_with("speed_tier_unsupported", UNAVAILABLE))),
                    _ => {}
                }
                client.set_fast_mode(true, self.begin_live_commit()?).await?;
            }
            SpeedTier::Ultrafast => {
                if !offers("ultrafast") {
                    let error = if model_tiers.is_empty() { "speed_model_unsupported" } else { "speed_tier_unsupported" };
                    return Ok(Err(failed_with(error, "The current model does not offer the Ultrafast service tier.")));
                }
                let answer = client.get_available_commands(self.command_budget()?).await?;
                self.worker.set_builtin_commands(answer.arr_prop("commands"));
                if self.worker.has_builtin_command("ultrafast") != Some(true) {
                    return Ok(Err(failed_with("speed_unsupported", "This OMP version does not offer the /ultrafast command.")));
                }
                self.refresh().await?;
                if self.worker.active_turn.borrow().is_some() || is_omp_state_busy(&self.worker.state()) {
                    return Ok(Err(failed("speed_session_busy")));
                }
                let applied = run_local_builtin_speed_command(self.worker, "/ultrafast on", self.begin_live_commit()?).await;
                self.assert_active()?;
                let output = match applied {
                    Ok(output) => output,
                    Err(failure) => return Ok(Err(failure)),
                };
                // The state booleans are identical for Priority and Ultrafast.
                if !re!(r"\bultrafast mode enabled\b", "i").test(&output) {
                    return Ok(Err(failed_with("speed_apply_failed", "OMP did not confirm that Ultrafast was selected.")));
                }
            }
            SpeedTier::Flex => {
                if before.bool_prop("slowModeSupported") == Some(false) {
                    return Ok(Err(failed_with("speed_model_unsupported", "Slow mode is unavailable for the current model.")));
                }
                client.set_slow_mode(true, self.begin_live_commit()?).await?;
            }
            // Explicit off ("default") or follow default (""): turn off both fast and slow cleanly.
            _ => {
                if is_on(&before, "fastModeEnabled") {
                    client.set_fast_mode(false, self.begin_live_commit()?).await?;
                }
                if is_on(&before, "slowModeEnabled") {
                    if is_on(&before, "fastModeEnabled") {
                        self.refresh().await?;
                    }
                    client.set_slow_mode(false, self.begin_live_commit()?).await?;
                }
            }
        }
        self.refresh().await?;
        self.assert_active()?;
        if !self.is_available() {
            return Ok(Err(failed("speed_session_unavailable")));
        }
        if !self.model_matches() {
            return Ok(Err(failed("speed_conflict")));
        }

        let after = self.worker.state();
        // What was on must be reported off; what was not only must not be on.
        let is_off = |key: &str| {
            let now = after.bool_prop(key);
            if is_on(&before, key) { now == Some(false) } else { now != Some(true) }
        };
        let confirmed = match tier {
            SpeedTier::Priority | SpeedTier::Ultrafast => is_on(&after, "fastModeEnabled") && is_on(&after, "fastModeActive"),
            SpeedTier::Flex => is_on(&after, "slowModeEnabled") && !is_on(&after, "fastModeActive"),
            _ => ["fastModeActive", "fastModeEnabled", "slowModeEnabled"].into_iter().all(is_off),
        };
        if confirmed { Ok(Ok(())) } else { Ok(Err(failed_with("speed_apply_failed", "OMP did not confirm that the requested speed took effect."))) }
    }
}

/// Runs a command that OMP answers itself, without a model, and returns what
/// it printed.
async fn run_local_builtin_speed_command(worker: &Worker, command: &str, timeout_ms: Option<u64>) -> Result<String, SpeedFailure> {
    let (outputs, notices) = (Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new())));
    let (printed, noticed) = (outputs.clone(), notices.clone());
    let listener = worker.client.on_event(move |event| {
        let text = |key: &str| event.str_prop(key).map(str::to_owned);
        match event.str_prop("type") {
            Some("command_output") => printed.borrow_mut().extend(text("text").or_else(|| text("output"))),
            Some("notice") => noticed.borrow_mut().extend(text("message")),
            _ => {}
        }
    });
    let answer = worker.client.command(obj! { "type": "prompt", "message": command }, timeout_ms).await;
    listener.off();
    let answer = answer.map_err(|error| failed_with("speed_apply_failed", error.message()))?;
    let all: Vec<String> = outputs.take().into_iter().chain(notices.take()).collect();
    let combined = trim(&all.join(" ")).to_owned();
    if answer.data.and_then(|data| data.bool_prop("agentInvoked")) != Some(false) {
        let detail = if combined.is_empty() { "OMP did not execute the speed command locally.".to_owned() } else { combined };
        return Err(failed_with("speed_apply_failed", detail));
    }
    if re!("unavailable|does not offer|no service-tier", "i").test(&combined) {
        return Err(failed_with("speed_tier_unsupported", combined));
    }
    Ok(combined)
}

fn speed_failure(error: &JsError) -> SpeedFailure {
    let message = error.message();
    if let Some(code) = SPEED_ERRORS.iter().find(|code| **code == message) {
        return failed(code);
    }
    let code = match () {
        () if !error.is(OMP_RPC_COMMAND_ERROR) => "speed_apply_failed",
        () if re!("unknown command", "i").test(message) => "speed_unsupported",
        () if re!("unavailable for the current model", "i").test(message) => "speed_model_unsupported",
        () => "speed_apply_failed",
    };
    failed_with(code, message)
}

/// `speedErrorSchema`
const SPEED_ERRORS: [&str; 9] = [
    "speed_unsupported",
    "speed_conflict",
    "speed_tier_unsupported",
    "speed_model_unsupported",
    "speed_config_unreadable",
    "speed_engine_changed",
    "speed_session_busy",
    "speed_session_unavailable",
    "speed_apply_failed",
];

impl OmpRpcAdapter {
    /// Best-effort state sync after a native slash command.
    pub(super) async fn sync_observed_speed_after_command(&self, worker: &Worker, command_output: &str, conversation_key: Option<&str>) {
        let Ok(state) = worker.client.get_state(None).await else { return };
        worker.set_state(state.clone());
        let truthy = |key: &str| state.prop(key).is_some_and(ValueExt::truthy);
        let tier = if truthy("slowModeEnabled") {
            SpeedTier::Flex
        } else if !truthy("fastModeEnabled") {
            SpeedTier::Default
        } else if re!(r"ultrafast\s+mode\s+enabled", "i").test(command_output) {
            SpeedTier::Ultrafast
        } else if re!(r"fast\s+mode\s+enabled", "i").test(command_output) || worker.active_speed_tier.get() != Some(SpeedTier::Ultrafast) {
            SpeedTier::Priority
        } else {
            SpeedTier::Ultrafast
        };
        worker.active_speed_tier.set(Some(tier));
        let store = &self.0.store;
        let _ = store.set_record(&worker.session_key, vec![("serviceTier", saved_tier(tier))]).await;
        if let Some(key) = conversation_key.filter(|key| !key.is_empty() && *key != worker.session_key) {
            let _ = store.set_record(key, vec![("serviceTier", saved_tier(tier))]).await;
        }
    }

    fn build_observed_speed_state(worker: &Worker) -> ObservedSpeed {
        let state = worker.state();
        let service_tiers = omp_model_service_tiers(&state);
        let offers = |tier: &str| service_tiers.as_ref().is_some_and(|tiers| tiers.iter().any(|offered| offered == tier));
        let fast_mode_supported = omp_fast_mode_supported(&state);
        let flag = |key: &str| state.bool_prop(key);
        let (fast_enabled, fast_active, slow_enabled) = (flag("fastModeEnabled"), flag("fastModeActive"), flag("slowModeEnabled"));
        let mut configured = worker.active_speed_tier.get().unwrap_or(SpeedTier::Follow);
        let mut effective = SpeedTier::Default;
        let mut effective_status = "off";
        let mut reason_code = None;

        if fast_enabled == Some(true) && !matches!(configured, SpeedTier::Ultrafast | SpeedTier::Flex) {
            configured = SpeedTier::Priority;
        }
        if fast_active == Some(true) {
            // Provider-enforced Fast can remain active with the session toggle off.
            let ultrafast = fast_enabled == Some(true) && configured == SpeedTier::Ultrafast && offers("ultrafast");
            effective = if ultrafast { SpeedTier::Ultrafast } else { SpeedTier::Priority };
            effective_status = "active";
        } else if slow_enabled == Some(true) {
            if configured == SpeedTier::Follow {
                configured = SpeedTier::Flex;
            }
            effective = SpeedTier::Flex;
            effective_status = "active";
        } else if state.prop("fastModeActive").is_none() && fast_enabled != Some(false) && slow_enabled != Some(false) {
            effective_status = "unverified";
            reason_code = Some("cli_capability_unavailable");
        } else if !matches!(configured, SpeedTier::Follow | SpeedTier::Default) {
            effective_status = "fallback";
            let priority_supported = fast_mode_supported.unwrap_or_else(|| offers("priority"));
            let slow_supported = state.prop("slowModeSupported").is_some_and(ValueExt::truthy);
            let chosen_supported = match configured {
                SpeedTier::Priority => priority_supported,
                SpeedTier::Ultrafast => offers("ultrafast"),
                _ => slow_supported,
            };
            reason_code = Some(match () {
                () if chosen_supported => "session_fallback",
                () if priority_supported || offers("ultrafast") || slow_supported => "tier_unsupported_for_model",
                () => "model_unsupported",
            });
        }

        let cost = state.prop("model").and_then(|model| model.obj_prop("serviceTierCost"));
        ObservedSpeed {
            live: true,
            model: omp_speed_model(&state),
            configured: Some(configured),
            effective: Some(effective),
            effective_status: Some(effective_status),
            reason_code: reason_code.map(str::to_owned),
            service_tier_cost: cost.map(|cost| cost.iter().filter_map(|(tier, cost)| Some((tier.clone(), cost.as_f64()?))).collect()),
            slow_mode_supported: flag("slowModeSupported"),
            slow_mode_scope: state.str_prop("slowModeScope").map(str::to_owned),
            fast_mode_supported,
            fast_mode_enabled: fast_enabled,
            fast_mode_active: fast_active,
            slow_mode_enabled: slow_enabled,
            supports_ultrafast_command: worker.has_builtin_command("ultrafast"),
            supports_fast_command: worker.has_builtin_command("fast"),
            busy: Some(worker.active_turn.borrow().is_some() || is_omp_state_busy(&state)),
            service_tiers,
            ..ObservedSpeed::default()
        }
    }

    pub(super) async fn read_speed_state(&self, session_id: Option<&str>, conversation_key: Option<&str>) -> Res<Option<ObservedSpeed>> {
        if self.0.destroyed.get() {
            return Ok(None);
        }
        let session_id = session_id.filter(|id| !id.is_empty());
        if let Some(worker) = session_id.and_then(|id| self.live_worker(id)) {
            if worker.active_turn.borrow().is_none() {
                // Keep the last observed worker state when a transient read fails.
                if let Ok(state) = worker.client.get_state(None).await {
                    worker.set_state(state);
                }
                let is_unknown = worker.builtin_commands.borrow().is_none();
                if is_unknown && let Ok(answer) = worker.client.get_available_commands(None).await {
                    worker.set_builtin_commands(answer.arr_prop("commands"));
                }
            }
            return Ok(Some(Self::build_observed_speed_state(&worker)));
        }
        let mut record = None;
        for key in [session_id, conversation_key.filter(|key| !key.is_empty())].into_iter().flatten() {
            if record.is_none() {
                record = self.0.store.get_record(key).await?;
            }
        }
        let tier = record.and_then(|record| SpeedTier::from_name(record.service_tier().filter(|tier| !tier.is_empty())?));
        Ok(tier.map(|tier| ObservedSpeed { live: false, configured: Some(tier), ..ObservedSpeed::default() }))
    }

    pub(super) async fn change_speed_state(self, session_id: Option<String>, input: SetSpeed) -> Res<Result<ObservedSpeed, SpeedFailure>> {
        let cancel =
            input.cancel.map(|cancel| SettingsCancellation { signal: cancel.signal, deadline_at: cancel.deadline_at, on_commit_start: cancel.on_commit_start });
        let cancel = cancel.as_ref();
        assert_settings_write_active(cancel)?;
        if self.0.destroyed.get() {
            return Ok(Err(failed("speed_session_unavailable")));
        }
        let tier = match input.tier {
            SpeedTier::Follow => SpeedTier::Follow,
            tier => match normalize_omp_service_tier(Some(&Value::from(tier.as_str()))) {
                Some(tier) => tier,
                None => return Ok(Err(failed("speed_tier_unsupported"))),
            },
        };
        let session_id = session_id.filter(|id| !id.is_empty());
        let conversation_key = input.conversation_key.filter(|key| !key.is_empty());
        let persist_keys: IndexSet<String> = session_id.clone().into_iter().chain(conversation_key).collect();
        let persist_keys: Vec<String> = persist_keys.into_iter().collect();
        let persist = async || {
            let service_tier = (tier != SpeedTier::Follow).then_some(tier.as_str());
            self.0.store.set_service_tier(&persist_keys, service_tier, cancel.cloned()).await
        };

        let live = session_id.as_deref().and_then(|id| Some((id, self.live_worker(id)?)));
        let Some((session_id, worker)) = live else {
            persist().await?;
            return Ok(Ok(ObservedSpeed { live: false, configured: Some(tier), ..ObservedSpeed::default() }));
        };
        let mut change = SpeedChange { adapter: &self, session_id, worker: &worker, cancel, opening_model: None, commit: OnceCell::new() };
        let refreshed = change.refresh().await;
        change.assert_active()?;
        if refreshed.is_err() {
            return Ok(Err(failed("speed_session_unavailable")));
        }
        if !change.can_change_during_run() {
            return Ok(Err(failed("speed_session_busy")));
        }
        if !change.is_available() {
            return Ok(Err(failed("speed_session_unavailable")));
        }
        change.opening_model = omp_speed_model(&worker.state());
        if input.expected_model.is_some_and(|expected| !expected.is_empty() && change.opening_model.as_ref() != Some(&expected)) {
            return Ok(Err(failed("speed_conflict")));
        }

        let applied = match change.apply(tier).await {
            Ok(Ok(())) => persist().await,
            Ok(Err(failure)) => return Ok(Err(failure)),
            Err(error) => Err(error),
        };
        if let Err(error) = applied {
            change.assert_active()?;
            return Ok(Err(speed_failure(&error)));
        }
        worker.active_speed_tier.set((tier != SpeedTier::Follow).then_some(tier));
        worker.launch_speed_pending.set(false);
        Ok(Ok(Self::build_observed_speed_state(&worker)))
    }
}
