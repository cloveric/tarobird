//! One host turn: written, stopped by its caller, and settled.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::{AdapterResponse, AdapterUsage, EngineStreamEvent, EventSink, NativeInputState, SteeringApplication, UserMessageInput};
use tb_engine_kit::turn_cancellation::{app_stop_kill_options, is_teamwork_stop};
use tb_js::hash::uuid;
use tb_js::{AbortController, Deferred, JsError, Promise, Res, Value, bail, json, obj};

use super::ClaudeStreamAdapter;
use super::send::review_owner;
use super::types::*;
use crate::clock::now_ms;
use crate::kill::kill_process_tree;
use crate::native_control::ClaudeCommandState;
use crate::text::replaced_before_write;

/// Claude has the message.
pub(super) const STEER_ADMITTED: &[ClaudeCommandState] = &[ClaudeCommandState::Queued, ClaudeCommandState::Started];

thread_local! {
    static NEXT_PENDING_TURN_ID: Cell<u64> = const { Cell::new(0) };
}

fn next_pending_turn_id() -> u64 {
    NEXT_PENDING_TURN_ID.with(|next| {
        next.set(next.get() + 1);
        next.get()
    })
}

#[derive(Default)]
pub(super) struct SendTurn {
    pub internal: bool,
    pub host_command: bool,
    pub goal_evidence: Option<Rc<GoalTurnEvidence>>,
    pub on_prompt_commit: Option<Box<dyn FnOnce()>>,
}

/// What is left to do once Claude can take the prompt.
struct Prompt {
    content: Vec<String>,
    input: Rc<UserMessageInput>,
    on_prompt_commit: Option<Box<dyn FnOnce()>>,
    /// The worker's observer before this turn, when the turn replaced it.
    replaced_observer: Option<Option<EventSink>>,
}

/// `{ type: "user", uuid, message: { role: "user", content } }`
pub(super) fn user_message(uuid: &str, content: &[String]) -> Value {
    let content: Vec<Value> = content.iter().map(|text| json!({ "type": "text", "text": text })).collect();
    obj! { "type": "user", "uuid": uuid, "message": json!({ "role": "user", "content": content }) }
}

impl ClaudeStreamAdapter {
    pub(super) fn send_turn(
        &self,
        worker: &WorkerRef,
        content: Vec<String>,
        input: Rc<UserMessageInput>,
        options: SendTurn,
    ) -> impl Future<Output = Res<AdapterResponse>> + use<> {
        let (this, worker) = (self.clone(), worker.clone());
        async move {
            if options.internal {
                // The host's own query never waits behind a stop, a review or queued
                // work: it claims the idle worker in this same tick, or is not asked.
                if !this.goal_query_ready(&worker) {
                    bail!("Claude is busy");
                }
            } else {
                // Only authenticated ordinary input can overlap an owned review. It owns
                // no output or tools until the CLI starts its command; the same result can
                // then finish the adopted review and this host turn. Other sources wait.
                loop {
                    this.wait_for_stop_fence(&worker, input.abort_signal.as_ref()).await?;
                    this.wait_for_review_admission(&worker, &input).await?;
                    this.advance_task_notification_queue(&worker);
                    let blocked = worker.stop_fence.borrow().is_some()
                        || this.task_notification_turn_busy(&worker) && !this.can_admit_review_input(&worker, review_owner(&input), None);
                    if !blocked {
                        break;
                    }
                }
            }
            if worker.retired.get() {
                return Err(replaced_before_write());
            }
            if input.native_review_admission && !this.can_admit_review_input(&worker, review_owner(&input), None) {
                return Err(this.reject_review_input(&input));
            }
            // The host's own goal command is not a user turn: later background output
            // keeps reporting to the last real turn's observer.
            if worker.pending_turn.borrow().is_some() || worker.continuation_turn.borrow().is_some() || worker.discussion_answer.borrow().is_some() {
                bail!("Claude session already has an in-flight turn");
            }
            this.open_turn(&worker, content, input, options).await
        }
    }

