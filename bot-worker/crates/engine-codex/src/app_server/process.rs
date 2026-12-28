//! The shared child: its options, start, `initialize`, idling and end.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::{SpeedTier, UserMessageInput, errors};
use tb_engine_kit::command_invocation::build_command_invocation;
use tb_engine_kit::engine_children::EngineChildren;
use tb_engine_kit::{ChildProcess, KillOptions, Platform, Signal, SpawnOptions, Utf8Decoder, kill_process_tree};
use tb_js::json::{ValueExt, stringify};
use tb_js::string::{len16, trim};
use tb_js::{Deferred, JsError, Promise, Res, bail, json, obj};
use tb_protocol::approval_mode::{ApprovalMode, DEFAULT_APPROVAL_MODE, normalize_approval_mode};
use tb_protocol::speed::normalize_codex_service_tier;

use super::rpc::RequestOptions;
use super::{CODEX_APP_SERVER_INITIALIZE_TIMEOUT_MS, CODEX_APP_SERVER_WAIT_FOR_IDLE_TIMEOUT_MS, CodexAppServerAdapter, ModelConfig, next_turn, readers};
use crate::read_config_for_execution;
use tb_config::custom_catalog_max::is_custom_codex_max;

const MAX_LINE_BUFFER: usize = 1024 * 1024;
const MAX_PROTOCOL_LINE_BUFFER: usize = 64 * 1024 * 1024;

/// What one operation wants the child to run with.
#[derive(Clone)]
pub(super) struct RuntimeOptions {
    pub approval_mode: ApprovalMode,
    pub effort: Option<String>,
    pub model: Option<String>,
    pub service_tier: Option<SpeedTier>,
    pub initialize_args: Vec<String>,
    pub initialize_key: String,
}

/// Guards of a turn whose input was not handed over yet.
#[derive(Clone, Default)]
pub(super) struct PreInputHooks {
    pub before_child_spawn: Option<Rc<dyn Fn() -> Res>>,
    pub before_input_commit: Option<Rc<dyn Fn() -> Res>>,
    pub on_startup_failure: Option<Rc<dyn Fn(&JsError) -> Res>>,
}

impl PreInputHooks {
    pub fn of(input: &UserMessageInput) -> Self {
        Self {
            before_child_spawn: input.assert_before_child_spawn.clone(),
            before_input_commit: input.assert_before_input_commit.clone(),
            on_startup_failure: input.on_pre_input_startup_failure.clone(),
        }
    }

    pub fn assert_before_input_commit(&self) -> Res {
        self.before_input_commit.as_ref().map_or(Ok(()), |check| check())
    }

    /// The receiver may throw an error that takes the place of `error`.
    pub fn startup_failed(&self, error: &JsError) -> Res {
        match &self.on_startup_failure {
            Some(report) if !error.is(errors::RECEIPT_DEFERRED) => report(error),
            _ => Ok(()),
        }
    }
}

/// The process id, unless there is none to signal (a start that failed, or a fake).
pub(super) fn real_pid(child: &ChildProcess) -> Option<u32> {
    child.pid().filter(|pid| *pid != 0)
}

