//! One message to Kimi: its prompt, its turn, and the ways a turn ends.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::errors::{
    EXTRA_WORKSPACES_UNSUPPORTED, KIMI_PROMPT_BUSY, KIMI_PROMPT_FAILURE, KIMI_TURN_FAILED, TURN_CANCELLED, turn_cancelled, with_failed_turn_usage,
};
use tb_engine_api::{AdapterResponse, AdapterUsage, EngineStreamEvent, HistoryRejection, Locale, ResultEvent, UserMessageInput};
use tb_engine_kit::engine_timeouts::timeout_minutes;
use tb_engine_kit::error_classification::KIMI_PROMPT_NOT_PROCESSED_MESSAGE;
use tb_engine_kit::turn_instructions::{combine_instructions, prepend_private_turn_instructions};
use tb_js::json::{ValueExt, json};
use tb_js::string::{head16, len16, trim};
use tb_js::time::{now_ms, sleep};
use tb_js::timer::set_timeout;
use tb_js::{JsError, Res, Value, abort, bail, fs, path, spawn};
use tb_locale::host_t;
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tokio::time::Instant;

use super::parse::{instruction_fingerprint, is_slash_command, normalize_kimi_acp_error, normalize_kimi_prompt_error, render_deferred_settings_notice};
use super::types::{HookTerminal, Turn, TurnInput, Worker, emit};
use super::updates::in_session;
use super::wire::{ForegroundScope, TurnText, read_kimi_turn_text_from_wire};
use super::{
    Adapter, HOOK_RELAY_DRAIN_TIMEOUT_MS, MAX_INSTRUCTIONS_CHARS, QUEUED_REPLY_WIRE_READ_ATTEMPTS, QUEUED_REPLY_WIRE_READ_INTERVAL_MS, STOPPED_BY_USER,
    with_timeout,
};
use crate::kimi_history::kimi_history_error;
use tb_engine_kit::acp_connection::request_error_code;

pub fn usage_from_prompt_result(result: &Value) -> Option<AdapterUsage> {
    let usage = result.prop("usage").filter(|usage| usage.is_object())?;
    let tokens = |key: &str| usage.f64_prop(key).map(|tokens| tokens as u64);
    Some(AdapterUsage {
        input_tokens: tokens("inputTokens").unwrap_or(0),
        output_tokens: tokens("outputTokens").unwrap_or(0),
        cached_tokens: tokens("cachedReadTokens"),
        cost_usd: None,
        ..AdapterUsage::default()
    })
}

/// Whether what Kimi sent before the reply still belongs to it: the turn ended, or ACP hid its error.
pub fn settles_updates(reply: &Res<Value>) -> bool {
    match reply {
        Ok(result) => result.str_prop("stopReason") == Some("end_turn"),
        Err(error) => request_error_code(error) == Some(-32603),
    }
}

/// How a retry that was running ended with the prompt.
pub fn retry_end(reply: &Res<Value>) -> &'static str {
    match reply.as_ref().ok().and_then(|result| result.str_prop("stopReason")) {
        Some("cancelled") => "cancelled",
        Some("end_turn") => "resumed",
        _ => "failed",
    }
}

/// A claim of a worker for one turn; dropping it releases the claim.
#[derive(Default)]
struct Reservation(RefCell<Option<Rc<Worker>>>);

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(worker) = self.0.take() {
            worker.turn_reservations.set(worker.turn_reservations.get() - 1);
        }
    }
}

struct PreparedInstructions {
    prompt_instructions: Option<String>,
    settings_key: String,
}