    fn open_turn(&self, worker: &WorkerRef, content: Vec<String>, input: Rc<UserMessageInput>, options: SendTurn) -> Promise<AdapterResponse> {
        let replaces_observer = !input.native_review_admission && !options.internal;
        let replaced_observer = replaces_observer.then(|| worker.on_engine_event.replace(input.on_engine_event.clone()));

        self.mark_worker_activity(worker);
        let command_uuid = uuid();
        let already_stopped = tb_engine_api::is_aborted(input.abort_signal.as_ref());
        let pending: TurnRef = Rc::new(Turn {
            internal: options.internal,
            host_command: options.host_command,
            goal_evidence: options.goal_evidence,
            input_owner_key: input.input_owner_key.clone(),
            native_admission: Cell::new(input.native_review_admission && self.review_input_protocol_ready(worker)),
            native_started: Cell::new(false),
            absorbed_review: Cell::new(false),
            compaction_id: RefCell::default(),
            compaction_boundaries: RefCell::default(),
            locale: input.locale,
            app_platform_tools: input.app_platform_tools.clone(),
            teamwork_background_artifact_signal: input.teamwork_background_artifact_signal.clone(),
            prompt_written: Cell::new(false),
            turn_id: next_pending_turn_id(),
            assistant_text: RefCell::default(),
            assistant_error: RefCell::default(),
            partial_text: RefCell::default(),
            partial_thinking: RefCell::default(),
            intermediate_delivery_text: RefCell::default(),
            engine_warnings: RefCell::default(),
            outcome: Deferred::new(),
            on_settle: RefCell::default(),
            on_progress: input.on_progress.clone(),
            on_approval_request: input.on_approval_request.clone(),
            on_engine_event: input.on_engine_event.clone(),
            approval_abort_controller: AbortController::new(),
            await_background_answer: input.await_background_answer,
            discussion_task_receipts: RefCell::default(),
            discussion_receipt_candidates: RefCell::default(),
            abort_signal: input.abort_signal.clone().filter(|_| !already_stopped),
            abort_listener: RefCell::default(),
            timeout: RefCell::default(),
            silent_until: Cell::default(),
            inactivity_timeout_disabled: input.disable_runtime_timeout,
            outstanding_tool_use_ids: RefCell::default(),
            started_at: Cell::new(now_ms()),
            observed_tool_calls: Cell::new(0),
            observed_tool_results: Cell::new(0),
            pending_tool_names: RefCell::default(),
            last_assistant_was_no_response_placeholder: Cell::new(false),
            background_completion_timer: RefCell::default(),
            foreground_task_receipts: RefCell::default(),
            native_command: RefCell::new(command_uuid.clone()),
            command_uuid,
            last_assistant_uuid: RefCell::default(),
            steers: RefCell::default(),
            send_now_requested: RefCell::default(),
            continuation: RefCell::default(),
        });
        let (adapter, observed, turn) = (self.downgrade(), Rc::downgrade(worker), Rc::downgrade(&pending));
        *pending.on_settle.borrow_mut() = Some(Box::new(move || {
            if let (Some(adapter), Some(worker), Some(turn)) = (adapter.upgrade(), observed.upgrade(), turn.upgrade()) {
                adapter.release_goal_evidence(&worker, &turn);
            }
        }));
        let outcome = pending.outcome.promise();
        *worker.pending_turn.borrow_mut() = Some(pending.clone());
        if pending.native_admission.get() {
            let event = EngineStreamEvent::NativeInputWait { status: "started".to_owned(), session_id: worker.session(), engine: None };
            self.emit_engine_event(worker, event, pending.on_engine_event.as_ref());
        }
        worker.stderr_tail.replace(tb_engine_kit::TextTail::new(MAX_STDERR_TAIL_CHARS));
        // Start the inactivity watchdog now: a CLI that wedges before emitting its
        // first event must still settle the turn instead of holding the session lock.
        self.arm_turn_inactivity_watchdog(worker);

        if let Some(signal) = &input.abort_signal {
            if already_stopped {
                self.abort_turn(worker, &pending, signal);
                return outcome;
            }
            let (adapter, observed, turn, reason) = (self.downgrade(), Rc::downgrade(worker), Rc::downgrade(&pending), signal.clone());
            let listener = signal.on_abort(move |_| {
                if let (Some(adapter), Some(worker), Some(turn)) = (adapter.upgrade(), observed.upgrade(), turn.upgrade()) {
                    adapter.abort_turn(&worker, &turn, &reason);
                }
            });
            *pending.abort_listener.borrow_mut() = Some(listener);
        }

        let prompt = Prompt { content, input, on_prompt_commit: options.on_prompt_commit, replaced_observer };
        let app_mcp = worker.app_mcp.read();
        let Some(app_mcp) = app_mcp else {
            self.write_prompt(worker, &pending, prompt);
            return outcome;
        };
        let (this, worker, ready) = (self.clone(), worker.clone(), app_mcp.ready());
        tb_js::spawn(async move {
            match ready.await {
                Ok(()) => {
                    if !worker.retired.get() && worker.is_pending(&pending) && !pending.approval_abort_controller.signal().is_aborted() {
                        this.write_prompt(&worker, &pending, prompt);
                    }
                }
                Err(error) => {
                    if worker.is_pending(&pending) {
                        this.stop_broken_worker(&worker, error);
                    }
                }
            }
        });
        outcome
    }

