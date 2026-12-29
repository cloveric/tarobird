//! One native turn: its start, its silence, its end.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::errors::{cancellation_unconfirmed, steering_rejected, turn_cancelled, with_failed_turn_usage};
use tb_engine_api::{AppPlatformTools, ApprovalHandler, EngineStreamEvent, EventSink, HistoryAnchor, HistoryBoundary, Locale, SteerInput, TextEvent};
use tb_engine_kit::Env;
use tb_engine_kit::turn_cancellation::is_teamwork_stop;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::timer::set_timeout;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, json, obj, time};
use tb_media::codex_web_citations::{CodexWebCitationOptions, render_codex_web_citations};
use tb_protocol::approval_mode::ApprovalMode;
use tokio::time::Instant;

use super::diagnostics::ProtocolDiagnostic;
use super::errors::{self, WriterConflict, is_active_writer_conflict, read_error_message, turn_status};
use super::items::read_turn_usage;
use super::process::{real_pid, rounded};
use super::readers::{ModelSettings, read_turn_items};
use super::rpc::RequestOptions;
use super::turn::{InactivityTimer, PendingTurn, TurnOutcome};
use super::{CODEX_APP_SERVER_TURN_INTERRUPT_TIMEOUT_MS, CODEX_APP_SERVER_TURN_STEER_TIMEOUT_MS, CodexAppServerAdapter, next_turn};
use tb_engine_kit::generated_files::{append_unique_send_image_tag, send_image_tag};
use tb_engine_kit::thread_writer_lock::{render_thread_writer_lock_diagnosis, resolve_codex_home};

const SCOPED_STOP_LIMIT_MS: u64 = 6_000;

/// What a turn's own model or effort means for the thread's later turns.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingChange {
    Override,
    Restore,
}

#[derive(Default)]
pub(super) struct TurnStart {
    pub prompt: String,
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
    pub on_engine_event: Option<EventSink>,
    pub on_approval_request: Option<ApprovalHandler>,
    pub abort_signal: Option<AbortSignal>,
    /// `None` runs without any time limit.
    pub timeout_ms: Option<u64>,
    pub app_platform_tools: Option<AppPlatformTools>,
    pub app_context: Option<String>,
    /// A side turn owns no parent approvals/questions; delivery uses its own receiver.
    pub side: bool,
    /// Native input items after the prompt, e.g. side `localImage` attachments.
    pub extra_input: Vec<Value>,
    /// turn/start `model`/`effort`; Codex keeps them for this thread's later turns.
    pub settings: ModelSettings,
    /// The turn asked for an effort only; its model was added to it.
    pub effort_first: bool,
    pub execution_context: Option<String>,
    pub effort_change: Option<SettingChange>,
    pub model_change: Option<SettingChange>,
    /// Sent with every turn, so a thread never keeps folders from an earlier one.
    pub extra_workspaces: Vec<String>,
}

/// What `turn/start` needs once its answer arrives.
struct Started {
    generation: u64,
    settings: ModelSettings,
    effort_change: Option<SettingChange>,
    model_change: Option<SettingChange>,
}

struct TurnResult {
    text: String,
    usage: Option<tb_engine_api::AdapterUsage>,
    error_message: Option<String>,
}

fn resolve_turn_approval_policy(approval_mode: ApprovalMode) -> &'static str {
    // Missing UI callbacks must never turn normal mode into automatic approval.
    // Native requests without an owner are explicitly declined by the adapter.
    if approval_mode == ApprovalMode::Normal { "on-request" } else { "never" }
}

fn with_tag(text: &str, tag: &str) -> String {
    let text = trim(text);
    if text.is_empty() { tag.to_owned() } else { format!("{text}\n{tag}") }
}

