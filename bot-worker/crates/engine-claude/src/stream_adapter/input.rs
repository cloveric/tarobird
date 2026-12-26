//! Messages written into a running turn, and what became of them.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use indexmap::IndexSet;
use tb_engine_api::{
    AdapterUsage, ControlOutcome, NativeInputAction, NativeInputCapability, NativeInputControlResult, NativeInputObserver, NativeInputProgress,
    NativeInputState, SteerInput, SteeringApplication, errors,
};
use tb_js::hash::uuid;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::timer::set_timeout;
use tb_js::{Map, Promise, Res, Value, bail, json};

use super::ClaudeStreamAdapter;
use super::turn::{STEER_ADMITTED, user_message};
use super::types::*;
use crate::clock::now_ms;
use crate::native_control::{
    CLAUDE_INTERRUPT_SEND_NOW, CLAUDE_MESSAGE_LIFECYCLE, CLAUDE_REQUEST_MARKER_LISTS, ClaudeCommandState, is_rejected_control, is_terminal_command_state,
};
use crate::text::*;

const ENDED_WITHOUT_RECEIPT: &str = "Claude ended the pending input without confirming that the model received it.";
const NO_ACKNOWLEDGEMENT: &str = "Claude did not acknowledge the steering message";

fn dropped(reason: &str) -> SteeringApplication {
    SteeringApplication::Dropped { reason: reason.to_owned() }
}

fn stale() -> NativeInputControlResult {
    control_result(ControlOutcome::Rejected, None, Some("stale"))
}

/// The outcome that nothing was reported about.
fn uncertain() -> NativeInputControlResult {
    control_result(ControlOutcome::Unknown, None, Some("uncertain"))
}

fn message_uuid(uuid: &str) -> Map<String, Value> {
    Map::from_iter([("message_uuid".to_owned(), Value::from(uuid))])
}

impl ClaudeStreamAdapter {
    /// Native mid-turn input (Claude Code CLI behavior for messages typed while it
    /// works): the user's real text is written with a uuid and no priority, and
    /// Claude takes it in at the running turn's next model request. `true` means
    /// Claude admitted it (`queued`/`started`), not that output changed yet;
    /// `on_outcome` reports what became of it. `priority: "now"` is never used: its
    /// effect depends on the CLI (2.1.307 aborted the turn; 2.1.309 waits for the
    /// running tool) and it returns no receipt.
    ///
    /// With `native_input` (ordinary App input typed by the signed-in user) the host
    /// id maps to this worker's native uuid, the message is marked as a person's
    /// own (`origin: human`, so a later send-now may move blocking work aside),
    /// and progress is reported from native evidence only: queued, dequeued
    /// (`started`), received (the model began replying to a request carrying it).
    /// A retried id is never written twice to the same worker.
    pub(super) async fn steer(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        let reject = |reason: &'static str| if input.throw_on_error { Err(errors::steering_rejected(reason)) } else { Ok(false) };
        let worker = self.worker(session_id);
        if let (Some(native), Some(worker)) = (&input.native_input, worker.as_ref().filter(|worker| !worker.retired.get())) {
            let known = worker.native_inputs.borrow().get(&native.id).cloned();
            if let Some(known) = known {
                return self.resume_native_input(worker, &known, native, input.throw_on_error).await;
            }
        }
        let Some(worker) = worker.filter(|worker| !worker.retired.get() && worker.stop_fence.borrow().is_none() && !self.is_destroyed()) else {
            return reject("stale");
        };
        let Some(pending) = worker.pending() else {
            return reject(if worker.continuation_turn.borrow().is_some() { "not_ready" } else { "stale" });
        };
        // The host's own goal command is not a turn a user can add to.
        if pending.internal {
            return reject("not_ready");
        }
        if !worker.control.has(CLAUDE_MESSAGE_LIFECYCLE) {
            return reject("unsupported");
        }
        if pending.approval_abort_controller.signal().is_aborted() {
            return reject("stale");
        }
        let running = worker.control.command_state(&pending.native_command.borrow()) == Some(ClaudeCommandState::Started);
        if !pending.prompt_written.get() || !running {
            return reject("queued");
        }
        if worker.task_notification_turn_active.get() || trim(&input.text).is_empty() && input.media.is_empty() {
            return reject("not_ready");
        }
        // A native input is never written when its ownership could not be kept:
        // tracking it must not evict another written-but-unsettled input or command.
        if input.native_input.is_some() && (!worker.control.can_track() || !self.has_native_input_room(&worker)) {
            return reject("not_ready");
        }
        let uuid = uuid();
        worker.control.track(&uuid);
        pending.steers.borrow_mut().insert(uuid.clone());
        if let Some(on_outcome) = input.on_outcome.clone() {
            worker.steer_observers.borrow_mut().insert(uuid.clone(), Rc::new(move |outcome| on_outcome(outcome, None)));
        }
        let native = input.native_input.as_ref().map(|native| self.register_native_input(&worker, native, &uuid, &pending));
        let mut message = user_message(&uuid, std::slice::from_ref(&input.text));
        if !input.media.is_empty() {
            let mut content = Vec::new();
            if !trim(&input.text).is_empty() {
                content.push(json!({"type":"text", "text":input.text}));
            }
            for item in &input.media {
                let kind = if item.str_prop("mime") == Some("application/pdf") { "document" } else { "image" };
                content.push(json!({"type":kind, "source":{"type":"base64", "media_type":item["mime"], "data":item["data"]}}));
            }
            message["message"]["content"] = Value::Array(content);
        }
        if let (Some(_), Value::Object(fields)) = (&native, &mut message) {
            fields.insert("origin".to_owned(), json!({ "kind": "human" }));
        }
        self.write_json(&worker, &message);
        match worker.control.wait_for_command(&uuid, STEER_ADMITTED, CLAUDE_STEER_ACK_TIMEOUT_MS).await? {
            Some(ClaudeCommandState::Queued | ClaudeCommandState::Started | ClaudeCommandState::Completed) => Ok(true),
            None => {
                // Still owned by this turn's continuation/stop bookkeeping if it arrives late.
                if let Some(native) = native {
                    self.report_native_input(&native, NativeInputState::Unknown, Some("no_admission_receipt"));
                }
                if input.throw_on_error {
                    bail!("{NO_ACKNOWLEDGEMENT}");
                }
                Ok(false)
            }
            Some(state) => {
                worker.steer_observers.borrow_mut().shift_remove(&uuid);
                reject(if state == ClaudeCommandState::Refused { "not_ready" } else { "stale" })
            }
        }
    }

