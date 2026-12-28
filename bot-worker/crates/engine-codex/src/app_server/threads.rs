//! Starting and resuming threads, their search MCP and their speed.
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use tb_engine_api::{AppPlatformTools, ObservedSpeed, SpeedTier};
use tb_engine_kit::usage_pricing::CodexPricing;
use tb_js::json::ValueExt;
use tb_js::{Map, Promise, Res, Value, bail, json, obj};
use tb_protocol::approval_mode::ApprovalMode;
use tb_protocol::speed::normalize_codex_service_tier;
use tb_state::logical_session::is_logical_session_id;

use super::errors::{
    self, NO_CODEX_THREAD, is_active_writer_conflict, is_unsupported_service_tier_param, says_thread_archived, says_thread_gone, thread_archived,
    thread_missing,
};
use super::process::{PreInputHooks, RuntimeOptions};
use super::readers::{ModelSettings, trimmed};
use super::rpc::RequestOptions;
use super::{CodexAppServerAdapter, ThreadSpeed, next_turn};
use tb_media::native_search_mcp::{NativeSearchMcpPlan, codex_managed_search_config, search_mcp_blocks_managed, search_mcp_entries};

const SEARCH_CONFIG_READ_TIMEOUT_MS: u64 = 5_000;
const WAKE_ON_AGENT_MESSAGES: &str = "features.wake_on_agent_messages";

/// What to do about a thread Codex no longer has.
///
/// `Start` is for a turn or for setting up a new goal: a chat without a thread
/// gets one and the caller publishes its id. A bound thread that is gone took
/// the chat's context with it, so it is reported, never replaced, unless it had
/// received nothing yet. Starting over is the user's decision (/reset). `Fail`
/// is for anything that reads or changes what already exists on the thread: it
/// never starts one, because a thread started for a query is bound to nothing,
/// stays in Codex's history, and answers as if the chat had no goal.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WhenGone {
    Start,
    Fail,
}

fn wants_wake(tools: Option<&AppPlatformTools>) -> bool {
    tools.is_some_and(|tools| tools.codex_background_artifacts.is_some())
}

impl CodexAppServerAdapter {
    pub(super) fn current_search_plan(&self) -> Option<NativeSearchMcpPlan> {
        self.search_plan.borrow().as_ref().filter(|(generation, _)| *generation == self.child_generation.get()).map(|(_, plan)| plan.clone())
    }