impl CodexAppServerAdapter {
    pub(super) async fn start_turn(&self, thread_id: &str, approval_mode: ApprovalMode, mut input: TurnStart) -> Res<TurnOutcome> {
        if self.pending_turns.borrow().contains_key(thread_id) {
            tb_js::bail!("Codex thread {thread_id} already has an in-flight turn");
        }
        let params = self.turn_start_params(thread_id, approval_mode, &mut input);
        // Forward command approvals only in "normal" mode; in bypass/full-auto the user
        // opted out, so the turn runs with approvalPolicy "never" and Codex never asks
        // (mirrors the `approvalMode === "normal"` gate in the Claude/Antigravity/process
        // adapters). Without this, even a yolo/bypass instance prompted for e.g. rm -rf.
        let gated_approval_request = input.on_approval_request.clone().filter(|_| !input.side && approval_mode == ApprovalMode::Normal);
        let pricing = self.turn_pricing(thread_id, input.settings.0.as_deref());
        let outcome = Deferred::new();
        let settled = outcome.promise();
        let pending = Rc::new(PendingTurn {
            thread_id: thread_id.to_owned(),
            pricing,
            streamed: RefCell::default(),
            web_sources: RefCell::default(),
            final_text: RefCell::default(),
            generated_image_tags: RefCell::default(),
            usage: RefCell::default(),
            usage_watermark: Cell::new(None),
            notification_error: RefCell::default(),
            terminal_error_timer: RefCell::default(),
            mixed_artifact_turn: Cell::new(false),
            child_work: Rc::default(),
            unfinished_command_ids: RefCell::default(),
            scoped_stop_requested: Cell::new(false),
            error_message: RefCell::default(),
            turn_id: RefCell::default(),
            held_lines: RefCell::default(),
            stderr_offset: self.stderr_seen_chars.get(),
            started_at: time::now_ms(),
            last_activity: RefCell::default(),
            last_inactivity_at: Cell::new(None),
            on_progress: input.on_progress,
            on_approval_request: RefCell::new(gated_approval_request),
            on_user_input_request: RefCell::new(input.on_approval_request.filter(|_| !input.side)),
            app_platform_tools: RefCell::new(input.app_platform_tools),
            app_tool_calls: Rc::default(),
            interactions: AbortController::new(),
            on_engine_event: input.on_engine_event,
            aborted_before_turn_id: Cell::new(false),
            ephemeral: input.side,
            timeout: RefCell::default(),
            inactivity: InactivityTimer::default(),
            inactivity_timeout_disabled: input.timeout_ms.is_none(),
            abort_listener: RefCell::default(),
            outcome,
        });

        if let Some(timeout_ms) = input.timeout_ms {
            let (this, waiting) = (self.clone(), pending.clone());
            let timer = set_timeout(timeout_ms, move || {
                let message = format!("Codex app-server turn timed out after {} minutes", rounded(timeout_ms, 60_000));
                let error = this.with_diagnostics(&this.with_app_server_state(&message, Some(&waiting)), Some(waiting.stderr_offset));
                this.abort_turn(&waiting, error);
            });
            *pending.timeout.borrow_mut() = Some(timer);
        }
        self.pending_turns.borrow_mut().insert(thread_id.to_owned(), pending.clone());
        self.schedule_turn_inactivity_timeout(&pending);

        if let Some(signal) = &input.abort_signal {
            if signal.is_aborted() {
                self.abort_turn(&pending, turn_cancelled("Task was stopped before engine admission"));
                return settled.await;
            }
            let (this, waiting, reason) = (self.clone(), pending.clone(), signal.clone());
            let guard = signal.on_abort(move |_| this.turn_aborted(&waiting, &reason));
            *pending.abort_listener.borrow_mut() = Some(guard);
        }
        self.unresolved_turn_starts.borrow_mut().entry(thread_id.to_owned()).or_default().push(pending.clone());
        if input.effort_change == Some(SettingChange::Override) {
            self.thread_overridden_effort.borrow_mut().insert(thread_id.to_owned());
        }
        if input.model_change == Some(SettingChange::Override) {
            self.thread_overridden_model.borrow_mut().insert(thread_id.to_owned());
        }
        let started =
            Started { generation: self.child_generation.get(), settings: input.settings, effort_change: input.effort_change, model_change: input.model_change };
        let answer = self.request("turn/start", params, RequestOptions::default().non_blocking());
        let this = self.clone();
        tb_js::spawn(async move {
            let answer = answer.await;
            this.forget_start(&pending);
            match answer {
                Ok(result) => this.turn_start_answered(&pending, &result, &started),
                Err(error) => this.turn_start_failed(&pending, error, started.generation).await,
            }
        });
        settled.await
    }