impl CodexAppServerAdapter {
    /// `committed` is the `(model, effort)` the turn was admitted with.
    pub(super) async fn load_runtime_options(&self, committed: Option<&readers::ModelSettings>) -> Res<RuntimeOptions> {
        let set = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
        let named = |value: Option<&str>| value.map(trim).filter(|value| !value.is_empty()).map(str::to_owned);
        let mut args = vec!["app-server".to_owned()];
        let mut option = |value: String| args.extend(["-c".to_owned(), value]);
        let Some(config_path) = &self.config_path else {
            let effort = committed.and_then(|(_, effort)| set(effort));
            let model = committed.and_then(|(model, _)| named(model.as_deref()));
            if let Some(effort) = effort.as_ref().filter(|effort| !is_custom_codex_max(model.as_deref(), Some(effort))) {
                option(format!("model_reasoning_effort=\"{effort}\""));
            }
            return Ok(RuntimeOptions {
                approval_mode: ApprovalMode::Normal,
                initialize_key: stringify(&obj! { "approvalMode": "normal", "effort" ?: effort.as_ref() }),
                effort,
                model,
                service_tier: None,
                initialize_args: args,
            });
        };

        let parsed = read_config_for_execution(config_path, Some(&self.child_env)).await?;
        let approval_mode = normalize_approval_mode(parsed.prop("approvalMode")).unwrap_or(DEFAULT_APPROVAL_MODE);
        let (model, effort) = match committed {
            Some((model, effort)) => (named(model.as_deref()), set(effort)),
            None => (named(parsed.str_prop("model")), parsed.str_prop("effort").map(str::to_owned)),
        };
        let service_tier = normalize_codex_service_tier(parsed.prop("codexServiceTier"));
        option(format!("sandbox_mode=\"{}\"", if approval_mode == ApprovalMode::Bypass { "danger-full-access" } else { "workspace-write" }));
        if let Some(effort) = effort.as_ref().filter(|effort| !effort.is_empty() && !is_custom_codex_max(model.as_deref(), Some(effort))) {
            option(format!("model_reasoning_effort=\"{effort}\""));
        }
        if let Some(model) = &model {
            option(format!("model=\"{model}\""));
        }
        args.extend(service_tier_args(service_tier).iter().map(|arg| (*arg).to_owned()));
        Ok(RuntimeOptions {
            approval_mode,
            initialize_key: stringify(&obj! {
                "approvalMode": approval_mode.as_str(), "effort" ?: effort.as_ref(), "model" ?: model.as_ref(),
                "codexServiceTier" ?: service_tier.map(SpeedTier::as_str),
            }),
            effort,
            model,
            service_tier,
            initialize_args: args,
        })
    }

    fn is_configured_as(&self, options: &RuntimeOptions) -> bool {
        self.initialize_key.borrow().as_ref().is_none_or(|key| *key == options.initialize_key)
    }

    /// Reports once per distinct change that the running child keeps its old
    /// configuration. `failure` is why the wait for an idle child ended.
    fn warn_deferred_config(&self, options: &RuntimeOptions, failure: Option<&JsError>) {
        if self.deferred_config_warning_key.borrow().as_ref() == Some(&options.initialize_key) {
            return;
        }
        *self.deferred_config_warning_key.borrow_mut() = Some(options.initialize_key.clone());
        let goal = if self.goal_watchers.borrow().is_empty() { "" } else { "; a /goal pursuit is holding the session" };
        let failure = failure.map(|error| format!("): {}", error.message())).unwrap_or_default();
        tb_js::warn!("Codex app-server config change deferred while busy; continuing on the old config until idle{goal}{failure}");
    }

    pub(super) async fn ensure_initialized(&self, options: &RuntimeOptions, before_child_spawn: Option<Rc<dyn Fn() -> Res>>) -> Res {
        let mut before_child_spawn = before_child_spawn;
        loop {
            let mut deferred_config_change = false;
            let has_child = || self.initialize_promise.borrow().is_some();
            if !self.is_configured_as(options) {
                if !self.is_idle() && has_child() {
                    if self.current_approval_mode.get() != options.approval_mode {
                        bail!("Codex approval mode changed while busy; wait for active/background tasks to finish before starting another turn");
                    }
                    self.warn_deferred_config(options, None);
                    deferred_config_change = true;
                } else {
                    match self.wait_for_idle().await {
                        Ok(()) if self.is_configured_as(options) => {}
                        Ok(()) => drop(self.shut_down(None, None)),
                        Err(error) if has_child() => {
                            self.warn_deferred_config(options, Some(&error));
                            deferred_config_change = true;
                        }
                        Err(_) => {}
                    }
                }
            }
            // The pending change was applied (or there was nothing to defer): clear the
            // one-shot warning latch so a future deferral logs again.
            if !deferred_config_change {
                self.deferred_config_warning_key.borrow_mut().take();
            }
            // A retired app-server can still hold native thread writer locks until
            // termination. Recheck initialization after the wait because other callers
            // may also be waiting to start a replacement.
            let termination = self.child_termination.borrow().clone();
            let Some(termination) = termination else { break };
            let _ = termination.await;
            // As in the original, the hooks do not come along to the recheck.
            before_child_spawn = None;
        }

        let running = self.initialize_promise.borrow().clone();
        if let Some(running) = running {
            return running.await;
        }
        if let Some(check) = before_child_spawn {
            check()?;
        }
        self.current_approval_mode.set(options.approval_mode);
        *self.current_model_settings.borrow_mut() = ModelConfig {
            model: options.model.clone(),
            effort: options.effort.clone().filter(|effort| !is_custom_codex_max(options.model.as_deref(), Some(effort))),
            service_tier: options.service_tier,
        };
        *self.initialize_key.borrow_mut() = Some(options.initialize_key.clone());
        // A rejected initialize must NOT be sticky. An `initialize` JSON-RPC *error*
        // response (as opposed to a timeout) leaves the child alive, so neither the
        // close nor the error handler fires and nothing resets the cached promise —
        // every later message then re-awaited the same rejection forever. Tear the
        // child down and clear the cached promise so the next call spawns a fresh
        // one; a timeout already destroyed itself, in which case this is a no-op.
        let deferred: Deferred<()> = Deferred::new();
        let attempt = deferred.promise();
        *self.initialize_promise.borrow_mut() = Some(attempt.clone());
        let (this, args, own) = (self.clone(), options.initialize_args.clone(), attempt.clone());
        tb_js::spawn(async move {
            let result = this.start_child_and_initialize(args).await;
            if result.is_err() {
                next_turn().await;
                let is_current = this.initialize_promise.borrow().as_ref().is_some_and(|current| current.same(&own));
                if is_current {
                    drop(this.shut_down(None, None));
                }
            }
            deferred.settle(result);
        });
        attempt.await
    }