    /// The same native input asked again (a retry): report what is known, write nothing.
    async fn resume_native_input(&self, worker: &WorkerRef, entry: &InputRef, observer: &NativeInputObserver, throw_on_error: bool) -> Res<bool> {
        *entry.observer.borrow_mut() = observer.clone();
        self.notify_native_input(entry);
        if entry.rank.get() < 1 && worker.control.command_state(&entry.uuid) == Some(ClaudeCommandState::Written) {
            worker.control.wait_for_command(&entry.uuid, STEER_ADMITTED, CLAUDE_STEER_ACK_TIMEOUT_MS).await?;
        }
        // Withdrawn or dropped: no longer live, whatever was admitted before.
        if matches!(entry.reported.get(), Some(NativeInputState::Dropped | NativeInputState::Cancelled)) {
            return if throw_on_error { Err(errors::steering_rejected("stale")) } else { Ok(false) };
        }
        if entry.rank.get() >= 1 {
            return Ok(true);
        }
        if throw_on_error {
            bail!("{NO_ACKNOWLEDGEMENT}");
        }
        Ok(false)
    }

    /// Native input controls this worker's CLI actually advertised; none before its init.
    pub(super) fn input_capability(&self, session_id: &str) -> Option<NativeInputCapability> {
        let worker = self.worker(session_id).filter(|worker| !worker.retired.get() && worker.control.has(CLAUDE_MESSAGE_LIFECYCLE))?;
        Some(NativeInputCapability {
            send_now: worker.control.has(CLAUDE_INTERRUPT_SEND_NOW),
            // cancel_async_message answers {cancelled} under the lifecycle contract.
            cancel: true,
            model_receipt: worker.control.has(CLAUDE_REQUEST_MARKER_LISTS),
        })
    }

    /// Send-now or withdrawal of one native input of this session's current
    /// worker, named by the host id it was written with. Acts only while Claude
    /// reports it still queued; never a Stop, never a process stop, never a
    /// rewrite of its text. Results are Claude's own answers; a missing answer is
    /// unknown, never assumed.
    pub(super) async fn control_input(&self, session_id: &str, input_id: &str, action: NativeInputAction) -> Res<NativeInputControlResult> {
        let current = |worker: &WorkerRef| worker.native_inputs.borrow().get(input_id).cloned();
        let Some(worker) = self.worker(session_id).filter(|worker| !worker.retired.get()) else { return Ok(stale()) };
        let Some(entry) = current(&worker) else { return Ok(stale()) };
        let control = &worker.control;
        let send_now = action == NativeInputAction::SendNow;
        // An older CLI would treat interrupt{send_now} as a plain Stop.
        if !control.has(CLAUDE_MESSAGE_LIFECYCLE) || send_now && !control.has(CLAUDE_INTERRUPT_SEND_NOW) {
            return Ok(control_result(ControlOutcome::Rejected, None, Some("unsupported")));
        }
        if !send_now && entry.withdrawn.get() == Some("retracted") && entry.cancel_confirmed.get() {
            return Ok(control_result(ControlOutcome::Accepted, Some("cancelled"), None));
        }
        // Claude acts only on a message it already holds.
        if control.command_state(&entry.uuid) == Some(ClaudeCommandState::Written) {
            control.wait_for_command(&entry.uuid, STEER_ADMITTED, CLAUDE_STEER_ACK_TIMEOUT_MS).await?;
        }
        if !self.worker(session_id).is_some_and(|now| Rc::ptr_eq(&now, &worker))
            || worker.retired.get()
            || !current(&worker).is_some_and(|now| Rc::ptr_eq(&now, &entry))
        {
            return Ok(stale());
        }
        let state = control.command_state(&entry.uuid);
        // Claude has not acknowledged the input itself, so no control was written.
        // That is a definite "not done"; an unknown would be cached as this
        // request's final answer and the user could never retry it.
        if matches!(state, None | Some(ClaudeCommandState::Written)) {
            return Ok(stale());
        }
        // Already taken in (or ended): nothing is waiting to send now or withdraw.
        if state != Some(ClaudeCommandState::Queued) || entry.rank.get() >= 2 {
            return Ok(control_result(ControlOutcome::Rejected, Some("not_queued"), None));
        }
        // A stop or an ended turn is already withdrawing it; one control at a time.
        if worker.stop_fence.borrow().is_some()
            || entry.withdrawn.get().is_some()
            || entry.retracting.get()
            || entry.control_pending.get()
            || self.is_destroyed()
        {
            return Ok(stale());
        }
        // Send-now is only for the input's own running turn: never Claude's own
        // background review, nor a turn already waiting for this input to run next.
        let turn = entry.turn.read().filter(|turn| {
            !turn.native_admission.get()
                && worker.is_pending(turn)
                && !worker.task_notification_turn_active.get()
                && control.command_state(&turn.native_command.borrow()) == Some(ClaudeCommandState::Started)
        });
        entry.control_pending.set(true);
        let result = match (send_now, turn) {
            (true, None) => Ok(stale()),
            (true, Some(turn)) => Ok(self.send_native_input_now(&worker, &entry, &turn).await),
            (false, _) => Ok(self.retract_native_input(&worker, &entry).await),
        };
        entry.control_pending.set(false);
        result
    }