    fn turn_start_params(&self, thread_id: &str, approval_mode: ApprovalMode, input: &mut TurnStart) -> Value {
        let is_bypass = approval_mode == ApprovalMode::Bypass;
        let full_access = || json!({ "type": "dangerFullAccess" });
        // Each side keeps its negotiated policy. Never use parent callbacks or
        // change the parent thread when enabling tools on an ephemeral fork.
        let inherits_tools = self.side_threads.borrow().get(thread_id).is_some_and(|side| side.inherited_tools);
        let sandbox_policy = match (input.side, inherits_tools) {
            (true, false) => Some(json!({ "type": "readOnly", "networkAccess": false })),
            _ if self.config_path.is_none() => None,
            _ if is_bypass => Some(full_access()),
            (true, true) => Some(json!({ "type": "workspaceWrite", "networkAccess": true })),
            (false, _) => {
                let writable_roots = Some(&input.extra_workspaces).filter(|extra| !extra.is_empty());
                Some(obj! { "type": "workspaceWrite", "writableRoots" ?: writable_roots })
            }
        };
        let set = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
        let context = |value: &Option<String>| set(value).map(|value| json!({ "kind": "application", "value": value }));
        let additional_context = obj! { "tarocub.app" ?: context(&input.app_context), "tarobot.execution" ?: context(&input.execution_context) };
        let additional_context = Some(additional_context).filter(|context| context.as_object().is_some_and(|context| !context.is_empty()));
        let mut items = vec![json!({ "type": "text", "text": input.prompt, "text_elements": [] })];
        items.append(&mut input.extra_input);
        obj! {
            "threadId": thread_id,
            "approvalPolicy": if input.side { "never" } else { resolve_turn_approval_policy(approval_mode) },
            "sandboxPolicy" ?: sandbox_policy,
            "additionalContext" ?: additional_context,
            // Thread serviceTier is already applied via app-server startup flags plus thread/start
            // and thread/resume (which safely retry without serviceTier on older CLIs before any
            // turn is submitted). Omitting serviceTier on turn/start inherits the thread tier and
            // avoids -32602 rejections on older turn/start schemas without ever replaying input.
            // The key the turn itself was asked with comes first.
            "effort" ?: input.settings.1.as_ref().filter(|_| input.effort_first),
            "model" ?: input.settings.0.as_ref(),
            "effort" ?: input.settings.1.as_ref().filter(|_| !input.effort_first),
            "input": items,
        }
    }

    fn forget_start(&self, pending: &Rc<PendingTurn>) {
        let mut starts = self.unresolved_turn_starts.borrow_mut();
        if let Some(waiting) = starts.get_mut(&pending.thread_id) {
            waiting.retain(|turn| !Rc::ptr_eq(turn, pending));
            if waiting.is_empty() {
                starts.remove(&pending.thread_id);
            }
        }
    }

    fn turn_start_answered(&self, pending: &Rc<PendingTurn>, result: &Value, started: &Started) {
        let thread_id = pending.thread_id.as_str();
        let restore = |change: Option<SettingChange>,
                       value: &Option<String>,
                       overridden: &RefCell<std::collections::HashSet<String>>,
                       baseline: &RefCell<std::collections::HashMap<String, String>>| {
            if change == Some(SettingChange::Restore) {
                overridden.borrow_mut().remove(thread_id);
                if let Some(value) = value.as_ref().filter(|value| !value.is_empty()) {
                    baseline.borrow_mut().insert(thread_id.to_owned(), value.clone());
                }
            }
        };
        restore(started.effort_change, &started.settings.1, &self.thread_overridden_effort, &self.thread_baseline_effort);
        restore(started.model_change, &started.settings.0, &self.thread_overridden_model, &self.thread_baseline_model);
        self.resumed_threads.borrow_mut().remove(thread_id);
        self.unused_threads.borrow_mut().remove(thread_id);
        // The turn/start response carries the turn id immediately (the turn
        // itself runs async); capture it so abort/inactivity can interrupt and so
        // this turn's notifications can be told apart from any other turn running
        // on the same thread. This response is id-correlated, so it is the
        // authoritative source for the turn id.
        let turn = result.prop("turn");
        let Some(started_id) = super::readers::text(turn, "id") else { return };
        if self.is_tracked(pending) && !pending.has_turn_id() {
            // An interrupt is best-effort. The server may have attached this
            // input to a turn we already stopped tracking. Its events are
            // fenced, so registering it would wait forever. Never replay it.
            if self.is_retired(thread_id, started_id) {
                self.pending_turns.borrow_mut().shift_remove(thread_id);
                self.loaded_threads.borrow_mut().remove(thread_id);
                // The response identifies the stopped turn. Unrelated buffered
                // notifications may still belong to a live goal on this thread.
                *pending.turn_id.borrow_mut() = Some(started_id.to_owned());
                self.flush_unidentified_turn_lines(pending);
                self.reject_turn(pending, cancellation_unconfirmed(None, Some("merged")));
                self.notify_idle_waiters_if_idle();
                return;
            }
            // A wake can start in the gap between sending turn/start and its
            // response. Codex may append the input to that native review.
            // Settle the accepted input exactly once; calls on a mixed turn
            // cannot prove which input authorized their side effects.
            let is_wake = self.artifact_wakes.borrow().get(thread_id).is_some_and(|wake| wake.turn_id == started_id);
            let root_id = turn.and_then(|turn| turn.str_prop("rootTurnId"));
            let joins_delivery = root_id
                .is_some_and(|root_id| root_id != started_id && self.artifact_owners.borrow().get(root_id).is_some_and(|root| root.thread_id == thread_id));
            if is_wake || joins_delivery {
                self.finish_artifact_wake(thread_id, None, true);
                pending.app_platform_tools.borrow_mut().take();
                pending.on_approval_request.borrow_mut().take();
                pending.on_user_input_request.borrow_mut().take();
                pending.mixed_artifact_turn.set(true);
            }
            self.register_turn_id(pending, started_id);
        } else if pending.aborted_before_turn_id.get() {
            // The turn was aborted during the id-unknown window: it is no longer
            // tracked, but the app-server started it anyway and still holds the
            // thread's writer. Interrupt it now that it is addressable.
            pending.aborted_before_turn_id.set(false);
            *pending.turn_id.borrow_mut() = Some(started_id.to_owned());
            self.retire_interrupted_turn(thread_id, started_id);
            self.interrupt_turn(thread_id, Some(started_id));
            self.flush_unidentified_turn_lines(pending);
        }
        // Only this id-correlated answer proves which turn the input started.
        // A side turn lives on an ephemeral thread and is no place in history.
        if !pending.ephemeral && self.is_tracked(pending) {
            emit_history_anchor(thread_id, started_id, pending.on_engine_event.clone());
        }
    }