    pub(super) async fn start_child_and_initialize(&self, app_server_args: Vec<String>) -> Res {
        self.quota_account_generation.set(0);
        *self.quota_identity_at_spawn.borrow_mut() = Some(self.quota_scope().account_identity);
        let (command, args) = build_command_invocation(&self.codex_executable, &app_server_args, Platform::current());
        let search_plan = self.native_search_mcp.as_ref().and_then(|plan| plan());
        // Codex passes these to the managed MCP by name (env_vars); never argv.
        let mut child_env = self.child_env.clone();
        if let Some(plan) = &search_plan {
            child_env.assign(&plan.process_env);
        }
        let options = SpawnOptions { env: Some(child_env), cwd: Some(self.cwd.clone()), windows_hide: true, ..SpawnOptions::default() };
        let child = (self.spawn_codex)(&command, &args, options)?;

        *self.child.borrow_mut() = Some(child.clone());
        let generation = self.child_generation.get() + 1;
        self.child_generation.set(generation);
        let engine_children = EngineChildren::new(child.pid());
        *self.engine_children.borrow_mut() = Some(engine_children.clone());
        *self.search_plan.borrow_mut() = search_plan.map(|plan| (generation, plan));
        self.search_thread_config.borrow_mut().clear();
        let stdout_decoder = Rc::new(RefCell::new(Utf8Decoder::new()));
        let stderr_decoder = Rc::new(RefCell::new(Utf8Decoder::new()));
        // Generation-guard the data handlers exactly like close/error below: a
        // destroyed child gets SIGTERM with a grace period, so it can still flush
        // buffered output after its replacement spawned. Without the guard those
        // stale chunks land in the NEW generation's shared line buffer and
        // thread-keyed state — corrupting JSON framing, settling fresh turns with
        // stale turn/* notifications (the retry path re-resumes the same
        // threadId), and answering stale approval requests on the new child's stdin.
        let current = {
            let this = self.clone();
            move || (this.child_generation.get() == generation).then(|| this.clone())
        };
        child.stdout().on_data({
            let (current, decoder) = (current.clone(), stdout_decoder.clone());
            move |chunk| {
                let Some(this) = current() else { return };
                let text = decoder.borrow_mut().write(chunk);
                this.handle_stdout(&text);
            }
        });
        child.stderr().on_data({
            let (current, decoder) = (current.clone(), stderr_decoder.clone());
            move |chunk| {
                let Some(this) = current() else { return };
                // App-server emits JSON-RPC over stdout. Keep a bounded stderr tail so
                // stalled-turn errors carry the underlying runtime context.
                let text = decoder.borrow_mut().write(chunk);
                this.append_stderr_diagnostic(&text);
            }
        });
        child.stdin().on_error({
            let (current, engine_children) = (current.clone(), engine_children.clone());
            move |error| {
                let Some(this) = current() else { return };
                // The write that failed may be the first sign that Codex is gone.
                engine_children.end(true);
                this.fail_all_pending(this.with_diagnostics(error.message(), None));
                this.terminate_child();
                this.reset_child_state();
            }
        });
        child.on_error({
            let current = current.clone();
            move |error| {
                let Some(this) = current() else { return };
                this.fail_all_pending(this.with_diagnostics(error.message(), None));
                this.reset_child_state();
            }
        });
        child.on_close(move |exit| {
            let this = current();
            // Only a death nobody asked for: one that was ended took its whole tree along.
            engine_children.end(this.is_some() && exit.code != Some(0));
            let Some(this) = this else { return };
            let trailing_stdout = stdout_decoder.borrow_mut().end();
            // JSON-RPC is line-delimited, but process exit is also a valid record
            // boundary. Do not lose a final response that omitted its newline.
            this.handle_stdout(&format!("{trailing_stdout}\n"));
            let trailing_stderr = stderr_decoder.borrow_mut().end();
            this.append_stderr_diagnostic(&trailing_stderr);
            let code = exit.code.map_or_else(|| "null".to_owned(), |code| code.to_string());
            this.fail_all_pending(this.with_diagnostics(&format!("codex app-server exited with code {code}"), None));
            this.reset_child_state();
        });

        let client = json!({
            "clientInfo": { "name": "tarocub", "title": "TaroCub", "version": "0.1.0" },
            "capabilities": { "experimentalApi": true },
        });
        let timeout = CODEX_APP_SERVER_INITIALIZE_TIMEOUT_MS;
        self.request("initialize", client, RequestOptions::named("initialize", timeout).destroy_on_timeout()).await.map(drop)
    }