impl Adapter {
    pub(super) async fn send_user_message(self: &Rc<Self>, session_id: &str, input: Rc<UserMessageInput>) -> Res<AdapterResponse> {
        if self.destroyed.get() {
            bail!("Adapter destroyed");
        }
        let signal = input.abort_signal.clone();
        self.wait_for_history_read(session_id, signal.as_ref()).await?;
        if self.history_sessions.borrow().contains(session_id) {
            return Err(kimi_history_error(HistoryRejection::Busy));
        }
        let workspace_path = path::resolve(&[input.workspace_override.as_deref().unwrap_or(&self.workspace_path)]);
        let agent_instructions = self.load_instructions().await;
        let instructions = combine_instructions(agent_instructions.as_deref(), input.instructions.as_deref());
        let runtime_options = self.load_runtime_options(input.engine_override.as_ref()).await?;
        if let Some(captured) = &input.on_turn_config_captured {
            captured();
        }
        // Kimi loads workspace instructions while constructing/loading the ACP
        // session. Keep the selected file unchanged until that startup completes,
        // including concurrent chat/cron workers in the same workspace.
        let startup_lock = self.startup_lock_path(&workspace_path).await;
        // get_or_create_worker claims the worker for this turn; the claim lasts until
        // the turn settles. The lock release and hook drain happen before run_turn
        // installs pending_turn, and a side-conversation open, the idle reaper or a
        // reconfiguration must not kill the worker in that gap.
        let reservation = Rc::new(Reservation::default());
        let start = {
            let (adapter, reservation, input) = (self.clone(), reservation.clone(), input.clone());
            let session_id = session_id.to_owned();
            move || async move {
                let signal = input.abort_signal.as_ref();
                abort::check(signal)?;
                let prepared = adapter.prepare_instructions(&workspace_path, instructions).await?;
                let worker = adapter
                    .get_or_create_worker(session_id, &workspace_path, &runtime_options, &prepared.settings_key, signal, &input.extra_workspaces)
                    .await?;
                reservation.0.replace(Some(worker.clone()));
                Ok((prepared, worker))
            }
        };
        let (prepared, worker) = with_file_mutex(&startup_lock, start, FileMutexOptions::signal(signal)).await?;
        if self.destroyed.get() {
            bail!("Adapter destroyed");
        }
        if worker.pending_turn.is_some() {
            bail!("Kimi session already has an in-flight turn");
        }

        let Some(actual_session_id) = worker.session_id().filter(|id| !id.is_empty()) else { bail!("Kimi ACP did not provide a session id") };
        let prompt = build_prompt(&input, prepared.prompt_instructions.as_deref());
        let (text, usage) = self.run_turn(&worker, &actual_session_id, prompt, &input).await?;
        self.rekey_worker(&worker, &actual_session_id);
        let deferred_notice = worker.deferred_settings_notice.take();
        let locale = input.locale.unwrap_or(Locale::En);
        let text = match deferred_notice {
            Some(task_count) => {
                let notice = render_deferred_settings_notice(task_count, locale);
                [trim(&text), &notice].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n")
            }
            None => text,
        };
        Ok(AdapterResponse { text, session_id: (actual_session_id != session_id).then_some(actual_session_id), usage, ..AdapterResponse::default() })
    }

    pub(super) async fn sync_default_workspace_instructions(self: &Rc<Self>, bridge_instructions: Option<&str>) -> Res {
        let agent_instructions = self.load_instructions().await;
        let instructions = combine_instructions(agent_instructions.as_deref(), bridge_instructions);
        let adapter = self.clone();
        let sync = move || async move {
            adapter.prepare_instructions(&adapter.workspace_path, instructions).await?;
            Ok(())
        };
        with_file_mutex(&self.startup_lock_path(&self.workspace_path).await, sync, FileMutexOptions::default()).await
    }

    async fn startup_lock_path(&self, workspace: &str) -> String {
        let canonical = fs::realpath(workspace).await.unwrap_or_else(|_| path::resolve(&[workspace]));
        // Shared by default sync and turn startup, stable across TMPDIR changes,
        // private to this OS user, and never creates metadata in a user project.
        path::join(&[&path::home(), ".tarobot", "locks", "kimi-startup", &tb_js::hash::sha256_hex(canonical)])
    }