    async fn turn_start_failed(&self, pending: &Rc<PendingTurn>, error: JsError, generation: u64) {
        let thread_id = pending.thread_id.as_str();
        if !self.owns_thread(pending) {
            pending.aborted_before_turn_id.set(false);
            self.flush_unidentified_turn_lines(pending);
            self.notify_idle_waiters_if_idle();
            return;
        }
        self.pending_turns.borrow_mut().shift_remove(thread_id);
        self.notify_idle_waiters_if_idle();
        if is_active_writer_conflict(&error) {
            self.loaded_threads.borrow_mut().remove(thread_id);
            let diagnosed = self.describe_active_writer_conflict(thread_id, error.clone(), generation).await;
            self.drain_unidentified_turn_lines(pending, error.message());
            self.reject_turn(pending, diagnosed);
            return;
        }
        self.drain_unidentified_turn_lines(pending, error.message());
        // turn/started may already have named a native turn. Stop that turn
        // rather than leave it running unobserved; nothing is resent.
        if let Some(turn_id) = pending.turn_id() {
            self.remember_retired_turn(thread_id, &turn_id);
            self.interrupt_turn(thread_id, Some(&turn_id));
        }
        // A request-level RPC error does not provide a native terminal receipt
        // or a documented admission guarantee. Never infer safe input replay
        // from its message or the absence of a turn id.
        let error = if pending.scoped_stop_requested.get() { cancellation_unconfirmed(Some(error), None) } else { error };
        self.reject_turn(pending, error);
    }

    fn turn_aborted(&self, pending: &Rc<PendingTurn>, signal: &AbortSignal) {
        if is_teamwork_stop(Some(signal)) && !pending.scoped_stop_requested.get() {
            pending.scoped_stop_requested.set(true);
            pending.interactions.abort();
            pending.inactivity.clear();
            let (this, waiting) = (self.clone(), pending.clone());
            let limit = set_timeout(SCOPED_STOP_LIMIT_MS, move || this.abort_turn(&waiting, cancellation_unconfirmed(None, None)));
            let replaced = pending.timeout.borrow_mut().replace(limit);
            drop(replaced);
            self.interrupt_turn(&pending.thread_id, pending.turn_id().as_deref());
            return;
        }
        self.abort_turn(pending, JsError::new("Codex app-server turn aborted"));
    }

    /// Thread-scoped abort: reject and evict only this turn's thread. Never
    /// destroy the shared child for one turn's timeout/abort — that would
    /// kill other concurrent conversations. A truly wedged child is still
    /// caught by the next thread/resume|thread/read request (destroy_on_timeout).
    /// turn/interrupt tells the app-server to stop executing server-side too;
    /// without it the engine kept running the turn after /stop.
    pub(super) fn abort_turn(&self, pending: &Rc<PendingTurn>, error: JsError) {
        let thread_id = pending.thread_id.as_str();
        let owns_thread = self.owns_thread(pending);
        // Another turn owning the thread does not mean this one is gone: it may
        // still be tracked by its own turn id (overlapping turns on one thread).
        if !owns_thread && self.pending_turns.borrow().contains_key(thread_id) && !self.is_tracked(pending) {
            return;
        }
        self.evict_turn(pending, error.message());
        self.reject_turn(pending, error);
        self.notify_idle_waiters_if_idle();
    }