    fn abort_turn(&self, worker: &WorkerRef, pending: &TurnRef, signal: &tb_js::AbortSignal) {
        // An explicit App stop interrupts only the native turn when Claude
        // advertises the receipt and lifecycle contracts. An unconsumed
        // review input is also withdrawn on any abort: the process still
        // belongs to the unrelated review, not to this queued input.
        if self.stop_turn_softly(worker, pending, signal) {
            return;
        }
        // Keep the native turn tracked until it settles. Scoped Stop cannot
        // retire the shared worker if the exact-stop contract disappeared.
        if is_teamwork_stop(Some(signal)) {
            return;
        }
        // Between two native segments the first one already answered.
        if is_turn(worker.continuation_turn.borrow().as_ref(), pending) {
            self.drop_held_continuation(worker, pending, "stopped", false);
        }
        let steers = pending.steers.read();
        for uuid in &steers {
            self.report_steer(worker, uuid, SteeringApplication::Dropped { reason: "stopped".to_owned() });
        }
        kill_process_tree(worker.child.pid(), app_stop_kill_options(Some(signal)).unwrap_or_default());
        self.fail_worker(worker, JsError::new("Task was stopped by user"));
        self.remove_worker(worker);
    }

    fn write_prompt(&self, worker: &WorkerRef, pending: &TurnRef, prompt: Prompt) {
        let input = &prompt.input;
        let refused = if pending.native_admission.get() && !self.can_admit_review_input(worker, review_owner(input), Some(pending)) {
            Some(self.reject_review_input(input))
        } else {
            input.assert_before_input_commit.as_ref().and_then(|check| check().err())
        };
        if let Some(error) = refused {
            worker.pending_turn.take();
            self.clear_pending_turn_timeout(pending);
            if let Some(previous) = prompt.replaced_observer {
                *worker.on_engine_event.borrow_mut() = previous;
            }
            return pending.reject(error);
        }
        pending.prompt_written.set(true);
        if let Some(committed) = prompt.on_prompt_commit {
            committed();
        }
        if let Some(evidence) = &pending.goal_evidence {
            // From here on, what Claude says about `/goal` belongs to this turn.
            evidence.armed_at_start.set(worker.goal.armed.get());
            worker.goal.turn.replace(evidence.clone());
        }
        let command_uuid = &pending.command_uuid;
        worker.control.track(command_uuid);
        if let Some(native) = input.native_input.as_ref().filter(|_| pending.native_admission.get()) {
            self.register_native_input(worker, native, command_uuid, pending);
        }
        // A pipe failure can arrive after native events (or a later turn). It fails
        // the worker's actual active turn through the common path so its observed
        // work survives and its promise is always settled, and it kills the child
        // before forgetting the worker: one orphaned by a broken stdin pipe would
        // be untracked and never reaped.
        self.write_line(worker, &user_message(command_uuid, &prompt.content));
        if pending.native_admission.get() {
            let (this, worker, pending) = (self.clone(), worker.clone(), pending.clone());
            let admitted = worker.control.wait_for_command(command_uuid, STEER_ADMITTED, CLAUDE_STEER_ACK_TIMEOUT_MS);
            tb_js::spawn(async move {
                if !matches!(admitted.await, Ok(None)) || !worker.is_pending(&pending) || worker.retired.get() {
                    return;
                }
                let entry = worker.native_input_by_uuid.borrow().get(&pending.command_uuid).cloned();
                if let Some(entry) = entry {
                    this.report_native_input(&entry, NativeInputState::Unknown, Some("no_admission_receipt"));
                }
            });
        }
    }

    pub(super) fn settle_turn_success(&self, worker: &WorkerRef, pending: &TurnRef, text: &str, usage: Promise<Option<AdapterUsage>>, dropped: usize) {
        self.clear_pending_turn_timeout(pending);
        if pending.await_background_answer {
            let task_ids = self.discussion_answer_tasks(worker, pending);
            if !task_ids.is_empty() {
                return self.wait_for_discussion_answer(worker, pending, task_ids, usage, dropped);
            }
        }
        self.publish_turn_success(worker, pending, text, usage, dropped);
    }
}