    pub(super) fn handle_stdout(&self, chunk: &str) {
        let lines = self.stdout_lines.borrow_mut().push(chunk);
        for raw in &lines {
            let line = trim(raw);
            if line.is_empty() {
                continue;
            }
            if line.len() > MAX_LINE_BUFFER && len16(line) > MAX_LINE_BUFFER && !super::diagnostics::looks_like_json_rpc_line(line) {
                self.append_oversized_stdout_diagnostic(line);
                continue;
            }
            // Parsed once here; a line that has to wait is kept parsed.
            match tb_js::json::parse(line) {
                Ok(message) => {
                    if let Some(message) = self.hold_unidentified_turn_line(message, line.len()) {
                        self.handle_message(message);
                    }
                }
                Err(_) => self.append_stdout_diagnostic(line),
            }
        }

        let (too_long, structured) = {
            let mut lines = self.stdout_lines.borrow_mut();
            if lines.pending_length() <= MAX_LINE_BUFFER {
                return;
            }
            (lines.pending_length() > MAX_PROTOCOL_LINE_BUFFER, lines.has_structured_prefix())
        };
        if !structured {
            let pending = self.stdout_lines.borrow_mut().take_pending();
            self.append_oversized_stdout_diagnostic(&pending);
        } else if too_long {
            self.fail_all_pending(self.with_diagnostics("Codex app-server JSON-RPC output exceeded maximum buffer size", None));
            self.terminate_child();
            self.reset_child_state();
        }
    }

    /// Ends the child and everything that waits for it. With a generation, only
    /// if that child still runs. The returned promise ends once this adapter's own
    /// quota helpers have closed; internal respawn callers may leave it.
    pub(crate) fn shut_down(&self, expected_child_generation: Option<u64>, reason: Option<&str>) -> Promise<()> {
        if expected_child_generation.is_some_and(|expected| expected != self.child_generation.get()) {
            return Promise::resolved(());
        }
        let quota_cache = self.quota_cache.clone();
        let quota_reads = Promise::start(async move {
            let _ = quota_cache.cancel_owned_reads().await;
            Ok(())
        });
        self.quota_cache.invalidate();
        self.terminate_child();
        // `reason` preserves a diagnosable cause (e.g. the thread/read timeout that
        // triggered the respawn); without it every pending turn was rejected with a
        // bare "Adapter destroyed" and the real failure was unrecoverable from chat.
        self.fail_all_pending(self.with_diagnostics(reason.unwrap_or("Adapter destroyed"), None));
        self.reset_child_state();
        quota_reads
    }