    /// Stops following the turn and tells the app-server to end it.
    fn evict_turn(&self, pending: &Rc<PendingTurn>, reason: &str) {
        let thread_id = pending.thread_id.as_str();
        if self.owns_thread(pending) {
            self.pending_turns.borrow_mut().shift_remove(thread_id);
        }
        self.loaded_threads.borrow_mut().remove(thread_id);
        let turn_id = pending.turn_id();
        match &turn_id {
            // No id yet: the interrupt cannot be addressed. Remember to send it
            // when the turn/start response resolves the id, or the server-side
            // turn keeps running and wedges the thread's writer.
            None => pending.aborted_before_turn_id.set(true),
            Some(turn_id) => self.retire_interrupted_turn(thread_id, turn_id),
        }
        self.interrupt_turn(thread_id, turn_id.as_deref());
        self.drain_unidentified_turn_lines(pending, reason);
    }

    fn release_turn(&self, pending: &Rc<PendingTurn>) {
        pending.interactions.abort();
        let timers = (pending.timeout.borrow_mut().take(), pending.terminal_error_timer.borrow_mut().take());
        drop(timers);
        pending.inactivity.clear();
        let listener = pending.abort_listener.borrow_mut().take();
        drop(listener);
        self.forget_turn_id(pending);
    }

    pub(super) fn reject_turn(&self, pending: &Rc<PendingTurn>, error: JsError) {
        self.release_turn(pending);
        let error = with_failed_turn_usage(error, pending.usage.borrow().as_ref());
        pending.outcome.reject(error);
    }

    pub(super) fn resolve_turn(&self, pending: &Rc<PendingTurn>, outcome: TurnOutcome) {
        self.release_turn(pending);
        pending.outcome.resolve(outcome);
    }

    pub(super) fn note_turn_activity(&self, thread_id: &str, method: &str, turn_id: Option<&str>) {
        let pending = self.find_pending_turn(thread_id, turn_id).or_else(|| self.pending_turn(thread_id).filter(|current| !current.has_turn_id()));
        let Some(pending) = pending else { return };
        if turn_id.is_some_and(|turn_id| pending.is_turn(turn_id)) && pending.terminal_error_timer.borrow().is_some() {
            let timer = pending.terminal_error_timer.borrow_mut().take();
            drop(timer);
        }
        let at = time::now_ms();
        *pending.last_activity.borrow_mut() = Some((at, method.to_owned()));
        *self.last_turn_activity.borrow_mut() = Some(ProtocolDiagnostic {
            at,
            id: None,
            method: method.to_owned(),
            thread_id: Some(thread_id.to_owned()),
            child_generation: self.child_generation.get(),
            status: None,
        });
        self.schedule_turn_inactivity_timeout(&pending);
    }

    fn schedule_turn_inactivity_timeout(&self, pending: &Rc<PendingTurn>) {
        let Some(timeout_ms) = self.turn_inactivity_timeout_ms.filter(|_| !pending.inactivity_timeout_disabled) else {
            pending.inactivity.clear();
            return;
        };
        pending.inactivity.deadline.set(Some(Instant::now() + Duration::from_millis(timeout_ms)));
        if pending.inactivity.timer.borrow().is_none() {
            self.watch_turn_inactivity(pending, timeout_ms, timeout_ms);
        }
    }