    async fn send_native_input_now(&self, worker: &WorkerRef, entry: &InputRef, turn: &TurnRef) -> NativeInputControlResult {
        // Marked before asking: Claude's cut of the running turn can precede its answer.
        turn.send_now_requested.borrow_mut().insert(entry.uuid.clone());
        // Nothing done for it: a later cut of the turn is not for this input.
        let unmark = || {
            if !entry.send_now_effective.get() {
                turn.send_now_requested.borrow_mut().shift_remove(&entry.uuid);
            }
        };
        let mut fields = Map::from_iter([("send_now".to_owned(), Value::Bool(true))]);
        fields.extend(message_uuid(&entry.uuid));
        let response = match worker.control.request("interrupt", fields, CLAUDE_SEND_NOW_ACK_TIMEOUT_MS).await {
            Ok(response) => response,
            Err(error) if is_rejected_control(&error) => {
                unmark();
                return native_control_rejection(&error);
            }
            Err(_) => {
                entry.send_now_effective.set(true);
                return uncertain();
            }
        };
        match response.str_prop("send_now") {
            Some(result @ "nothing_waiting") => {
                unmark();
                control_result(ControlOutcome::Accepted, Some(result), None)
            }
            Some(result @ ("delivering" | "stopped")) => {
                entry.send_now_effective.set(true);
                control_result(ControlOutcome::Accepted, Some(result), None)
            }
            _ => {
                entry.send_now_effective.set(true);
                uncertain()
            }
        }
    }