    async fn prepare_instructions(&self, workspace_path: &str, instructions: Option<String>) -> Res<PreparedInstructions> {
        if workspace_path == self.workspace_path {
            let synchronized = (self.sync_workspace_instructions)(workspace_path.to_owned(), instructions).await?;
            return Ok(PreparedInstructions {
                prompt_instructions: None,
                settings_key: format!("workspace-instructions:{}", instruction_fingerprint(Some(&synchronized))),
            });
        }
        let settings_key = format!("prompt-instructions:{}", instruction_fingerprint(instructions.as_deref()));
        Ok(PreparedInstructions { prompt_instructions: instructions, settings_key })
    }

    async fn load_instructions(&self) -> Option<String> {
        let file = self.instructions_path.as_deref().filter(|file| !file.is_empty())?;
        let text = fs::read_text(file).await.ok()?;
        let trimmed = trim(&text);
        if trimmed.is_empty() {
            return None;
        }
        Some(if len16(trimmed) <= MAX_INSTRUCTIONS_CHARS {
            trimmed.to_owned()
        } else {
            format!("{}\n\n[Instructions truncated at {MAX_INSTRUCTIONS_CHARS} characters]", head16(trimmed, MAX_INSTRUCTIONS_CHARS))
        })
    }

    pub(super) async fn run_turn(
        self: &Rc<Self>,
        worker: &Rc<Worker>,
        session_id: &str,
        prompt: String,
        input: &UserMessageInput,
    ) -> Res<(String, Option<AdapterUsage>)> {
        if let Some(relay) = self.hook_relay_runtime.get().filter(|_| worker.hook_relay_active) {
            let message = "Kimi Hook relay did not settle before the foreground turn";
            with_timeout(HOOK_RELAY_DRAIN_TIMEOUT_MS, message, relay.drain_accepted_events()).await?;
        }
        // Kimi can start a synthetic task-origin review independently of ACP
        // prompt calls. Sending a foreground prompt while that continuation exists
        // makes both turns share one update stream, so one answer can consume the
        // other's text.
        self.wait_for_kimi_owned_turns(worker, input).await?;
        let pending = Rc::new(Turn::new(TurnInput {
            turn_id: self.next_turn_id.replace(self.next_turn_id.get() + 1),
            prompt_text: prompt,
            on_progress: input.on_progress.clone(),
            on_approval_request: input.on_approval_request.clone(),
            on_engine_event: input.on_engine_event.clone(),
            abort_signal: input.abort_signal.clone(),
            timeouts_disabled: input.disable_runtime_timeout,
        }));
        // Synchronous re-check immediately before the assignment. The friendly
        // guard in send_user_message runs BEFORE an awaited engine event (Lark card
        // creation — a real network round-trip), and the bridge turn lock does not
        // fully close that window: during a chat's first turn the lock still keys
        // on the logical id while the kimi session id is already bound, so a
        // message arriving under the kimi-id key runs concurrently. Without this
        // check the second turn overwrites pending_turn and the two turns' chunks
        // interleave on one ACP session.
        if worker.pending_turn.is_some() {
            bail!("Kimi session already has an in-flight turn");
        }
        if worker.removed.get() {
            return Err(worker.failure_error.get().unwrap_or_else(|| JsError::new("Kimi ACP worker closed before the turn started")));
        }
        let autonomous_turn_active = self.background_continuation_for_update(worker).is_some();
        worker.pending_turn.set(Some(pending.clone()));
        // An ignored turn whose end is already known must not drop this turn's updates.
        if worker.ignored_hook_turn.get().is_some_and(|ignored| ignored.ended_at.get().is_some()) {
            worker.ignored_hook_turn.set(None);
        }
        worker.on_engine_event.set(input.on_engine_event.clone());
        if !autonomous_turn_active {
            worker.tools.clear();
        }
        worker.stderr.borrow_mut().text.clear();
        self.arm_turn_timeouts(worker, &pending);

        if let Some(signal) = &input.abort_signal {
            if signal.is_aborted() {
                self.finish_pending_turn(worker, &pending);
                bail!("{STOPPED_BY_USER}");
            }
            let (adapter, owner, turn) = (self.clone(), worker.clone(), pending.clone());
            let guard = signal.on_abort(move |_| adapter.request_stop(&owner, &turn, JsError::new(STOPPED_BY_USER)));
            pending.abort_listener.replace(Some(guard));
        }

        let usage = Cell::new(None);
        let result = self.drive_turn(worker, &pending, session_id, input.locale, &usage).await;
        let usage = usage.take();
        let result = match result {
            Ok(text) => Ok((text, usage)),
            Err(error) => {
                let error = pending.stop_error.get().unwrap_or(error);
                Err(if pending.stop_requested.get() || self.destroyed.get() || error.is(TURN_CANCELLED) {
                    with_failed_turn_usage(error, usage.as_ref())
                } else {
                    let effective = normalize_kimi_prompt_error(&error, pending.observed_work.get());
                    let known = [KIMI_PROMPT_BUSY, KIMI_PROMPT_FAILURE, KIMI_TURN_FAILED].iter().any(|class| effective.is(class));
                    with_failed_turn_usage(if known { effective } else { self.with_diagnostics(worker, effective) }, usage.as_ref())
                })
            }
        };
        self.finish_pending_turn(worker, &pending);
        result
    }