    fn watch_turn_inactivity(&self, pending: &Rc<PendingTurn>, wait_ms: u64, timeout_ms: u64) {
        let (this, waiting) = (self.clone(), pending.clone());
        let timer = set_timeout(wait_ms, move || {
            let Some(deadline) = waiting.inactivity.deadline.get() else { return };
            let left = deadline.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                this.watch_turn_inactivity(&waiting, left.as_micros().div_ceil(1000) as u64, timeout_ms);
                return;
            }
            let own_timer = waiting.inactivity.timer.borrow_mut().take();
            this.turn_became_inactive(&waiting, timeout_ms);
            drop(own_timer);
        });
        let replaced = pending.inactivity.timer.borrow_mut().replace(timer);
        drop(replaced);
    }

    fn turn_became_inactive(&self, pending: &Rc<PendingTurn>, timeout_ms: u64) {
        if !self.is_tracked(pending) {
            return;
        }
        pending.last_inactivity_at.set(Some(time::now_ms()));
        self.evict_turn(pending, "Codex app-server turn became inactive");
        let message = format!("Codex app-server turn became inactive after {} minutes", rounded(timeout_ms, 60_000));
        let error = self.with_diagnostics(&self.with_app_server_state(&message, Some(pending)), Some(pending.stderr_offset));
        self.reject_turn(pending, error);
        self.notify_idle_waiters_if_idle();
        // Thread-scoped: do not destroy the shared child for one turn's
        // inactivity; other concurrent turns keep running. A wedged child is
        // caught by the next thread/resume|read timeout (destroy_on_timeout).
    }

    pub(super) async fn describe_active_writer_conflict(&self, thread_id: &str, error: JsError, child_generation: u64) -> JsError {
        if errors::writer_conflict(&error).is_some() {
            return error;
        }
        let child = self.child.borrow().clone().filter(|_| child_generation == self.child_generation.get());
        let own_pid = child.as_ref().and_then(real_pid);
        let codex_home = resolve_codex_home(self.engine_home_path.as_deref(), &Env::current());
        let holder = (self.find_writer_lock_holder)(codex_home, thread_id.to_owned(), own_pid).await.ok().flatten();
        let is_own_child = holder.as_ref().is_some_and(|holder| holder.is_own_child);
        let message = format!("{}\n\n{}", error.message(), render_thread_writer_lock_diagnosis(holder.as_ref()));
        errors::active_writer_conflict(message, WriterConflict { child_generation, is_own_child })
    }

    /// Best-effort server-side stop for an aborted or inactive turn (verified
    /// protocol method: turn/interrupt, requires threadId + turnId — codex 0.139
    /// app-server JSON schema). Fire-and-forget: the local rejection already
    /// happened; this only stops the engine from continuing to execute. turnId is
    /// briefly unknown until the turn/start response arrives — in that window
    /// there is no addressable turn to interrupt yet, so this is a no-op HERE;
    /// the caller marks `aborted_before_turn_id` and the `turn/start` response
    /// handler sends the deferred interrupt once the id lands.
    pub(super) fn interrupt_turn(&self, thread_id: &str, turn_id: Option<&str>) {
        let Some(turn_id) = turn_id.filter(|turn_id| !turn_id.is_empty() && self.has_child()) else { return };
        let options = RequestOptions::within(CODEX_APP_SERVER_TURN_INTERRUPT_TIMEOUT_MS).non_blocking();
        let interrupt = self.request("turn/interrupt", json!({ "threadId": thread_id, "turnId": turn_id }), options);
        self.end_turn_commands(thread_id, turn_id, interrupt);
    }

    pub(super) fn track_live_command(&self, method: &str, thread_id: &str, turn_id: &str, item: Option<&Value>) {
        let Some(id) = item.filter(|item| item.str_prop("type") == Some("commandExecution")).and_then(|item| item.str_prop("id")) else { return };
        let children = self.engine_children.borrow().clone();
        if method == "item/started" {
            self.live_commands.borrow_mut().insert(id.to_owned(), (thread_id.to_owned(), turn_id.to_owned()));
            children.inspect(|children| children.started(id, false));
        } else {
            self.live_commands.borrow_mut().remove(id);
            children.inspect(|children| children.finished(id));
        }
    }

    /// An interrupt leaves the turn's shell commands running as background
    /// terminals (seen on codex 0.179). End those of this turn; a terminal that
    /// another turn left running on purpose stays.
    pub(super) fn end_turn_commands(&self, thread_id: &str, turn_id: &str, interrupt: Promise<Value>) {
        let (this, owner) = (self.clone(), (thread_id.to_owned(), turn_id.to_owned()));
        tb_js::spawn(async move {
            if interrupt.await.is_err() || !this.live_commands.borrow().values().any(|turn| *turn == owner) {
                return;
            }
            let options = RequestOptions::within(CODEX_APP_SERVER_TURN_INTERRUPT_TIMEOUT_MS).non_blocking();
            let Ok(list) = this.request("thread/backgroundTerminals/list", json!({ "threadId": owner.0 }), options.clone()).await else { return };
            for terminal in list.prop("data").and_then(Value::as_array).into_iter().flatten() {
                let owned = terminal.str_prop("itemId").is_some_and(|id| this.live_commands.borrow().get(id) == Some(&owner));
                if owned {
                    let params = json!({ "threadId": owner.0, "processId": terminal["processId"] });
                    // One terminal may already have exited. Still check the remaining owners.
                    let _ = this.request("thread/backgroundTerminals/terminate", params, options.clone()).await;
                }
            }
        });
    }

    /// Once the local owner is gone, a late item or completion could otherwise
    /// be adopted by the next turn before its own turn/start response arrives.
    pub(super) fn retire_interrupted_turn(&self, thread_id: &str, turn_id: &str) {
        self.remember_retired_turn(thread_id, turn_id);
        if let Some(watcher) = self.goal_watcher(thread_id).filter(|watcher| watcher.is_active_turn(turn_id)) {
            watcher.active_turn_id.borrow_mut().take();
            watcher.final_text.borrow_mut().take();
            self.settle_goal_after_final_turn(thread_id, &watcher);
        }
    }

    pub(super) fn can_steer(&self, session_id: &str) -> bool {
        self.pending_turn(session_id).is_some_and(|pending| pending.has_turn_id()) && self.has_child()
    }

    pub(super) fn can_steer_goal(&self, session_id: &str) -> bool {
        self.goal_turn_id(session_id).is_some() && self.has_child()
    }

    /// The turn that Codex runs for the thread's goal now, if it may go on.
    fn goal_turn_id(&self, session_id: &str) -> Option<String> {
        let watcher = self.goal_watcher(session_id).filter(|watcher| watcher.is_pursuing())?;
        watcher.active_turn_id.borrow().clone()
    }

    /// Inject additional user input into this session's currently running turn
    /// (verified protocol method: turn/steer, requires threadId +
    /// expectedTurnId + input — codex 0.139 app-server JSON schema). The engine folds the text
    /// into the active turn as a new user message and course-corrects. Returns
    /// false when there is no addressable turn (none running, turnId not yet
    /// known, or expectedTurnId no longer matches because the turn just ended) —
    /// callers fall back to a normal queued message so the input is never lost.
    /// Pending turns are keyed by thread id; a bound session's id IS its thread id,
    /// so a brand-new chat whose first turn has not persisted a binding yet
    /// simply misses here and queues normally.
    pub(super) async fn steer(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        let turn_id = self.pending_turn(session_id).and_then(|pending| pending.turn_id());
        self.steer_turn(session_id, turn_id, input, None).await
    }

    pub(super) async fn steer_goal(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        let source = self.goal_watcher(session_id).and_then(|watcher| watcher.source_message_id.clone());
        self.steer_turn(session_id, self.goal_turn_id(session_id), input, source.as_deref()).await
    }

    async fn steer_turn(&self, session_id: &str, turn_id: Option<String>, input: SteerInput, goal_source: Option<&str>) -> Res<bool> {
        let Some(turn_id) = turn_id.filter(|_| self.has_child()) else { return Ok(false) };
        let mut items = Vec::new();
        if !trim(&input.text).is_empty() || input.media.is_empty() {
            items.push(json!({ "type": "text", "text": input.text }));
        }
        for item in &input.media {
            let url = format!("data:{};base64,{}", item.str_prop("mime").unwrap_or_default(), item.str_prop("data").unwrap_or_default());
            items.push(json!({ "type": "image", "url": url }));
        }
        let mut params = json!({ "threadId": session_id, "expectedTurnId": turn_id, "input": items });
        // Autonomous turns have no turn/start instructions. An owner steer
        // belongs to the running goal, not to a new user delivery.
        if let Some(id) = goal_source.filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))) {
            let value = format!("Cross-Bot CLI context for THIS goal: append --context-message {id} to messages send. Use only while this goal runs.");
            params["additionalContext"] = json!({ "tarocub.app": { "kind": "application", "value": value } });
        }
        match self.request("turn/steer", params, RequestOptions::within(CODEX_APP_SERVER_TURN_STEER_TIMEOUT_MS).non_blocking()).await {
            Ok(_) => Ok(true),
            // Only the app-server's own answer that this turn is not (or no longer)
            // the active one proves the input was never appended. Timeouts, lost
            // children and any other reply stay uncertain for the caller.
            Err(error) if input.throw_on_error => Err(if errors::is_steer_turn_refusal(&error) { steering_rejected("stale") } else { error }),
            Err(_) => Ok(false),
        }
    }

    pub(super) fn add_generated_image_tag(&self, pending: &Rc<PendingTurn>, file_path: &str) {
        let tag = send_image_tag(file_path);
        if pending.generated_image_tags.borrow().contains(&tag) {
            return;
        }
        pending.generated_image_tags.borrow_mut().push(tag.clone());
        let text = append_unique_send_image_tag(&pending.answer(), file_path);
        *pending.final_text.borrow_mut() = Some(text);
        if let Some(sink) = &pending.on_engine_event {
            let text = TextEvent { text: tag, delta: false, session_id: Some(pending.thread_id.clone()) };
            drop(sink(EngineStreamEvent::AssistantText(text)));
        }
    }

    pub(super) async fn complete_turn(&self, turn_id: Option<&str>, pending: &Rc<PendingTurn>) -> Res {
        // Local bridge-side failures (for example, a rejected approval callback)
        // remain fatal. App-server `error` notifications are handled separately:
        // they may be retryable, so turn/completed is the authority for success.
        let own_error = || pending.error_message.borrow().clone().filter(|message| !message.is_empty()).map(JsError::new);
        if let Some(error) = own_error() {
            self.reject_turn(pending, error);
            return Ok(());
        }
        let mut text = pending.answer();
        for tag in pending.generated_image_tags.borrow().iter() {
            if !text.contains(tag.as_str()) {
                text = with_tag(&text, tag);
            }
        }
        if text.is_empty() && pending.ephemeral {
            let usage = pending.usage.borrow().clone();
            self.resolve_turn(pending, TurnOutcome { text, usage });
            return Ok(());
        }
        if text.is_empty() {
            let result = self.read_turn_result(turn_id, pending).await?;
            if let Some(usage) = result.usage {
                *pending.usage.borrow_mut() = Some(usage);
            }
            if let Some(message) = result.error_message {
                self.reject_turn(pending, JsError::new(message));
                return Ok(());
            }
            text = result.text;
        }
        if trim(&text).is_empty()
            && let Some(error) = own_error()
        {
            self.reject_turn(pending, error);
            return Ok(());
        }
        let text = {
            let sources = pending.web_sources.borrow();
            let options = CodexWebCitationOptions { sources: sources.as_ref(), preserve_unresolved: true, ..Default::default() };
            render_codex_web_citations(&text, Locale::En, options)
        };
        let usage = pending.usage.borrow().clone();
        self.resolve_turn(pending, TurnOutcome { text, usage });
        Ok(())
    }

    async fn read_turn_result(&self, turn_id: Option<&str>, pending: &Rc<PendingTurn>) -> Res<TurnResult> {
        let thread_id = pending.thread_id.as_str();
        let options = RequestOptions::named("thread/read", self.thread_read_timeout_ms).destroy_on_timeout();
        let result = self.request("thread/read", json!({ "threadId": thread_id, "includeTurns": true }), options).await?;
        let turns = result.prop("thread").and_then(|thread| thread.arr_prop("turns")).map(Vec::as_slice).unwrap_or_default();
        let target = match turn_id {
            Some(turn_id) => turns.iter().find(|turn| turn.str_prop("id") == Some(turn_id)),
            None => turns.last(),
        };
        if turn_id.is_some() && target.is_none() {
            let message = "Codex turn result unavailable: the requested turn is missing; no other turn was substituted.";
            return Ok(TurnResult { text: String::new(), usage: None, error_message: Some(message.to_owned()) });
        }
        let error_message = read_error_message(target.and_then(|turn| turn.prop("error"))).filter(|_| turn_status(target) == Some("failed"));
        if error_message.is_some() {
            return Ok(TurnResult { text: String::new(), usage: read_turn_usage(target, &pending.pricing), error_message });
        }
        let items = target.and_then(|turn| turn.prop("items"));
        self.recover_web_search_sources(thread_id, items, Some(pending));
        let items = read_turn_items(items, pending.web_sources.borrow().as_ref());
        let mut text = trim(&items.text).to_owned();
        for path in &items.generated_image_paths {
            let tag = send_image_tag(path);
            if !text.contains(&tag) {
                text = with_tag(&text, &tag);
            }
        }
        Ok(TurnResult { text, usage: read_turn_usage(target, &pending.pricing), error_message: None })
    }

    pub(super) fn finish_completing_turn(&self) {
        self.completing_turns.set(self.completing_turns.get().saturating_sub(1));
        self.notify_idle_waiters_if_idle();
    }

    /// Thread-scoped: reject and evict only THIS thread. The child is shared by
    /// every concurrent conversation, so we must NOT destroy it for one
    /// thread's fault (e.g. an unsupported server request) — that would tear down
    /// unrelated healthy turns. Genuine child-level faults (close/error/oversized
    /// protocol line) still fail_all_pending via their own handlers, and a wedged
    /// child is caught by the next thread/resume|read timeout (destroy_on_timeout).
    pub(super) fn fail_pending_turn(&self, thread_id: &str, message: &str) {
        let pending = self.pending_turns.borrow_mut().shift_remove(thread_id);
        let Some(pending) = pending else { return };
        self.loaded_threads.borrow_mut().remove(thread_id);
        self.drain_unidentified_turn_lines(&pending, message);
        let error = self.with_diagnostics(&self.with_app_server_state(message, Some(&pending)), Some(pending.stderr_offset));
        self.reject_turn(&pending, error);
        self.notify_idle_waiters_if_idle();
    }
}

fn emit_history_anchor(thread_id: &str, turn_id: &str, sink: Option<EventSink>) {
    let Some(sink) = sink else { return };
    let anchor = HistoryAnchor {
        session_id: thread_id.to_owned(),
        input_id: turn_id.to_owned(),
        rewind: true,
        fork: true,
        fork_boundary: Some(HistoryBoundary::AfterTurn),
        data: None,
    };
    // An anchor is an offer. Losing one never fails the turn.
    tb_js::spawn(async move {
        next_turn().await;
        drop(sink(EngineStreamEvent::HistoryAnchor { anchor }));
    });
}