    /// shut_down fires when the child is presumed wedged; a bare SIGTERM to the
    /// direct child leaves its descendants (shells, MCP servers) running while a
    /// replacement is spawned beside them — so kill the whole tree
    /// (SIGTERM → grace → SIGKILL). Fakes without a pid fall back to kill().
    pub(super) fn terminate_child(&self) {
        let child = self.child.borrow().clone();
        let Some(child) = child else { return };
        let Some(pid) = real_pid(&child) else {
            child.kill(Signal::SIGTERM);
            return;
        };
        let (killed, ended) = (kill_process_tree(Some(pid), KillOptions::default()), Deferred::new());
        let termination = ended.promise();
        *self.child_termination.borrow_mut() = Some(termination.clone());
        let this = self.clone();
        tb_js::spawn(async move {
            let result = killed.await;
            // Before anybody hears of it: `ensure_initialized` looks at the field again as soon as its wait is over.
            // With a settled promise still there it would go round for ever and never let another task run.
            let mut current = this.child_termination.borrow_mut();
            if current.as_ref().is_some_and(|current| current.same(&termination)) {
                *current = None;
            }
            drop(current);
            ended.settle(result);
        });
    }

    /// Waits for a child that `terminate_child` is ending; without one there is nothing to wait for.
    pub(crate) async fn child_ended(&self) {
        let ended = self.child_termination.borrow().clone();
        if let Some(ended) = ended {
            let _ = ended.await;
        }
    }

    pub(super) fn fail_all_pending(&self, error: JsError) {
        let ids: Vec<u64> = self.pending_requests.borrow().keys().copied().collect();
        for id in ids {
            self.reject_request(id, error.clone());
        }
        // Snapshot first: reject_turn runs the turn's cleanup, which mutates
        // pending_turns_by_turn_id while we iterate.
        for pending in self.tracked_turns() {
            self.reject_turn(&pending, error.clone());
        }
        self.pending_turns.borrow_mut().clear();
        self.pending_turns_by_turn_id.borrow_mut().clear();
        self.completing_turns.set(0);
        let watchers = std::mem::take(&mut *self.goal_watchers.borrow_mut());
        for watcher in watchers.values() {
            watcher.reject(error.clone());
        }
        self.thread_context_usage.borrow_mut().clear();
        self.loaded_threads.borrow_mut().clear();
        self.resumed_threads.borrow_mut().clear();
        self.thread_baseline_model.borrow_mut().clear();
        self.thread_provider.borrow_mut().clear();
        self.thread_overridden_model.borrow_mut().clear();
        self.thread_baseline_effort.borrow_mut().clear();
        self.thread_overridden_effort.borrow_mut().clear();
        self.cached_model_list.borrow_mut().take();
        self.notify_idle_waiters_if_idle();
    }

    pub(super) fn reset_child_state(&self) {
        self.live_speed.set(None);
        self.speed_changes.borrow_mut().clear();
        let interactive = std::mem::take(&mut *self.interactive_requests.borrow_mut());
        for active in interactive.values() {
            active.resolved.set(true);
            active.controller.abort();
        }
        self.retired_turn_ids.borrow_mut().clear();
        self.live_commands.borrow_mut().clear();
        self.late_children.borrow_mut().clear();
        self.settled_turn_ids.borrow_mut().clear();
        self.revoke_artifact_owners(None, true);
        self.artifact_publications.set(0);
        self.artifact_publication_epoch.set(self.artifact_publication_epoch.get() + 1);
        let woken: Vec<String> = self.artifact_wakes.borrow().keys().cloned().collect();
        for thread_id in woken {
            self.finish_artifact_wake(&thread_id, None, false);
        }
        self.wake_enabled_threads.borrow_mut().clear();
        let leases = std::mem::take(&mut *self.retry_tool_leases.borrow_mut());
        drop(leases);
        self.unresolved_turn_starts.borrow_mut().clear();
        self.deferred_child_recycle.borrow_mut().take();
        let child = self.child.borrow_mut().take();
        if child.is_some() {
            // Reject output from the retired child immediately, including the window
            // before a replacement child increments the generation during spawn.
            self.child_generation.set(self.child_generation.get() + 1);
        }
        self.initialize_promise.borrow_mut().take();
        self.initialize_key.borrow_mut().take();
        self.stdout_lines.borrow_mut().clear();
        self.stderr_tail.borrow_mut().clear();
        self.stderr_seen_chars.set(0);
        self.stdout_diagnostic_tail.borrow_mut().clear();
        self.last_request.borrow_mut().take();
        self.last_response.borrow_mut().take();
        self.last_notification.borrow_mut().take();
        self.last_turn_activity.borrow_mut().take();
    }