    /// The thread's sandbox, when this Bot has its own configuration.
    pub(super) fn sandbox_mode(&self) -> Option<&'static str> {
        let is_bypass = self.current_approval_mode.get() == ApprovalMode::Bypass;
        self.config_path.as_ref().map(|_| if is_bypass { "danger-full-access" } else { "workspace-write" })
    }

    /// Thread-scoped overrides adding the managed search MCP, unless the
    /// effective configuration already has a search MCP or disabled one. A
    /// failed config/read cannot rule out a duplicate, so it adds nothing.
    pub(super) fn managed_search_config(&self, cwd: &str) -> Promise<Rc<Map<String, Value>>> {
        let Some(plan) = self.current_search_plan() else { return Promise::resolved(Rc::default()) };
        let key = format!("{}\0{cwd}", self.child_generation.get());
        let cached = self.search_thread_config.borrow().get(&key).cloned();
        if let Some(cached) = cached {
            return cached;
        }
        // Optional check: a short bound keeps a slow read from delaying the turn.
        let options =
            RequestOptions::within(self.thread_read_timeout_ms.min(SEARCH_CONFIG_READ_TIMEOUT_MS)).message("Codex app-server config/read timed out".to_owned());
        let read = self.request("config/read", json!({ "cwd": cwd, "includeLayers": false }), options);
        let (this, own_key) = (self.clone(), key.clone());
        let pending = Promise::start(async move {
            let Ok(read) = read.await else {
                this.search_thread_config.borrow_mut().remove(&own_key);
                tb_js::warn!("[search] Codex configuration unavailable; not adding the managed Search MCP.");
                return Ok(Rc::default());
            };
            let Some(config) = read.prop("config").filter(|config| config.is_object()) else { return Ok(Rc::default()) };
            let servers = config.prop("mcp_servers");
            if servers.is_some_and(|servers| !servers.is_null() && !servers.is_object()) || search_mcp_blocks_managed(&search_mcp_entries(servers)) {
                return Ok(Rc::default());
            }
            Ok(Rc::new(codex_managed_search_config(&plan)))
        });
        if !pending.is_settled() {
            self.search_thread_config.borrow_mut().insert(key, pending.clone());
        }
        pending
    }

    /// Ephemeral threads can run a different model and tier from the foreground.
    pub(super) fn side_pricing(result: &Value) -> CodexPricing {
        let tier = match result.prop("serviceTier") {
            Some(Value::Null) => Some(SpeedTier::Default),
            other => normalize_codex_service_tier(other),
        };
        match (trimmed(result, "model"), trimmed(result, "modelProvider"), tier) {
            (Some(model), Some(provider), Some(tier)) => CodexPricing { model: Some(model), provider: Some(provider), tier: Some(tier.as_str().to_owned()) },
            _ => CodexPricing::default(),
        }
    }

    /// What the tokens of a turn that starts now are priced by.
    pub(super) fn turn_pricing(&self, thread_id: &str, model: Option<&str>) -> CodexPricing {
        if let Some(side) = self.side_threads.borrow().get(thread_id) {
            return side.pricing.clone();
        }
        let current = self.current_model_settings.borrow();
        let of_thread = |models: &RefCell<HashMap<String, String>>| models.borrow().get(thread_id).cloned();
        let tier = self.thread_observed_speed.borrow().get(thread_id).map(|speed| speed.service_tier).or(current.service_tier);
        CodexPricing {
            model: model.map(str::to_owned).or_else(|| of_thread(&self.thread_baseline_model)).or_else(|| current.model.clone()),
            tier: tier.map(|tier| tier.as_str().to_owned()),
            provider: of_thread(&self.thread_provider),
        }
    }

    fn record_observed_thread_speed(&self, thread_id: &str, result: &Value, requested: Option<SpeedTier>) {
        match result.str_prop("modelProvider") {
            Some(provider) => self.thread_provider.borrow_mut().insert(thread_id.to_owned(), provider.to_owned()),
            None => self.thread_provider.borrow_mut().remove(thread_id),
        };
        let raw = result.prop("serviceTier");
        let observed = normalize_codex_service_tier(raw);
        if observed.is_none() && !raw.is_some_and(Value::is_null) {
            return;
        }
        let speed = ThreadSpeed { model: trimmed(result, "model"), service_tier: observed.unwrap_or(SpeedTier::Default), requested };
        self.thread_observed_speed.borrow_mut().insert(thread_id.to_owned(), speed);
    }

    /// A running app-server can be shared by long-lived goals and ordinary chats.
    /// Update foreground threads now. Idle threads catch up on their next use.
    pub(super) async fn apply_speed(&self, session_id: Option<&str>, tier: SpeedTier) -> ObservedSpeed {
        if self.initialize_promise.borrow().is_none() {
            return ObservedSpeed::default();
        }
        self.live_speed.set(Some(tier));
        self.speed_changes.borrow_mut().clear();
        let mut ids = self.active_turn_entries.borrow().clone();
        ids.extend(self.pending_turns.borrow().keys().cloned());
        ids.extend(self.goal_watchers.borrow().keys().cloned());
        ids.extend(session_id.map(str::to_owned));
        futures_util::future::join_all(ids.iter().map(|id| self.sync_thread_speed(id))).await;
        self.speed_state(session_id).unwrap_or_default()
    }

    fn requested_tier(&self) -> Option<SpeedTier> {
        self.live_speed.get().or(self.current_model_settings.borrow().service_tier).filter(|tier| *tier != SpeedTier::Follow)
    }

    /// The native update applies to subsequent turns, including autonomous goal
    /// continuations. Never interrupt or resubmit a turn or reprice its captured usage.
    async fn sync_thread_speed(&self, id: &str) {
        let Some(tier) = self.live_speed.get() else { return };
        if tier == SpeedTier::Follow || !self.loaded_threads.borrow().contains(id) || self.side_threads.borrow().contains_key(id) {
            return;
        }
        if self.thread_observed_speed.borrow().get(id).is_some_and(|speed| speed.requested == Some(tier) && speed.service_tier == tier) {
            return;
        }
        let existing = self.speed_changes.borrow().get(id).cloned();
        if let Some(change) = existing {
            let _ = change.await;
            return;
        }
        let method = "thread/settings/update";
        let request = self.request(method, json!({"threadId": id, "serviceTier": tier.as_str()}), RequestOptions::named(method, 1500));
        let (adapter, thread_id, generation) = (self.clone(), id.to_owned(), self.child_generation.get());
        let change = Promise::start(async move {
            // Old CLIs may reject this method. Keep the observed tier in that case
            // and allow normal startup with the saved config when the child is idle.
            if request.await.is_ok() && generation == adapter.child_generation.get() {
                adapter.confirm_thread_speed(&thread_id, tier);
            }
            Ok(())
        });
        self.speed_changes.borrow_mut().insert(id.to_owned(), change.clone());
        let _ = change.clone().await;
        let mut changes = self.speed_changes.borrow_mut();
        if changes.get(id).is_some_and(|current| current.same(&change)) {
            changes.remove(id);
        }
    }

    // A notification can arrive after the RPC timed out. Ignore stale settings,
    // side sessions and unrelated unsolicited changes.
    pub(super) fn confirm_thread_speed(&self, id: &str, tier: SpeedTier) {
        if self.live_speed.get() != Some(tier) || !self.loaded_threads.borrow().contains(id) || self.side_threads.borrow().contains_key(id) {
            return;
        }
        let model = self.thread_baseline_model.borrow().get(id).cloned();
        self.thread_observed_speed.borrow_mut().insert(id.to_owned(), ThreadSpeed { model, requested: Some(tier), service_tier: tier });
    }

    pub(super) fn speed_state(&self, session_id: Option<&str>) -> Option<ObservedSpeed> {
        let observed = session_id.and_then(|session_id| self.thread_observed_speed.borrow().get(session_id).cloned());
        let deferred = match self.live_speed.get() {
            Some(tier) => {
                session_id.is_some_and(|id| self.loaded_threads.borrow().contains(id))
                    && observed.as_ref().and_then(|state| state.requested).unwrap_or(SpeedTier::Follow) != tier
            }
            None => self.deferred_config_warning_key.borrow().is_some(),
        };
        if observed.is_none() && !deferred {
            return None;
        }
        let current = self.current_model_settings.borrow().clone();
        let requested = observed.as_ref().and_then(|observed| observed.requested).or(current.service_tier);
        let effective = observed.as_ref().map(|observed| observed.service_tier).or(current.service_tier).unwrap_or(SpeedTier::Default);
        let fallback = observed.is_some() && requested.is_some_and(|requested| requested != SpeedTier::Default && requested != effective);
        Some(ObservedSpeed {
            live: true,
            model: observed.and_then(|observed| observed.model).or(current.model),
            configured: Some(requested.unwrap_or(SpeedTier::Follow)),
            effective: Some(effective),
            effective_status: Some(match effective {
                _ if fallback => "fallback",
                SpeedTier::Default => "off",
                _ => "active",
            }),
            reason_code: if deferred { Some("worker_deferred") } else { fallback.then_some("session_fallback") }.map(str::to_owned),
            busy: deferred.then_some(true),
            ..ObservedSpeed::default()
        })
    }

    /// A thread request with the wanted service tier. An older CLI that does
    /// not know the field gets the same request without it.
    async fn request_with_tier(&self, method: &str, params: Value, tier: Option<SpeedTier>) -> Res<Value> {
        let options = RequestOptions::named(method, self.thread_read_timeout_ms).destroy_on_timeout();
        if let Some(tier) = tier.filter(|_| self.codex_supports_rpc_service_tier.get()) {
            let mut with_tier = params.clone();
            with_tier["serviceTier"] = tier.as_str().into();
            match self.request(method, with_tier, options.clone()).await {
                Err(error) if is_unsupported_service_tier_param(&error) => self.codex_supports_rpc_service_tier.set(false),
                answer => return answer,
            }
        }
        self.request(method, params, options).await
    }

    /// Records the loaded thread with the model and effort Codex reports for it.
    fn thread_loaded(&self, thread_id: &str, result: &Value) {
        self.loaded_threads.borrow_mut().insert(thread_id.to_owned());
        for (key, baseline, overridden) in [
            ("model", &self.thread_baseline_model, &self.thread_overridden_model),
            ("reasoningEffort", &self.thread_baseline_effort, &self.thread_overridden_effort),
        ] {
            match trimmed(result, key) {
                Some(value) => baseline.borrow_mut().insert(thread_id.to_owned(), value),
                None => baseline.borrow_mut().remove(thread_id),
            };
            overridden.borrow_mut().remove(thread_id);
        }
    }

    pub(super) async fn start_thread(&self, cwd: &str, app_tools: Option<&AppPlatformTools>) -> Res<String> {
        let mut config = Map::clone(&*self.managed_search_config(cwd).await?);
        if wants_wake(app_tools) {
            config.insert(WAKE_ON_AGENT_MESSAGES.to_owned(), true.into());
        }
        let requested_tier = self.requested_tier();
        let dynamic_tools = app_tools.map(|tools| {
            let tools = tools.definitions.iter();
            tools
                .map(|tool| json!({ "type": "function", "name": tool.name, "description": tool.description, "inputSchema": tool.input_schema }))
                .collect::<Vec<Value>>()
        });
        let params = obj! {
            "cwd": cwd,
            "sandbox" ?: self.sandbox_mode(),
            "config" ?: Some(config).filter(|config| !config.is_empty()),
            "approvalPolicy": "never",
            "experimentalRawEvents": false,
            "persistExtendedHistory": true,
            "dynamicTools" ?: dynamic_tools,
        };
        let result = self.request_with_tier("thread/start", params, requested_tier).await?;
        let Some(thread_id) = result.prop("thread").and_then(|thread| super::readers::text(Some(thread), "id")) else {
            bail!("codex app-server did not return a thread id");
        };
        self.record_observed_thread_speed(thread_id, &result, requested_tier);
        self.unused_threads.borrow_mut().insert(thread_id.to_owned());
        self.thread_loaded(thread_id, &result);
        if requested_tier != self.requested_tier() {
            self.sync_thread_speed(thread_id).await;
        }
        if let Some(tools) = app_tools {
            // A failed capability receipt must not lose a newly created session. The
            // next is_registered check selects the compatible prompt for that thread.
            if wants_wake(app_tools) {
                self.wake_enabled_threads.borrow_mut().insert(thread_id.to_owned());
            }
            let _ = (tools.register)(thread_id.to_owned()).await;
        }
        Ok(thread_id.to_owned())
    }

    pub(super) async fn ensure_thread_loaded(&self, thread_id: &str, cwd: &str, enable_wake: bool) -> Res<String> {
        if self.loaded_threads.borrow().contains(thread_id) {
            self.sync_thread_speed(thread_id).await;
            return Ok(thread_id.to_owned());
        }
        let request_generation = self.child_generation.get();
        // A history or goal read may be the first caller to load a saved thread.
        // Native warm resumes ignore config overrides; apply this at the first load.
        let enable_wake = enable_wake
            || match &self.has_app_tool_registration {
                Some(is_registered) => is_registered(thread_id.to_owned()).await.unwrap_or(false),
                None => false,
            };
        // Codex can prefer persisted thread settings to the app-server's startup
        // config. Supply the running Bot's explicit choices again at resume.
        let settings = self.current_model_settings.borrow().clone();
        let previous = self.thread_observed_speed.borrow().get(thread_id).map(|speed| speed.service_tier);
        let requested_tier = self.requested_tier();
        let resume_tier = if requested_tier.is_none() && previous.is_some_and(|tier| tier != SpeedTier::Default) {
            // Replacing an older per-thread override must preserve a non-standard
            // user default when the Bot switches back to following the CLI.
            let defaults = tb_engine_kit::user_defaults::load_codex_user_defaults(&self.child_env).await;
            Some(normalize_codex_service_tier(defaults.service_tier.map(Value::from).as_ref()).unwrap_or(SpeedTier::Default))
        } else {
            requested_tier
        };
        let mut config = Map::clone(&*self.managed_search_config(cwd).await?);
        if enable_wake {
            config.insert(WAKE_ON_AGENT_MESSAGES.to_owned(), true.into());
        }
        if let Some(effort) = settings.effort.as_ref().filter(|effort| !effort.is_empty()) {
            config.insert("model_reasoning_effort".to_owned(), effort.as_str().into());
        }
        let params = obj! {
            "threadId": thread_id,
            // A resumed thread can retain its former full-access sandbox.
            "sandbox" ?: self.sandbox_mode(),
            "model" ?: settings.model.as_ref(),
            "config" ?: Some(config).filter(|config| !config.is_empty()),
            "approvalPolicy": "never",
            "excludeTurns": true,
        };
        let result = match self.request_with_tier("thread/resume", params, resume_tier).await {
            Ok(result) => result,
            Err(error) if is_active_writer_conflict(&error) => {
                return Err(self.describe_active_writer_conflict(thread_id, error, request_generation).await);
            }
            Err(error) => return Err(error),
        };
        let Some(resumed) = result.prop("thread").and_then(|thread| super::readers::text(Some(thread), "id")) else {
            bail!("codex app-server could not resume thread {thread_id}");
        };
        if enable_wake {
            self.wake_enabled_threads.borrow_mut().insert(resumed.to_owned());
        }
        self.record_observed_thread_speed(resumed, &result, requested_tier);
        self.resumed_threads.borrow_mut().insert(resumed.to_owned());
        self.unused_threads.borrow_mut().remove(resumed);
        self.thread_loaded(resumed, &result);
        if requested_tier != self.requested_tier() {
            self.sync_thread_speed(resumed).await;
        }
        Ok(resumed.to_owned())
    }

    async fn resolve_thread_for_message(&self, thread_id: &str, cwd: &str, app_tools: Option<&AppPlatformTools>, when_gone: WhenGone) -> Res<String> {
        let load = async {
            let enable_wake = match app_tools {
                Some(tools) if wants_wake(app_tools) && !self.loaded_threads.borrow().contains(thread_id) => {
                    (tools.is_registered)(thread_id.to_owned()).await?
                }
                _ => false,
            };
            self.ensure_thread_loaded(thread_id, cwd, enable_wake).await
        };
        match load.await {
            Err(error) if says_thread_gone(error.message()) => {
                if when_gone == WhenGone::Fail || !self.unused_threads.borrow().contains(thread_id) {
                    return Err(thread_missing(thread_id, error.message()));
                }
                let replacement = self.start_thread(cwd, app_tools).await?;
                self.unused_threads.borrow_mut().remove(thread_id);
                Ok(replacement)
            }
            Err(error) if says_thread_archived(error.message()) => Err(thread_archived(thread_id, error.message())),
            resolved => resolved,
        }
    }

    pub(super) async fn resolve_thread_for_message_with_retry(
        &self,
        session_id: &str,
        runtime_options: &RuntimeOptions,
        cwd: &str,
        app_tools: Option<&AppPlatformTools>,
        when_gone: WhenGone,
        hooks: Option<&PreInputHooks>,
    ) -> Res<String> {
        let resolve = || async {
            if !is_logical_session_id(session_id) {
                return self.resolve_thread_for_message(session_id, cwd, app_tools, when_gone).await;
            }
            if when_gone == WhenGone::Fail {
                bail!("{NO_CODEX_THREAD}");
            }
            self.start_thread(cwd, app_tools).await
        };
        self.retry_thread_read_after_timeout(runtime_options, hooks, resolve).await
    }

    pub(super) async fn retry_thread_read_after_timeout<T, F: Future<Output = Res<T>>>(
        &self,
        runtime_options: &RuntimeOptions,
        hooks: Option<&PreInputHooks>,
        operation: impl Fn() -> F,
    ) -> Res<T> {
        let error = match operation().await {
            Err(error) if errors::is_thread_read_timeout(&error) => error,
            done => return done,
        };
        // The destroy the request itself queued goes first.
        next_turn().await;
        // The destroy below rejects every pending turn with the generic "Adapter
        // destroyed"; for the turn that actually hit the read timeout that hides
        // the diagnosable cause. Pass the real reason so those rejections keep it.
        drop(self.shut_down(errors::timed_out_generation(&error), Some(error.message())));
        let hooks = hooks.cloned().unwrap_or_default();
        hooks.assert_before_input_commit()?;
        if let Err(error) = self.ensure_initialized(runtime_options, hooks.before_child_spawn.clone()).await {
            hooks.startup_failed(&error)?;
            return Err(error);
        }
        hooks.assert_before_input_commit()?;
        operation().await
    }

    /// The Bot's own model and effort, as the running child was started with.
    pub(super) fn current_settings(&self) -> ModelSettings {
        let current = self.current_model_settings.borrow();
        (current.model.clone(), current.effort.clone())
    }
}