    /// Sends the prompt and follows it to its reply text.
    async fn drive_turn(
        self: &Rc<Self>,
        worker: &Rc<Worker>,
        pending: &Rc<Turn>,
        session_id: &str,
        locale: Option<Locale>,
        usage: &Cell<Option<AdapterUsage>>,
    ) -> Res<String> {
        let session = || Some(session_id.to_owned());
        // Register the pending turn before delivering the session event. Lark may
        // perform network I/O in this callback; racing both failure channels
        // keeps /stop and runtime watchdogs effective even if that I/O wedges.
        let _ = pending.or_stopped(emit(&pending.on_engine_event, EngineStreamEvent::Session { session_id: session() })).await?;
        pending.prompt_sent.set(true);
        if worker.streams_autonomous_turns.get() {
            let scope = ForegroundScope::new(pending.prompt_text.clone(), now_ms(), worker.workspace_path.clone());
            pending.foreground_scope.set(Some(Rc::new(scope)));
        }
        let request = json!({ "sessionId": session_id, "prompt": [{ "type": "text", "text": pending.prompt_text }] });
        let reply = pending.or_failure(worker.connection.request("session/prompt", request)).await?;
        usage.set(reply.as_ref().ok().and_then(usage_from_prompt_result));
        pending.prompt_returned.set(true);
        // A terminal error can follow useful accepted updates. Drain them
        // before deciding whether the prompt ran or showing its final status.
        pending.or_stopped(self.drain_kimi_session_updates(worker)).await?;
        let scope = pending.foreground_scope.get();
        if let Some(scope) = scope.as_ref().filter(|_| settles_updates(&reply)) {
            for (earlier, at) in scope.take() {
                let from = scope.receipt.borrow().as_ref().map(|receipt| receipt.at);
                if from.is_none_or(|from| at as f64 >= from) {
                    self.accept_quarantined(worker, earlier, pending, at).await;
                }
            }
            if scope.overflowed.get() {
                pending.observed_work.set(true);
            }
        }
        let retry = pending.retry.borrow_mut().settle(retry_end(&reply));
        if let Some(retry) = retry {
            pending.queue_event(in_session(retry, session_id));
        }
        // As with all turn callbacks, event delivery cannot outlive stop or the
        // runtime watchdog.
        pending.events_delivered().await?;
        let result = reply?;
        if scope.is_some_and(|scope| scope.overflowed.get()) {
            bail!("Kimi ACP could not confirm all output within the ownership buffer");
        }
        match result.str_prop("stopReason") {
            Some("end_turn") => {}
            Some("cancelled") => return Err(pending.stop_error.get().unwrap_or_else(|| turn_cancelled("Kimi ACP turn was cancelled"))),
            reason => bail!("Kimi ACP stopped the turn with reason {}", reason.unwrap_or("undefined")),
        }
        let mut text = trim(&pending.assistant_text.borrow()).to_owned();
        if text.is_empty() && !pending.engine_activity.get() && (pending.kimi_turn_id.is_none() || pending.queued_prompt_id.is_some()) {
            // No update and no started turn: Kimi either queued this prompt behind
            // its own turn (Kimi 2.7 answers that ACP request at once) or did not
            // process it. Never report an unprocessed prompt as completed.
            // A queue receipt says it was queued even when the queued turn has
            // already started by now: its reply is still owed.
            text = self.resolve_queued_kimi_prompt(worker, pending, session_id).await?;
        }
        // This line is the whole answer of a turn that wrote none, so it is in the conversation's language.
        if text.is_empty() {
            text = host_t!(locale.unwrap_or(Locale::En).as_str(), "Kimi 已完成这次请求，没有文字回复。");
        }
        let event = EngineStreamEvent::Result(ResultEvent { text: text.clone(), session_id: session(), foreground_task_ids: None });
        let _ = pending.or_stopped(emit(&pending.on_engine_event, event)).await?;
        Ok(text)
    }