    async fn retract_native_input(&self, worker: &WorkerRef, entry: &InputRef) -> NativeInputControlResult {
        entry.retracting.set(true);
        entry.cancel_pending.set(entry.cancel_pending.get() + 1);
        let response = worker.control.request("cancel_async_message", message_uuid(&entry.uuid), CLAUDE_CANCEL_ACK_TIMEOUT_MS).await;
        entry.retracting.set(false);
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                self.answer_native_withdraw(worker, entry, false);
                return if is_rejected_control(&error) { native_control_rejection(&error) } else { uncertain() };
            }
        };
        let cancelled = response.bool_prop("cancelled");
        if cancelled == Some(true) {
            // Claude removed it from its queue: it never reaches the model.
            entry.withdrawn.set(Some("retracted"));
            worker.steer_observers.borrow_mut().shift_remove(&entry.uuid);
            self.answer_native_withdraw(worker, entry, true);
            self.report_native_input(entry, NativeInputState::Cancelled, Some("retracted"));
            return control_result(ControlOutcome::Accepted, Some("cancelled"), None);
        }
        self.answer_native_withdraw(worker, entry, false);
        if cancelled == Some(false) { control_result(ControlOutcome::Rejected, Some("not_queued"), None) } else { uncertain() }
    }

    pub(super) fn has_native_input_room(&self, worker: &Worker) -> bool {
        let inputs = worker.native_inputs.borrow();
        inputs.len() < MAX_NATIVE_INPUTS || inputs.values().any(|entry| native_input_settled(entry))
    }

    pub(super) fn register_native_input(&self, worker: &Worker, observer: &NativeInputObserver, uuid: &str, turn: &TurnRef) -> InputRef {
        let entry = Rc::new(NativeInput {
            id: observer.id.clone(),
            uuid: uuid.to_owned(),
            observer: RefCell::new(observer.clone()),
            turn: RefCell::new(Some(turn.clone())),
            reported: Cell::default(),
            reason: RefCell::default(),
            rank: Cell::new(0),
            withdrawn: Cell::default(),
            cancel_pending: Cell::new(0),
            cancel_confirmed: Cell::new(false),
            retracting: Cell::new(false),
            control_pending: Cell::new(false),
            send_now_effective: Cell::new(false),
            terminal: Cell::new(false),
            ended: Cell::new(false),
            result_seen: Cell::new(false),
            replied_after_dequeue: Cell::new(false),
        });
        let mut inputs = worker.native_inputs.borrow_mut();
        inputs.insert(entry.id.clone(), entry.clone());
        worker.native_input_by_uuid.borrow_mut().insert(uuid.to_owned(), entry.clone());
        // Only settled inputs are forgotten (has_native_input_room guarantees one).
        while inputs.len() > MAX_NATIVE_INPUTS {
            let Some(oldest) = inputs.values().find(|candidate| native_input_settled(candidate)).cloned() else { break };
            inputs.shift_remove(&oldest.id);
            worker.native_input_by_uuid.borrow_mut().shift_remove(&oldest.uuid);
            worker.native_awaiting_reply.borrow_mut().shift_remove(&oldest.uuid);
        }
        entry
    }

    /// A settled input keeps only its identity and last progress (for duplicate
    /// checks and replay): its host turn and observer callbacks are released.
    fn release_settled_native_input(&self, entry: &NativeInput) {
        if !native_input_settled(entry) {
            return;
        }
        entry.turn.take();
        let released = entry.observer.replace(NativeInputObserver { id: entry.id.clone(), on_progress: Rc::new(|_| {}) });
        drop(released);
    }

    /// Reports native evidence once, in order: queued < dequeued < received.
    /// Cancelled and dropped are final and only possible before dequeueing;
    /// received is never withdrawn; unknown yields to later evidence and is
    /// reported again only when its reason changes.
    pub(super) fn report_native_input(&self, entry: &NativeInput, state: NativeInputState, reason: Option<&str>) {
        let previous = entry.reported.get();
        if matches!(previous, Some(NativeInputState::Cancelled | NativeInputState::Dropped)) {
            return;
        }
        if let Some(rank) = native_input_rank(state) {
            if rank <= entry.rank.get() {
                return;
            }
            entry.rank.set(rank);
        } else if state == NativeInputState::Unknown {
            if entry.rank.get() >= 3 {
                return;
            }
            // A changed reason is news (published before the observer is released);
            // the same reason is not, and a process exit never replaces a known one.
            if previous == Some(NativeInputState::Unknown) && (reason == entry.reason.borrow().as_deref() || reason == Some("engine_exit")) {
                return;
            }
        } else if entry.rank.get() >= 2 {
            // Taken in already: withdrawing it is impossible.
            return;
        }
        entry.reported.set(Some(state));
        *entry.reason.borrow_mut() = reason.map(str::to_owned);
        self.notify_native_input(entry);
        self.release_settled_native_input(entry);
    }

    fn notify_native_input(&self, entry: &NativeInput) {
        let Some(state) = entry.reported.get() else { return };
        let on_progress = entry.observer.borrow().on_progress.clone();
        on_progress(NativeInputProgress { state, reason: entry.reason.read().filter(|reason| !reason.is_empty()) });
    }

    fn observe_native_lifecycle(&self, worker: &WorkerRef, entry: &InputRef, state: ClaudeCommandState) {
        let forget_send_now = || {
            if let Some(turn) = entry.turn.borrow().as_ref() {
                turn.send_now_requested.borrow_mut().shift_remove(&entry.uuid);
            }
        };
        if state.is_terminal() {
            entry.terminal.set(true);
            forget_send_now();
        }
        let rank = entry.rank.get();
        match state {
            ClaudeCommandState::Queued => self.report_native_input(entry, NativeInputState::Queued, None),
            ClaudeCommandState::Started => {
                forget_send_now();
                self.report_native_input(entry, NativeInputState::Dequeued, None);
            }
            ClaudeCommandState::Completed => {
                // The consuming turn ended cleanly. That is no evidence the model
                // received it (the CLI's own known gaps). An input that opened its own
                // turn ends after that turn's result, so without a receipt by now none
                // will come; a folded one ends before its turn's result, which decides
                // (observe_native_receipt). An older CLI gives no receipt at all.
                entry.ended.set(true);
                if rank < 2 || rank == 2 && entry.result_seen.get() {
                    self.report_native_input(entry, NativeInputState::Unknown, Some("ended_without_model_receipt"));
                }
            }
            ClaudeCommandState::Discarded if rank >= 2 => {
                self.report_native_input(entry, NativeInputState::Unknown, Some("interrupted_before_receipt"));
            }
            ClaudeCommandState::Discarded => self.report_native_input(entry, NativeInputState::Dropped, Some("discarded")),
            ClaudeCommandState::Refused => self.report_native_input(entry, NativeInputState::Dropped, Some("refused")),
            // Taken into a turn that was then cut or failed: it may remain in the
            // session's history although no reply to it began.
            ClaudeCommandState::Cancelled if rank >= 2 => {
                self.report_native_input(entry, NativeInputState::Unknown, Some("interrupted_before_receipt"));
            }
            ClaudeCommandState::Cancelled => self.settle_native_withdraw(worker, entry),
            ClaudeCommandState::Written => {}
        }
        self.release_settled_native_input(entry);
    }

    /// Only this host's own answered `cancelled:true` proves an input never ran;
    /// otherwise its fate is unknown. Waits while an own withdrawal is unanswered.
    fn settle_native_withdraw(&self, worker: &WorkerRef, entry: &InputRef) {
        let confirmed = entry.cancel_confirmed.get();
        if entry.rank.get() >= 2 || !confirmed && worker.control.command_state(&entry.uuid) != Some(ClaudeCommandState::Cancelled) {
            return;
        }
        let pending = entry.turn.read();
        let withdrawn = entry.withdrawn.get();
        let error = if confirmed {
            let state = if withdrawn == Some("retracted") { NativeInputState::Cancelled } else { NativeInputState::Dropped };
            self.report_native_input(entry, state, Some(withdrawn.unwrap_or("cancelled")));
            errors::native_input_unsent("withdrawn")
        } else if entry.cancel_pending.get() == 0 {
            let reason = if withdrawn.is_some() { "withdraw_unconfirmed" } else { "cancelled_unconfirmed" };
            self.report_native_input(entry, NativeInputState::Unknown, Some(reason));
            tb_js::JsError::new(ENDED_WITHOUT_RECEIPT)
        } else {
            return;
        };
        if let Some(pending) = pending
            && pending.native_admission.get()
            && entry.uuid == pending.command_uuid
            && worker.is_pending(&pending)
            && !pending.native_started.get()
        {
            worker.pending_turn.take();
            self.clear_pending_turn_timeout(&pending);
            pending.reject(error);
        }
    }

    /// Claude answered (or failed to answer) one own cancel_async_message.
    pub(super) fn answer_native_withdraw(&self, worker: &WorkerRef, entry: &InputRef, cancelled: bool) {
        entry.cancel_pending.set(entry.cancel_pending.get().saturating_sub(1));
        if cancelled {
            entry.cancel_confirmed.set(true);
        }
        self.settle_native_withdraw(worker, entry);
    }

    /// Model receipt, from `request_marker_lists_v1` evidence of the main
    /// model's own reply on this worker (top-level frames only; subagent frames
    /// are routed away earlier):
    /// - an input that opened its turn is named on that turn's first reply
    ///   (`user_message_uuid(s)` on a non-synthetic assistant message);
    /// - an input folded into a running turn is never named on later replies
    ///   (2.1.309 stamps a typed prompt's turn once). Requests are serial, so the
    ///   uuids the latest `status "requesting"` announced are received when the
    ///   reply to that request starts: a real `message_start` (an API message with
    ///   a model) or a non-synthetic, non-error assistant message. A new request,
    ///   a compaction, a result or a stop clears that link, so late frames never
    ///   count; neither does dequeueing or the announcement alone.
    /// - as a fallback, a successful result naming the input counts once a main
    ///   model reply arrived after it was dequeued.
    ///
    /// Without such evidence the input stays dequeued or becomes unknown.
    pub(super) fn observe_native_receipt(&self, worker: &WorkerRef, frame: &Value) {
        if worker.native_input_by_uuid.borrow().is_empty() {
            return;
        }
        let markers = worker.control.has(CLAUDE_REQUEST_MARKER_LISTS);
        let dequeued = || -> Vec<InputRef> {
            let inputs = worker.native_inputs.borrow();
            inputs.values().filter(|entry| entry.reported.get() == Some(NativeInputState::Dequeued)).cloned().collect()
        };
        match frame.str_prop("type") {
            Some("system") if frame.str_prop("subtype") == Some("status") => match frame.str_prop("status") {
                Some("requesting") => {
                    let mut awaiting = worker.native_awaiting_reply.borrow_mut();
                    awaiting.clear();
                    if markers {
                        let inputs = worker.native_input_by_uuid.borrow();
                        awaiting.extend(
                            marker_list(frame.prop("user_message_uuids"), None)
                                .into_iter()
                                .filter(|uuid| inputs.get(*uuid).is_some_and(|entry| matches!(entry.rank.get(), 1 | 2) && !native_input_settled(entry)))
                                .map(str::to_owned),
                        );
                    }
                }
                Some("compacting") => {
                    // A compaction is not the model's reply to the input: one must follow it.
                    worker.native_awaiting_reply.borrow_mut().clear();
                    for entry in dequeued() {
                        entry.replied_after_dequeue.set(false);
                    }
                }
                _ => {}
            },
            Some("stream_event") => {
                let event = frame.prop("event").filter(|event| markers && event.str_prop("type") == Some("message_start"));
                let Some(message) = event.and_then(|event| event.prop("message")) else { return };
                let model = filled(message.str_prop("model"));
                if message.str_prop("id").is_some() && model.is_some_and(|model| model != "<synthetic>") {
                    self.settle_native_awaiting_reply(worker);
                }
            }
            Some("assistant") => {
                let model = frame.prop("message").and_then(|message| message.str_prop("model"));
                if !markers || frame.prop("error").is_some() || model == Some("<synthetic>") {
                    return;
                }
                for uuid in marker_list(frame.prop("user_message_uuids"), frame.prop("user_message_uuid")) {
                    let entry = worker.native_input_by_uuid.borrow().get(uuid).cloned();
                    if let Some(entry) = entry {
                        self.report_native_input(&entry, NativeInputState::Received, None);
                    }
                }
                self.settle_native_awaiting_reply(worker);
                for entry in dequeued() {
                    entry.replied_after_dequeue.set(true);
                }
            }
            Some("result") => {
                worker.native_awaiting_reply.borrow_mut().clear();
                // The end of the turn that holds each dequeued input decides the rest.
                let consumed = marker_list(frame.prop("user_message_uuids"), None);
                let success = frame.bool_prop("is_error") != Some(true) && frame.str_prop("subtype") == Some("success");
                for entry in dequeued() {
                    // An observer of an earlier entry may have moved this one on.
                    if entry.reported.get() != Some(NativeInputState::Dequeued) {
                        continue;
                    }
                    let named = consumed.contains(&entry.uuid.as_str());
                    if success && markers && named && entry.replied_after_dequeue.get() {
                        self.report_native_input(&entry, NativeInputState::Received, None);
                    } else if !success && named {
                        self.report_native_input(&entry, NativeInputState::Unknown, Some("interrupted_before_receipt"));
                    } else if entry.ended.get() {
                        // Folded: its `completed` came first, and this result shows no receipt.
                        self.report_native_input(&entry, NativeInputState::Unknown, Some("ended_without_model_receipt"));
                    } else {
                        entry.result_seen.set(true);
                    }
                }
            }
            _ => {}
        }
    }

    /// The reply to the latest announced request started: its dequeued inputs are received.
    fn settle_native_awaiting_reply(&self, worker: &Worker) {
        if worker.native_awaiting_reply.borrow().is_empty() {
            return;
        }
        let awaiting = worker.native_awaiting_reply.take();
        for uuid in &awaiting {
            let entry = worker.native_input_by_uuid.borrow().get(uuid).cloned();
            if let Some(entry) = entry.filter(|entry| entry.rank.get() >= 2) {
                self.report_native_input(&entry, NativeInputState::Received, None);
            }
        }
    }

    /// The process is gone: inputs without a final state have an unknown fate.
    pub(super) fn finish_native_inputs(&self, worker: &Worker) {
        let entries: Vec<InputRef> = worker.native_inputs.borrow().values().cloned().collect();
        for entry in entries {
            let reason = if entry.ended.get() { "ended_without_model_receipt" } else { "engine_exit" };
            self.report_native_input(&entry, NativeInputState::Unknown, Some(reason));
        }
        worker.native_inputs.take();
        worker.native_input_by_uuid.take();
        worker.native_awaiting_reply.take();
    }

    /// A legacy observer or a native-input observer saw this steer's fate.
    fn report_steer_observed(&self, worker: &Worker, uuid: &str, outcome: SteeringApplication) -> bool {
        let native = worker.native_input_by_uuid.borrow().get(uuid).cloned();
        if native.as_ref().is_some_and(|native| native.retracting.get() || native.withdrawn.get() == Some("retracted")) {
            // The user withdrew it; its own receipt says so.
            worker.steer_observers.borrow_mut().shift_remove(uuid);
            return true;
        }
        self.report_steer(worker, uuid, outcome) || native.is_some()
    }

    /// Claude cut this turn for a send-now input that still waits (an interrupt
    /// with send_now that it answered `stopped`, or its later fallback). That
    /// input runs next and continues this host turn; it is not a failure.
    pub(super) fn is_send_now_cut(&self, worker: &Worker, pending: &Turn, frame: &Value) -> bool {
        let requested = pending.send_now_requested.borrow();
        !requested.is_empty()
            && frame.str_prop("terminal_reason").is_some_and(|reason| reason.starts_with("aborted"))
            && self.unfolded_steers(worker, pending).iter().any(|uuid| requested.contains(uuid))
    }

    /// A blocking call of the running foreground turn that Claude moved to the
    /// background (send-now, or the Ctrl+B equivalent): it keeps that turn as
    /// its owner, exactly like an explicit run_in_background call.
    pub(super) fn adopt_backgrounded_call(&self, worker: &Worker, tool_use_id: Option<&str>, task_id: Option<&str>) {
        let (Some(tool_use_id), Some(task_id), Some(pending)) = (filled(tool_use_id), filled(task_id), worker.pending()) else { return };
        if worker.task_notification_turn_active.get()
            || worker.background_tasks.borrow().contains_key(task_id)
            || !pending.outstanding_tool_use_ids.borrow().contains(tool_use_id)
        {
            return;
        }
        if !worker.explicit_background_tool_use_ids.borrow().contains(tool_use_id) {
            let answers = is_discussion_answer_tool(pending.pending_tool_names.borrow().get(tool_use_id).map(String::as_str));
            let call = BackgroundTask {
                input_owner_key: pending.input_owner_key.clone(),
                turn_id: Some(pending.turn_id),
                on_engine_event: pending.on_engine_event.clone(),
                on_approval_request: pending.on_approval_request.clone(),
                discussion_owned: Some(pending.await_background_answer),
                discussion_answer_task: pending.await_background_answer && answers,
                last_seen_at: now_ms(),
                ..BackgroundTask::default()
            };
            self.remember_background_tool(worker, tool_use_id, call.into_ref());
        }
        let metadata = TaskMetadata {
            task_id: Some(task_id.to_owned()),
            tool_use_id: Some(tool_use_id.to_owned()),
            summary: worker.control.task(task_id).map(|task| task.description).filter(|summary| !summary.is_empty()),
            ..TaskMetadata::default()
        };
        self.track_background_task(worker, &metadata, None);
    }

    /// Calls a steer's observer once; false when nobody observes it.
    pub(super) fn report_steer(&self, worker: &Worker, uuid: &str, outcome: SteeringApplication) -> bool {
        let observer = worker.steer_observers.borrow_mut().shift_remove(uuid);
        let Some(observer) = observer else { return false };
        observer(outcome);
        true
    }

    pub(super) fn handle_command_lifecycle(&self, worker: &WorkerRef, uuid: &str, state: ClaudeCommandState) {
        let native = worker.native_input_by_uuid.borrow().get(uuid).cloned();
        let carries = |turn: &Turn| turn.native_command.borrow().as_str() == uuid;
        if state == ClaudeCommandState::Completed
            && let Some(completing) = worker.pending()
            && completing.native_admission.get()
            && carries(&completing)
            && !completing.native_started.get()
        {
            self.start_review_input(worker, &completing);
        }
        if let Some(native) = &native {
            self.observe_native_lifecycle(worker, native, state);
        }
        if let Some(fence) = worker.fence()
            && fence.commands.borrow().contains(uuid)
        {
            if state == ClaudeCommandState::Started && !fence.open_turn.get() && (!worker.task_notification_turn_active.get() || fence.native_admission) {
                // A withdrawn prompt or steer still reached Claude as its own turn.
                fence.open_turn.set(true);
                if fence.native_admission {
                    let turn = fence.turn.read();
                    if let Some(turn) = &turn {
                        turn.native_started.set(true);
                    }
                    self.adopt_review_for_turn(worker, turn.as_ref());
                }
                self.interrupt_native(worker, vec![uuid.to_owned()]);
            }
            if state.is_terminal() {
                fence.commands.borrow_mut().shift_remove(uuid);
            }
            self.maybe_release_stop_fence(worker);
            return;
        }
        let live = worker.pending();
        if let Some(live) = live.as_ref().filter(|live| carries(live)) {
            if live.native_admission.get() {
                let withdrawing = state == ClaudeCommandState::Cancelled && native.as_ref().is_some_and(|native| native.cancel_pending.get() > 0);
                if !live.native_started.get() && state.is_terminal() && state != ClaudeCommandState::Completed && !withdrawing {
                    // No native turn started for this input. Its terminal lifecycle must
                    // release the host slot without taking down the unrelated review.
                    worker.pending_turn.take();
                    self.clear_pending_turn_timeout(live);
                    live.reject(if matches!(state, ClaudeCommandState::Refused | ClaudeCommandState::Discarded) {
                        errors::native_input_unsent("not_admitted")
                    } else {
                        tb_js::JsError::new(ENDED_WITHOUT_RECEIPT)
                    });
                    return;
                }
                if matches!(state, ClaudeCommandState::Started | ClaudeCommandState::Completed) {
                    self.start_review_input(worker, live);
                    return;
                }
            } else if live.prompt_written.get()
                && state == ClaudeCommandState::Started
                && worker.task_notification_turn_active.get()
                && worker.native_turn_open.get()
            {
                // Claude took this written prompt into the review turn it is running
                // instead of opening a turn of its own. From here on that turn's
                // output, tools and result belong to the prompt; the review keeps what
                // it said before.
                self.adopt_review_for_turn(worker, Some(live));
                return;
            }
        }
        if live.is_some_and(|live| live.steers.borrow().contains(uuid)) {
            // Taken in at the running turn's next model request.
            if state == ClaudeCommandState::Started {
                self.report_steer(worker, uuid, SteeringApplication::Applied { via: "fold".to_owned() });
            }
            return;
        }
        let Some(held) = worker.continuing() else { return };
        let Some(continuation) = held.continuation.read().filter(|continuation| continuation.awaiting.borrow().contains(uuid)) else { return };
        let settle_if_last = |observed: bool| {
            if !observed {
                continuation.dropped.set(continuation.dropped.get() + 1);
            }
            if continuation.awaiting.borrow().is_empty() {
                self.settle_held_continuation(worker, &held);
            }
        };
        if state == ClaudeCommandState::Started {
            continuation.awaiting.borrow_mut().shift_remove(uuid);
            if worker.task_notification_turn_active.get() {
                // Absorbed by Claude's own review turn, which this host turn does not own.
                settle_if_last(self.report_steer_observed(worker, uuid, SteeringApplication::Absorbed));
                return;
            }
            continuation.timer.take();
            worker.continuation_turn.take();
            *held.native_command.borrow_mut() = uuid.to_owned();
            *worker.pending_turn.borrow_mut() = Some(held.clone());
            self.report_steer(worker, uuid, SteeringApplication::Applied { via: "continuation".to_owned() });
            self.mark_worker_activity(worker);
        } else if state.is_terminal() {
            continuation.awaiting.borrow_mut().shift_remove(uuid);
            settle_if_last(self.report_steer_observed(worker, uuid, dropped("not_started")));
        }
    }

    pub(super) fn unfolded_steers(&self, worker: &Worker, pending: &Turn) -> Vec<String> {
        let waiting = |uuid: &&String| matches!(worker.control.command_state(uuid), Some(ClaudeCommandState::Written | ClaudeCommandState::Queued));
        pending.steers.borrow().iter().filter(waiting).cloned().collect()
    }

    /// Queued steers of a turn that ended without continuing are withdrawn
    /// behind a fence: the next prompt waits until none can start as an unowned
    /// turn, and one that still starts is interrupted. Returns unobserved drops.
    fn abandon_steers(&self, worker: &WorkerRef, uuids: Vec<String>, reason: &'static str) -> usize {
        if uuids.is_empty() {
            return 0;
        }
        let unobserved = uuids.iter().filter(|uuid| !self.report_steer_observed(worker, uuid, dropped(reason))).count();
        self.install_stop_fence(worker, uuids.clone(), false, None);
        for uuid in &uuids {
            self.withdraw_command(worker, uuid, if reason == "engine_exit" { "stopped" } else { reason });
        }
        unobserved
    }

    pub(super) fn abandon_unfolded_steers(&self, worker: &WorkerRef, pending: &Turn) {
        self.abandon_steers(worker, self.unfolded_steers(worker, pending), "turn_failed");
    }

    pub(super) fn hold_for_steer_continuation(
        &self,
        worker: &WorkerRef,
        pending: &TurnRef,
        text: String,
        usage: Promise<Option<AdapterUsage>>,
        missed: Vec<String>,
        dropped: usize,
    ) {
        pending.timeout.take();
        pending.background_completion_timer.take();
        pending.assistant_text.take();
        pending.intermediate_delivery_text.take();
        pending.partial_text.take();
        pending.partial_thinking.take();
        pending.last_assistant_was_no_response_placeholder.set(false);
        let (this, worker_ref, turn) = (self.clone(), worker.clone(), pending.clone());
        let timer = set_timeout(CLAUDE_STEER_CONTINUATION_START_MS, move || this.drop_held_continuation(&worker_ref, &turn, "not_started", true));
        *pending.continuation.borrow_mut() = Some(Rc::new(Continuation {
            text: RefCell::new(text),
            usage: RefCell::new(usage),
            awaiting: RefCell::new(missed.into_iter().collect::<IndexSet<String>>()),
            timer: RefCell::new(Some(timer)),
            dropped: Cell::new(dropped),
            cut: Cell::new(false),
        }));
        *worker.continuation_turn.borrow_mut() = Some(pending.clone());
    }

    /// Settles a held turn with its finished first segment and withdraws the
    /// additions still waiting for their own native turn.
    pub(super) fn drop_held_continuation(&self, worker: &WorkerRef, pending: &TurnRef, reason: &'static str, withdraw: bool) {
        let Some(continuation) = pending.continuation.read().filter(|_| is_turn(worker.continuation_turn.borrow().as_ref(), pending)) else { return };
        let waiting: Vec<String> = continuation.awaiting.take().into_iter().collect();
        let lost = if withdraw {
            self.abandon_steers(worker, waiting, reason)
        } else {
            waiting.iter().filter(|uuid| !self.report_steer_observed(worker, uuid, dropped(reason))).count()
        };
        continuation.dropped.set(continuation.dropped.get() + lost);
        self.settle_held_continuation(worker, pending);
    }

    fn settle_held_continuation(&self, worker: &WorkerRef, pending: &TurnRef) {
        if is_turn(worker.continuation_turn.borrow().as_ref(), pending) {
            worker.continuation_turn.take();
        }
        let Some(continuation) = pending.continuation.read() else { return };
        continuation.timer.take();
        // The held segment's cost was never baselined; the next recorded result
        // charges it, so nothing is lost or counted twice.
        let text = continuation.text.read();
        let text = if continuation.cut.get() { with_interrupted_answer_notice(&text, pending.locale) } else { text };
        self.settle_turn_success(worker, pending, &text, continuation.usage.read(), continuation.dropped.get());
    }
}

/// Settled: its progress is final, so no control or later evidence needs it.
fn native_input_settled(entry: &NativeInput) -> bool {
    match entry.reported.get() {
        Some(NativeInputState::Received | NativeInputState::Cancelled | NativeInputState::Dropped) => true,
        Some(NativeInputState::Unknown) => entry.terminal.get(),
        _ => false,
    }
}

/// Whether Claude still owes a terminal state for this command.
pub(super) fn is_unsettled(worker: &Worker, uuid: &str) -> bool {
    !is_terminal_command_state(worker.control.command_state(uuid))
}