    pub(super) fn has_child(&self) -> bool {
        self.child.borrow().is_some()
    }

    pub(crate) fn is_idle(&self) -> bool {
        if !self.retry_tool_leases.borrow().is_empty() || !self.artifact_wakes.borrow().is_empty() || self.artifact_publications.get() > 0 {
            return false;
        }
        if self.interactive_requests.borrow().values().any(|active| active.artifact_turn_id.is_some())
            || self.artifact_owners.borrow().values().any(|owner| owner.child_lease.borrow().is_some() && !owner.publisher.0.is_aborted())
            || self.pending_requests.borrow().values().any(|request| request.idle_blocking)
        {
            return false;
        }
        self.active_turn_entries.borrow().is_empty()
            && self.pending_turns.borrow().is_empty()
            // A turn displaced from the thread key is still running.
            && self.pending_turns_by_turn_id.borrow().is_empty()
            && self.completing_turns.get() == 0
            && self.goal_watchers.borrow().is_empty()
    }

    pub(super) async fn wait_for_idle(&self) -> Res {
        if self.is_idle() {
            return Ok(());
        }
        let waiter: Deferred<()> = Deferred::new();
        let promise = waiter.promise();
        self.idle_waiters.borrow_mut().push(waiter);
        tokio::select! {
            biased;
            _ = promise.clone() => Ok(()),
            () = tb_js::time::sleep(CODEX_APP_SERVER_WAIT_FOR_IDLE_TIMEOUT_MS) => {
                self.idle_waiters.borrow_mut().retain(|waiter| !waiter.promise().same(&promise));
                Err(JsError::new(format!("Codex app-server did not become idle within {CODEX_APP_SERVER_WAIT_FOR_IDLE_TIMEOUT_MS}ms")))
            }
        }
    }

    pub(super) fn notify_idle_waiters_if_idle(&self) {
        if !self.is_idle() {
            return;
        }
        let deferred_recycle = self.deferred_child_recycle.borrow_mut().take();
        if let Some((generation, reason)) = deferred_recycle.filter(|(generation, _)| *generation == self.child_generation.get()) {
            drop(self.shut_down(Some(generation), Some(&reason)));
            return;
        }
        let waiters = std::mem::take(&mut *self.idle_waiters.borrow_mut());
        for waiter in waiters {
            waiter.resolve(());
        }
    }

    pub(super) fn defer_child_recycle(&self, child_generation: u64, reason: &str) {
        if child_generation != self.child_generation.get() {
            return;
        }
        *self.deferred_child_recycle.borrow_mut() = Some((child_generation, reason.to_owned()));
        self.notify_idle_waiters_if_idle();
    }

    pub(super) async fn validate_session(&self, session_id: &str) -> Res {
        let options = self.load_runtime_options(None).await?;
        self.ensure_initialized(&options, None).await?;
        if tb_state::logical_session::is_logical_session_id(session_id) {
            return Ok(());
        }
        self.retry_thread_read_after_timeout(&options, None, || self.ensure_thread_loaded(session_id, &self.cwd, false)).await.map(drop)
    }
}

pub(crate) fn service_tier_args(tier: Option<SpeedTier>) -> &'static [&'static str] {
    match tier {
        // "fast" is accepted by both Codex 0.172.0 (normalized to "priority") and older CLIs.
        Some(SpeedTier::Priority) => &["--enable", "fast_mode", "-c", "service_tier=\"fast\""],
        Some(SpeedTier::Ultrafast) => &["--enable", "fast_mode", "--enable", "ultrafast_mode", "-c", "service_tier=\"ultrafast\""],
        Some(SpeedTier::Flex) => &["-c", "service_tier=\"flex\""],
        Some(SpeedTier::Default) => &["-c", "service_tier=\"default\""],
        _ => &[],
    }
}

/// `Math.max(1, Math.round(ms / unit))`
pub(crate) fn rounded(ms: u64, unit: u64) -> u64 {
    ((ms + unit / 2) / unit).max(1)
}