    /// Wait for a hook-driven change of this turn; false only when timed out.
    async fn wait_for_kimi_turn_change(&self, pending: &Turn, ready: impl Fn() -> bool, timeout_ms: Option<u64>) -> Res<bool> {
        let deadline = async {
            match timeout_ms {
                Some(ms) => sleep(ms).await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(deadline);
        loop {
            // Registered before the check, so no change in between is missed.
            let changed = pending.kimi_turn_changed.notified();
            if ready() {
                return Ok(true);
            }
            let in_time = async {
                tokio::select! {
                    biased;
                    () = changed => true,
                    () = &mut deadline => false,
                }
            };
            if !pending.or_stopped(in_time).await? {
                return Ok(ready());
            }
        }
    }

    /// Follow a prompt Kimi queued behind its own turn to the reply of the
    /// user-origin turn that later runs it.
    async fn resolve_queued_kimi_prompt(self: &Rc<Self>, worker: &Rc<Worker>, pending: &Rc<Turn>, session_id: &str) -> Res<String> {
        let receipt = if worker.hook_relay_active && self.hook_relay_runtime.is_some() {
            let known = || pending.queued_prompt_id.is_some() || pending.kimi_turn_id.is_some();
            self.wait_for_kimi_turn_change(pending, known, Some(self.queued_prompt_receipt_grace_ms)).await?
        } else {
            false
        };
        if !receipt {
            bail!("{KIMI_PROMPT_NOT_PROCESSED_MESSAGE}");
        }
        pending.awaiting_queued_turn.set(true);
        let report = |status: &str| {
            let event =
                EngineStreamEvent::NativeInputWait { status: status.to_owned(), session_id: Some(session_id.to_owned()), engine: Some("kimi".to_owned()) };
            pending.or_stopped(emit(&pending.on_engine_event, event))
        };
        // The wait covers the queued prompt until its turn ends, not only until Kimi
        // starts it: ACP can neither withdraw the prompt nor stop that turn, so the
        // App keeps saying that stopping only ends the wait here.
        let _ = report("started").await?;
        let waited = async {
            self.arm_kimi_turn_watch(worker, self.background_continuation_grace_ms);
            self.wait_for_kimi_turn_change(pending, || pending.kimi_turn_id.is_some(), None).await?;
            self.arm_kimi_turn_watch(worker, self.background_continuation_grace_ms);
            self.wait_for_kimi_turn_change(pending, || pending.kimi_turn_terminal.is_some(), None).await
        };
        if let Err(error) = waited.await {
            // Kimi keeps the prompt queued and later starts a turn with the same text;
            // that turn must not become the answer of a later message with that text.
            if pending.kimi_turn_id.is_none() {
                worker.abandoned_queued_prompts.borrow_mut().push(pending.prompt_text.clone());
            }
            let _ = report("cancelled").await;
            return Err(error);
        }
        let _ = report("finished").await?;
        pending.or_stopped(self.drain_kimi_session_updates(worker)).await?;
        pending.events_delivered().await?;
        let terminal = pending.kimi_turn_terminal.get().unwrap_or(HookTerminal::COMPLETED);
        if terminal.failed {
            let said = terminal.error_text.as_deref().map(trim).filter(|text| !text.is_empty());
            bail!("{}", said.unwrap_or("Kimi failed while answering the queued message."));
        }
        let streamed = trim(&pending.assistant_text.borrow()).to_owned();
        if !streamed.is_empty() {
            return Ok(streamed);
        }
        // Kimi 2.7 forwards ACP updates only for the turn an ACP request drives,
        // so the queued turn's reply is read from its session wire.
        let turn_id = pending.kimi_turn_id.get().unwrap_or_default();
        for _ in 0..QUEUED_REPLY_WIRE_READ_ATTEMPTS {
            let wanted = TurnText { task_id: None, main_agent_only: true, earlier_text: true };
            if let Some(recovered) = read_kimi_turn_text_from_wire(self.engine_home_path.as_deref(), session_id, &turn_id, wanted).await {
                return Ok(trim(&recovered).to_owned());
            }
            pending.or_stopped(sleep(QUEUED_REPLY_WIRE_READ_INTERVAL_MS)).await?;
        }
        bail!("Kimi answered the queued message, but its reply could not be read from the Kimi session.")
    }

    fn arm_turn_timeouts(self: &Rc<Self>, worker: &Rc<Worker>, pending: &Rc<Turn>) {
        if pending.timeouts_disabled {
            return;
        }
        if let Some(limit) = self.turn_timeout_ms.filter(|limit| *limit > 0) {
            let (adapter, owner, turn) = (self.clone(), worker.clone(), pending.clone());
            pending.total_timeout.set(set_timeout(limit, move || {
                adapter.request_stop(&owner, &turn, JsError::new(format!("Kimi ACP turn timed out after {} minutes", timeout_minutes(limit))));
            }));
        }
        self.arm_inactivity_timeout(worker, pending);
    }

    /// Every update moves this deadline, so the timer stays and looks at the
    /// time of the last one when it fires.
    fn arm_inactivity_timeout(self: &Rc<Self>, worker: &Rc<Worker>, pending: &Rc<Turn>) {
        let Some(limit) = self.inactivity_timeout_ms.filter(|limit| *limit > 0) else { return };
        if pending.stop_error.is_some() || pending.timeouts_disabled {
            return;
        }
        pending.inactivity_since.set(Instant::now());
        if !pending.inactivity_timeout.is_set() {
            self.start_inactivity_timer(worker, pending, limit, limit);
        }
    }

    fn start_inactivity_timer(self: &Rc<Self>, worker: &Rc<Worker>, pending: &Rc<Turn>, wait_ms: u64, limit: u64) {
        let (adapter, owner, turn) = (self.clone(), worker.clone(), pending.clone());
        pending.inactivity_timeout.set(set_timeout(wait_ms, move || {
            turn.inactivity_timeout.clear();
            let quiet = turn.inactivity_since.get().elapsed().as_millis() as u64;
            if quiet < limit {
                adapter.start_inactivity_timer(&owner, &turn, limit - quiet, limit);
                return;
            }
            // An outstanding tool call IS activity, even with a silent session
            // stream. Kimi 0.31.1 does not forward AgentSwarm subagents' progress to
            // the parent session: a turn that fanned out into a swarm produced zero
            // session/update for 30+ minutes while demonstrably working, and the
            // watchdog killed it ONE SECOND before the swarm's tool_result landed —
            // executing exactly the long multi-agent tasks Kimi is best at. While any
            // tool call is still unresolved, re-arm quietly; a genuinely wedged tool
            // is still bounded by the total turn timeout.
            // Kimi forwards no ACP update for a queued prompt's turn either; the total
            // turn timeout still bounds it.
            if owner.tools.any(|state| !state.borrow().emitted_result) || turn.awaiting_queued_turn.get() {
                adapter.arm_inactivity_timeout(&owner, &turn);
                return;
            }
            adapter.request_stop(
                &owner,
                &turn,
                JsError::new(format!(
                    "Kimi ACP turn became inactive after {} minutes with no engine output; \
                 the stalled turn was stopped. Send /timeout off before a genuinely long silent task.",
                    timeout_minutes(limit)
                )),
            );
        }));
    }

    pub(super) fn request_stop(self: &Rc<Self>, worker: &Rc<Worker>, pending: &Rc<Turn>, error: JsError) {
        if !worker.is_current_turn(pending) || pending.stop_error.is_some() {
            return;
        }
        pending.stop_error.set(Some(error.clone()));
        pending.stop_requested.set(true);
        pending.reject_interruption(error.clone());
        pending.approval_abort.abort_with(error.clone());
        if pending.prompt_returned.get() {
            // The ACP request has settled. Kimi owns any queued turn now; ACP cancel
            // would reach only whatever turn Kimi is running, never this prompt.
            return;
        }
        let Some(session_id) = worker.session_id().filter(|id| !id.is_empty()) else {
            self.hard_stop_worker(worker, pending, error);
            return;
        };
        let cancelled = worker.connection.notify("session/cancel", json!({ "sessionId": session_id }));
        let (adapter, owner, turn, reason) = (self.clone(), worker.clone(), pending.clone(), error.clone());
        spawn(async move {
            if cancelled.await.is_err() {
                adapter.hard_stop_worker(&owner, &turn, reason);
            }
        });
        let (adapter, owner, turn) = (self.clone(), worker.clone(), pending.clone());
        pending.cancel_grace_timeout.set(set_timeout(self.cancel_grace_ms, move || adapter.hard_stop_worker(&owner, &turn, error)));
    }

    fn hard_stop_worker(self: &Rc<Self>, worker: &Rc<Worker>, pending: &Rc<Turn>, error: JsError) {
        if !worker.is_current_turn(pending) {
            return;
        }
        pending.stop_error.set(Some(error.clone()));
        pending.reject_failure(error.clone());
        worker.reject_failure(error);
        self.kill(worker.child.pid());
        self.finish_pending_turn(worker, pending);
        self.remove_worker(worker);
    }

    pub(super) fn mark_activity(self: &Rc<Self>, worker: &Rc<Worker>) {
        worker.last_activity_at.set(now_ms());
        if let Some(pending) = worker.pending_turn.get() {
            self.arm_inactivity_timeout(worker, &pending);
        }
    }

    pub(super) fn finish_pending_turn(&self, worker: &Worker, pending: &Rc<Turn>) {
        if worker.is_current_turn(pending) {
            worker.pending_turn.set(None);
        }
        pending.approval_abort.abort();
        drop(pending.abort_listener.take());
        pending.total_timeout.clear();
        pending.inactivity_timeout.clear();
        pending.cancel_grace_timeout.clear();
    }

    pub(super) fn with_diagnostics(&self, worker: &Worker, error: JsError) -> JsError {
        if error.is(TURN_CANCELLED) || error.is(EXTRA_WORKSPACES_UNSUPPORTED) {
            return error;
        }
        with_stderr(&error, worker.stderr.borrow().text.text())
    }
}

/// The error with what Kimi wrote on stderr, unless it says that already.
pub fn with_stderr(error: &JsError, stderr: &str) -> JsError {
    let normalized = normalize_kimi_acp_error(error);
    let stderr = trim(stderr);
    if stderr.is_empty() || normalized.message().contains(stderr) {
        return normalized;
    }
    JsError::new(format!("{}\n\nKimi stderr:\n{stderr}", normalized.message())).with_cause(normalized)
}

fn build_prompt(input: &UserMessageInput, instructions: Option<&str>) -> String {
    let slash_command = is_slash_command(&input.text);
    let turn_text = if slash_command { input.text.clone() } else { prepend_private_turn_instructions(&input.text, input.turn_instructions.as_deref()) };
    let mut prompt = match instructions.filter(|instructions| !instructions.is_empty() && !slash_command) {
        Some(instructions) => format!("[Bridge Instructions]\n{instructions}\n[/Bridge Instructions]\n\n[User Message]\n{turn_text}"),
        None => turn_text,
    };
    for file in &input.files {
        prompt.push_str("\nAttachment: ");
        prompt.push_str(file);
    }
    prompt
}
