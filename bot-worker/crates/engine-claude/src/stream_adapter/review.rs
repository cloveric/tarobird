//! Background tasks, and the turns in which Claude reviews a finished one.
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use tb_engine_api::errors::Incomplete;
use tb_engine_api::{AnswerPhase, EngineStreamEvent, EventSink, Origin, ResultEvent, TaskNotification, UserMessageInput, errors};
use tb_engine_kit::turn_retry::{EngineRetryReceipt, RetryMode, engine_retryable_error};
use tb_js::hash::uuid;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::timer::set_timeout;
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value, json};
use tb_locale::host_t;
use tb_state::logical_session::is_logical_session_id;

use super::ClaudeStreamAdapter;
use super::message::{markers, to_usage};
use super::send::review_owner;
use super::types::*;
use crate::clock::now_ms;
use crate::native_control::{CLAUDE_REQUEST_MARKER_LISTS, ClaudeCommandState};
use crate::scoped_events::{ClaudeScopeOwner, same_sinks};
use crate::session_usage::RecordResult;
use crate::text::*;
use crate::turn_recovery::is_claude_no_response_placeholder;
use crate::visible_text::sanitize;

fn bound(is_bound: bool) -> Option<Origin> {
    Some(if is_bound { Origin::Bound } else { Origin::Unattributed })
}

fn some_text(text: Option<&str>) -> Option<String> {
    filled(text).map(str::to_owned)
}

fn scope_status(status: &str) -> &'static str {
    match status {
        "completed" | "done" | "success" => "done",
        "failed" | "error" => "error",
        _ => "unknown",
    }
}

impl ClaudeStreamAdapter {
    fn notify(&self, worker: &Worker, event: TaskNotification, handler: Option<&EventSink>) -> Promise<()> {
        self.emit_engine_event(worker, EngineStreamEvent::TaskNotification(Box::new(event)), handler)
    }

    pub(super) fn retire_background_task(&self, worker: &Worker, task_id: &str) {
        let mut retired = worker.retired_background_task_ids.borrow_mut();
        retired.insert(task_id.to_owned());
        trim_oldest(&mut retired, 1024);
    }

    /// Close only the review segment actually observed. Adoption keeps its
    /// pre-input text in the old readonly scope; later output belongs to the new
    /// human turn. No synthetic CLI completion or current-run controls are made.
    pub(super) fn finish_review(&self, worker: &WorkerRef, frame: &Value, adopted: bool) {
        let seen_at = now_ms();
        let failed = frame.prop("is_error").is_some_and(ValueExt::truthy);
        let result = to_task_notification_metadata(frame);
        let result_task_id = filled(result.task_id.as_deref());
        let active_review = worker.notification();
        let task_id_of = |task: &TaskRef| task.borrow().meta.task_id.clone().filter(|id| !id.is_empty());
        // Explicit task identity takes precedence over the currently open review.
        // A late result for B must not borrow A's callback, text or completion slot.
        let owns_slot = result_task_id.is_none() || active_review.as_ref().is_none_or(|review| review.borrow().meta.task_id.as_deref() == result_task_id);
        let pending = if owns_slot {
            active_review.clone()
        } else {
            let queued = worker.queued_task_notifications.borrow();
            queued.iter().find(|queued| queued.entry.borrow().meta.task_id.as_deref() == result_task_id).map(|queued| queued.entry.clone())
        };
        let result_task = result_task_id.and_then(|id| worker.task(id));
        let read = |pick: fn(&BackgroundTask) -> Option<String>| {
            pending.as_ref().and_then(|task| pick(&task.borrow())).or_else(|| result_task.as_ref().and_then(|task| pick(&task.borrow())))
        };
        let scope_of = |task: &Option<TaskRef>| task.as_ref().and_then(|task| task.borrow().review_scope.clone());
        let review_scope = scope_of(&pending).or_else(|| scope_of(&result_task));
        let task_id = result_task_id.map(str::to_owned).or_else(|| pending.as_ref().and_then(task_id_of));
        if let Some(task_id) = &task_id {
            worker.queued_task_notifications.borrow_mut().retain(|queued| queued.entry.borrow().meta.task_id.as_ref() != Some(task_id));
        }
        let clear_owned_review = |has_reply: bool| {
            if !owns_slot {
                return;
            }
            let phase = match () {
                () if failed => AnswerPhase::Interrupted,
                () if has_reply => AnswerPhase::Finished,
                () => AnswerPhase::Unknown,
            };
            report_answer_progress(active_review.as_ref(), phase, None);
            if !adopted && (worker.task_notification_turn_active.get() || self.active_pending_turn(worker).is_none()) {
                worker.native_turn_open.set(false);
            }
            worker.pending_task_notification.take();
            worker.suppress_next_task_notification_assistant.set(false);
            worker.task_notification_turn_active.set(false);
            worker.clear_review_text();
            self.anchor_queued_task_notifications(worker, seen_at);
            self.resolve_task_notification_waiters(worker);
        };
        if let Some(task_id) = &task_id
            && (worker.collected_background_task_ids.borrow_mut().shift_remove(task_id) || worker.retired_background_task_ids.borrow().contains(task_id))
        {
            if let Some(scope) = &review_scope {
                worker.scoped.finish(scope, "unknown");
            }
            return clear_owned_review(false);
        }
        if !owns_slot && pending.is_none() && result_task.is_none() {
            return;
        }
        // A review can launch more background work and then write a long summary
        // before task_started arrives. Anchor only its still-unregistered calls;
        // foreign, collected or replayed review results cannot renew this grace.
        if owns_slot
            && worker.task_notification_turn_active.get()
            && let Some(pending) = &pending
        {
            let pending = pending.borrow();
            for owner in self.unstarted_background_calls(worker) {
                let mut owner = owner.borrow_mut();
                if pending.review_identity.is_some()
                    && same_rc(owner.review_identity.as_ref(), pending.review_identity.as_ref())
                    && owner.turn_id == pending.turn_id
                    && same_sinks(owner.on_engine_event.as_ref(), pending.on_engine_event.as_ref())
                {
                    owner.last_seen_at = seen_at;
                }
            }
        }
        let registered = task_id.as_deref().and_then(|id| worker.task(id));
        let discussion_owned =
            registered.as_ref().and_then(|task| task.borrow().discussion_owned).or_else(|| pending.as_ref().and_then(|task| task.borrow().discussion_owned))
                == Some(true);
        let status = if failed { Some("failed".to_owned()) } else { result.status.clone().or_else(|| read(|task| task.meta.status.clone())) };
        // Only a terminal outcome for an owned task can stand in for a discussion
        // answer. Origin alone can also label progress and partial monitor reviews.
        let discussion_update = discussion_owned && !is_terminal_background_status(status.as_deref());
        if let Some(registered) = &registered {
            let mut registered = registered.borrow_mut();
            registered.review_identity = None;
            registered.review_input_token = None;
        }
        let monitor = |task: &Option<TaskRef>| task.as_ref().and_then(|task| task.borrow().meta.is_monitor_event);
        let is_monitor = discussion_update || monitor(&pending).or_else(|| monitor(&result_task)) == Some(true);
        let metadata = TaskMetadata {
            task_id: task_id.clone(),
            tool_use_id: result.tool_use_id.clone().or_else(|| read(|task| task.meta.tool_use_id.clone())),
            status,
            summary: result.summary.clone().or_else(|| read(|task| task.meta.summary.clone())),
            output_file: result.output_file.clone().or_else(|| read(|task| task.meta.output_file.clone())),
            is_monitor_event: Some(is_monitor),
        };
        let parent = read(|task| task.parent_tool_use_id.clone());
        let turn_of = |task: &Option<TaskRef>| task.as_ref().and_then(|task| task.borrow().turn_id);
        let turn_id = turn_of(&pending).or_else(|| turn_of(&result_task));
        let sink_of = |task: &Option<TaskRef>| task.as_ref().and_then(|task| task.borrow().on_engine_event.clone());
        let own_sink = sink_of(&pending).or_else(|| sink_of(&result_task));
        let is_bound = turn_id.is_some() && own_sink.is_some();
        let sink = own_sink.or_else(|| worker.on_engine_event.read());
        if !is_monitor {
            if let Some(task_id) = &task_id {
                worker.background_tasks.borrow_mut().shift_remove(task_id);
                if discussion_owned {
                    self.retire_background_task(worker, task_id);
                }
            }
            if let Some(id) = filled(metadata.tool_use_id.as_deref()) {
                worker.forget_call(&background_call_key(id, parent.as_deref()));
            }
        }
        let raw_result = match filled(frame.str_prop("result")) {
            Some(result) if owns_slot => merge_intermediate_delivery_text(result, &worker.task_notification_delivery_text.borrow()),
            Some(result) => merge_intermediate_delivery_text(result, ""),
            None if owns_slot => worker.task_notification_assistant_text.read(),
            None => String::new(),
        };
        let result_text = sanitize(&raw_result);
        let has_result = !trim(&result_text).is_empty();
        let review_text = has_result && !is_claude_no_response_placeholder(&result_text);
        let confirmed = !adopted && !failed && !is_monitor && is_terminal_background_status(metadata.status.as_deref());
        let registered = registered.map(|task| {
            // The lifetime below is taken from the task itself, not from this copy.
            let copy = task.borrow().clone();
            (task, copy)
        });
        let known = registered.as_ref().map(|(_, copy)| copy);
        let active = active_review.as_ref().map(|review| review.borrow().clone());
        let artifact_slots = active.as_ref().and_then(|review| review.background_artifact_slots.clone()).filter(|slots| {
            owns_slot && worker.task_notification_turn_active.get() && known.is_some_and(|known| same_rc(known.background_artifact_slots.as_ref(), Some(slots)))
        });
        let queued_artifacts: Vec<Value> =
            artifact_slots.iter().flat_map(|slots| slots.borrow().values().flatten().map(background_artifact_value).collect::<Vec<_>>()).collect();
        let teamwork = known.is_some_and(|known| known.teamwork_background_artifact_signal.is_some());
        // Adoption seals the old review's authenticated calls before switching to the new input.
        let publish_artifacts = !failed
            && !is_monitor
            && filled(parent.as_deref()).is_none()
            && worker.stop_fence.borrow().is_none()
            && known.is_some_and(|known| {
                known.artifact_session_id.is_some()
                    && known.artifact_session_id == worker.session()
                    && !tb_engine_api::is_aborted(known.background_artifact_signal.as_ref())
            })
            && is_reviewable_artifact_status(metadata.status.as_deref())
            && (!teamwork || confirmed);
        let reviewed_batch = publish_artifacts && teamwork && !queued_artifacts.is_empty();
        if let Some((registered, _)) = &registered {
            let lifetime = registered.borrow_mut().artifact_binding_lifetime.take();
            if let Some(lifetime) = lifetime {
                lifetime.abort();
            }
        }
        if let Some(task_id) = task_id.as_deref().filter(|_| !queued_artifacts.is_empty() && !is_monitor) {
            self.retire_background_task(worker, task_id);
        }
        if let Some(slots) = &artifact_slots {
            slots.borrow_mut().clear();
        }
        let artifact_directives: Vec<String> = active
            .as_ref()
            .filter(|review| confirmed && owns_slot && review.teamwork_background_artifact_signal.as_ref().is_some_and(|signal| !signal.is_aborted()))
            .and_then(|review| review.teamwork_artifact_directives.as_ref())
            .map(|directives| directives.borrow().values().cloned().collect())
            .unwrap_or_default();
        // Capture the text before advancing the queue: installing a queued review
        // resets its buffers and must not erase this task's streamed-only result.
        if let Some(scope) = &review_scope {
            if adopted {
                worker.scoped.finish(scope, "done");
            } else {
                worker.scoped.accept(scope, frame, Some(&result_text));
            }
        }
        clear_owned_review(has_result);
        let wait = worker.discussion_answer.read();
        // A command can fail or stop while the model still explains its outcome.
        let reviewed = !failed && is_terminal_background_status(metadata.status.as_deref()) && review_text;
        let work = known.and_then(|known| known.discussion_work.clone());
        let owned_work = work.filter(|work| {
            !adopted && !is_monitor && (!work.timed_out.get() || reviewed) && task_id.as_ref().is_some_and(|task_id| work.task_ids.borrow_mut().remove(task_id))
        });
        let finished = owned_work.as_ref().is_some_and(|work| {
            work.task_ids.borrow().is_empty()
                && !self.unstarted_background_calls(worker).iter().any(|call| same_rc(call.borrow().discussion_work.as_ref(), Some(work)))
        });
        let late_discussion_reply = finished && reviewed && owned_work.as_ref().is_some_and(|work| work.timed_out.get());
        if let (Some(work), Some(wait)) = (&owned_work, &wait)
            && Rc::ptr_eq(&wait.work, work)
        {
            if !reviewed {
                (wait.finish)(Err(errors::incomplete(host_t(wait.locale, "引擎复核这个后台结果时失败了。", &[]), Incomplete::INTERRUPTED)));
            } else if finished {
                (wait.finish)(Ok(result_text.clone()));
            }
        }
        let text = if adopted && !has_result { String::new() } else { render_background_task_turn_result(&metadata, Some(&result_text)) };
        let scope_id = review_scope.as_ref().map(|scope| scope.scope.id.clone());
        if !text.is_empty() || !queued_artifacts.is_empty() {
            let directed = !artifact_directives.is_empty() || reviewed_batch;
            let settles_current_turn =
                !adopted && !is_monitor && turn_id.is_some() && worker.pending().is_some_and(|turn| Some(turn.turn_id) == turn_id && !turn.has_error());
            let has_summary = metadata.summary.as_deref().is_some_and(|summary| !trim(summary).is_empty());
            let no_result = queued_artifacts.is_empty() && artifact_directives.is_empty() && !has_result && !has_summary;
            let has_artifacts = !queued_artifacts.is_empty();
            let event = TaskNotification {
                scope_id,
                text: if directed && !review_text { String::new() } else { text.clone() },
                background_artifacts: has_artifacts.then_some(queued_artifacts),
                note: (has_artifacts && !publish_artifacts).then(|| "artifact_delivery_unconfirmed".to_owned()),
                reviewed_answer: (confirmed && (directed || review_text)).then_some(true),
                teamwork_artifact_directives: (!artifact_directives.is_empty()).then_some(artifact_directives),
                origin: bound(is_bound),
                reason: no_result.then(|| "no_result".to_owned()),
                session_id: worker.session(),
                task_id,
                status: match () {
                    () if failed => Some("failed".to_owned()),
                    () if is_monitor => Some("update".to_owned()),
                    () => metadata.status.clone(),
                },
                summary: metadata.summary.clone(),
                output_file: metadata.output_file.clone(),
                settles_current_turn: settles_current_turn.then_some(true),
                late_discussion_reply,
                suppress_user_delivery: discussion_owned.then_some(true),
                ..TaskNotification::default()
            };
            self.notify(worker, event, sink.as_ref());
            if !adopted && (!discussion_owned || reviewed && known.is_some_and(|known| known.discussion_answer_task)) {
                self.arm_background_task_turn_settlement(worker, &metadata, turn_id, &text, failed);
            }
        } else if scope_id.is_some() {
            // A monitor may intentionally have no separate report. Still close an
            // already-published process card instead of leaving it delivering.
            let event = TaskNotification {
                scope_id,
                origin: Some(Origin::Bound),
                task_id,
                status: Some(if failed { "failed" } else { "completed" }.to_owned()),
                reason: Some("no_result".to_owned()),
                suppress_user_delivery: Some(true),
                ..TaskNotification::default()
            };
            self.notify(worker, event, sink.as_ref());
        }
    }

    pub(super) fn settle_collected_background_task(&self, worker: &WorkerRef, expected_task_id: &str, content: Option<&Value>) {
        let Some((task_id, status)) = parse_claude_task_output_terminal(content).filter(|(task_id, _)| task_id == expected_task_id) else { return };
        let review = worker.notification().filter(|_| worker.task_notification_turn_active.get());
        if let (Some(review), Some(task)) = (review, worker.task(&task_id)) {
            let own = {
                let (review, task) = (review.borrow(), task.borrow());
                review.meta.task_id.as_ref() == Some(&task_id)
                    && filled(task.parent_tool_use_id.as_deref()).is_none()
                    && task.turn_id.is_some()
                    && review.turn_id == task.turn_id
                    && same_sinks(review.on_engine_event.as_ref(), task.on_engine_event.as_ref())
            };
            if own {
                // TaskOutput inside the task's own review is evidence for the upcoming
                // reviewed answer. It does not consume or end the review itself.
                self.observe_terminal(worker, &task_id, &status, &task);
                review.borrow_mut().meta.status = Some(status);
                return;
            }
        }
        self.settle_collected_task(worker, &task_id, &status);
    }

    fn observe_terminal(&self, worker: &WorkerRef, task_id: &str, status: &str, task: &TaskRef) {
        let metadata = TaskMetadata { task_id: Some(task_id.to_owned()), status: Some(status.to_owned()), ..TaskMetadata::default() };
        self.emit_background_task_finished(worker, &metadata, Some(task), false);
    }

    pub(super) fn settle_collected_task(&self, worker: &WorkerRef, task_id: &str, terminal_status: &str) {
        let Some(task) = worker.task(task_id) else { return };
        let work = task.borrow().discussion_work.clone();
        if let Some(work) = work
            && worker.task_notification_turn_active.get()
            && let Some(review) = worker.notification()
        {
            let review_task_id = review.borrow().meta.task_id.clone();
            let reviewing = filled(review_task_id.as_deref()).and_then(|id| worker.task(id));
            if !reviewing.is_some_and(|reviewing| same_rc(reviewing.borrow().discussion_work.as_ref(), Some(&work))) {
                return;
            }
            if review_task_id.as_deref() == Some(task_id) {
                // Keep the current review's slot until the model returns its answer.
                self.observe_terminal(worker, task_id, terminal_status, &task);
                review.borrow_mut().meta.status = Some(terminal_status.to_owned());
                return;
            }
            // One review may read the terminal output of another task from the same
            // discussion input. The reviewing task still owns the eventual answer.
            work.task_ids.borrow_mut().remove(task_id);
        }

        let task = task.borrow().clone();
        let status = match terminal_status {
            "completed" => "done",
            "failed" | "error" => "error",
            _ => "unknown",
        };
        worker.scoped.finish_task(task_id, status);
        if let Some(scope) = &task.review_scope {
            worker.scoped.finish(scope, status);
        }
        if let Some(lifetime) = &task.artifact_binding_lifetime {
            lifetime.abort();
        }
        worker.background_tasks.borrow_mut().shift_remove(task_id);
        worker.collected_background_task_ids.borrow_mut().insert(task_id.to_owned());
        if task.discussion_owned == Some(true) {
            self.retire_background_task(worker, task_id);
        }
        if let Some(key) = task.call_key() {
            worker.forget_call(&key);
        }
        let collected_by_turn = !worker.task_notification_turn_active.get()
            && worker
                .pending()
                .is_some_and(|turn| Some(turn.turn_id) == task.turn_id && same_sinks(turn.on_engine_event.as_ref(), task.on_engine_event.as_ref()));
        let label = task.meta.summary.as_deref().map(trim).filter(|summary| !summary.is_empty()).unwrap_or("Background task");
        let event = TaskNotification {
            text: format!("{label}: {terminal_status}; result collected in the active turn."),
            collected_by_turn: collected_by_turn.then_some(true),
            session_id: worker.session(),
            task_id: Some(task_id.to_owned()),
            origin: bound(task.is_bound()),
            scope_id: task.review_scope.as_ref().map(|scope| scope.scope.id.clone()),
            status: Some(terminal_status.to_owned()),
            suppress_user_delivery: Some(true),
            summary: some_text(task.meta.summary.as_deref()),
            output_file: some_text(task.meta.output_file.as_deref()),
            ..TaskNotification::default()
        };
        self.notify(worker, event, task.on_engine_event.as_ref());
    }

    pub(super) fn emit_background_task_finished(&self, worker: &WorkerRef, metadata: &TaskMetadata, task: Option<&TaskRef>, injected: bool) {
        let Some(task) = task else { return };
        let task = task.borrow().clone();
        let task_id = metadata.task_id.clone().or_else(|| task.meta.task_id.clone()).filter(|id| !id.is_empty());
        let Some(task_id) = task_id.filter(|_| metadata.is_monitor_event != Some(true)) else { return };
        if let Some(pending) = self.active_pending_turn(worker)
            && pending.prompt_written.get()
            && worker.native_turn_open.get()
            && !worker.task_notification_turn_active.get()
            && !worker.fence().is_some_and(|fence| fence.open_turn.get())
            && filled(task.parent_tool_use_id.as_deref()).is_none()
            && task.turn_id == Some(pending.turn_id)
            && task.on_engine_event.is_some()
            && same_sinks(task.on_engine_event.as_ref(), pending.on_engine_event.as_ref())
            && (filled(metadata.tool_use_id.as_deref()).is_none() || metadata.tool_use_id == task.meta.tool_use_id)
            && is_terminal_background_status(metadata.status.as_deref())
        {
            // An injected user notification with command ownership is in that
            // prompt's context. Older system-only receipts need fresh assistant text.
            let in_command = injected && worker.control.command_state(&pending.native_command.borrow()) == Some(ClaudeCommandState::Started);
            let mut receipts = pending.foreground_task_receipts.borrow_mut();
            let receipts = receipts.get_or_insert_with(Default::default);
            match receipts.get(&task_id) {
                Some(receipt) => receipt.answered.set(receipt.answered.get() || in_command),
                None if !worker.finished_background_task_ids.borrow().contains(&task_id) => {
                    let receipt = ForegroundTaskReceipt { answered: in_command.into(), partial_at_receipt: pending.partial_text.read() };
                    receipts.insert(task_id.clone(), receipt);
                }
                None => {}
            }
        }
        if worker.finished_background_task_ids.borrow().contains(&task_id) {
            return;
        }

        let status = metadata.status.clone().or_else(|| task.meta.status.clone());
        worker.scoped.finish_task(&task_id, scope_status(status.as_deref().unwrap_or_default()));
        worker.finished_background_task_ids.borrow_mut().insert(task_id.clone());
        let summary = metadata.summary.clone().or_else(|| task.meta.summary.clone());
        let output_file = metadata.output_file.clone().or_else(|| task.meta.output_file.clone());
        let mut known = task.clone();
        known.merge(metadata);
        known.meta.task_id = Some(task_id.clone());
        known.meta.status = known.meta.status.or_else(|| status.clone());
        known.last_seen_at = now_ms();
        worker.background_tasks.borrow_mut().insert(task_id.clone(), known.into_ref());
        let event = EngineStreamEvent::BackgroundTaskFinished {
            origin: bound(task.is_bound()),
            task_id,
            session_id: worker.session(),
            status: some_text(status.as_deref()),
            summary: some_text(summary.as_deref()),
            output_file: some_text(output_file.as_deref()),
        };
        self.emit_engine_event(worker, event, task.on_engine_event.as_ref());
    }

    fn arm_background_task_turn_settlement(&self, worker: &WorkerRef, metadata: &TaskMetadata, turn_id: Option<u64>, text: &str, review_failed: bool) {
        let Some(pending) = worker.pending().filter(|turn| metadata.is_monitor_event != Some(true) && turn_id == Some(turn.turn_id)) else { return };
        if let Some(id) = filled(metadata.tool_use_id.as_deref()) {
            pending.outstanding_tool_use_ids.borrow_mut().shift_remove(id);
        }
        let result_text = render_background_task_turn_result(metadata, Some(text));
        let (this, worker, turn) = (self.clone(), worker.clone(), pending.clone());
        let timer = set_timeout(BACKGROUND_TASK_TURN_SETTLE_GRACE_MS, move || {
            if !worker.is_pending(&turn) || turn.has_error() {
                return;
            }
            // The turn is only "finished" if it has no tool call still running. Any
            // event clears this timer, so the dangerous case is a LONG SILENT tool call:
            // settling there would resolve the turn with the background task's text and
            // throw away the real answer (and its usage) that arrives seconds later.
            if !turn.outstanding_tool_use_ids.borrow().is_empty() || turn.await_background_answer && !this.discussion_answer_tasks(&worker, &turn).is_empty() {
                return;
            }
            worker.scoped.finish_turn(turn.turn_id, if review_failed { "error" } else { "done" });
            worker.pending_turn.take();
            this.mark_worker_activity(&worker);
            this.clear_pending_turn_timeout(&turn);
            this.abandon_unfolded_steers(&worker, &turn);
            if review_failed {
                let message = filled(Some(&result_text)).unwrap_or("Claude background review failed");
                turn.reject(JsError::new(append_claude_mcp_warnings(message, &turn.engine_warnings.borrow())));
                return;
            }
            let event = ResultEvent { text: result_text.clone(), session_id: worker.session(), foreground_task_ids: None };
            this.emit_engine_event(&worker, EngineStreamEvent::Result(event), turn.on_engine_event.as_ref());
            turn.resolve(tb_engine_api::AdapterResponse { text: result_text, session_id: worker.session(), ..Default::default() });
        });
        *pending.background_completion_timer.borrow_mut() = Some(timer);
    }

    /// An `is_error` result for the written foreground prompt is Claude's terminal
    /// frame; the worker stays alive and its transcript keeps the prompt plus any
    /// completed tool results. Recovery therefore continues the real native session.
    /// Background tasks or a pending review could absorb or interleave with that
    /// continuation, so they withhold the receipt. The CLI has already applied its
    /// own API retries (`system/api_retry`) before reporting this result.
    pub(super) fn reject_with_retry_receipt(&self, worker: &WorkerRef, pending: &TurnRef, frame: &Value, failure: JsError) {
        if pending.absorbed_review.get() {
            return pending.reject(failure);
        }
        // Eligibility reflects the worker at this terminal frame, before any I/O.
        let session_id = worker.session().filter(|session| {
            !session.is_empty()
                && !is_logical_session_id(session)
                && pending.prompt_written.get()
                && self.worker(session).is_some_and(|known| Rc::ptr_eq(&known, worker))
                && worker.running_task_count() == 0
                && worker.pending_task_notification.borrow().is_none()
                && !self.task_notification_turn_busy(worker)
                && worker.task_notification_waiters.borrow().is_empty()
        });
        let receipt = session_id.zip(claude_transient_retry_reason(frame));
        let usage = to_usage(frame.prop("usage"), None);
        let turn = pending.clone();
        let reject = move |usage: Option<tb_engine_api::AdapterUsage>| {
            // The recovery path owns accounting for retry receipts. A terminal
            // failure without that receipt is recorded by the ordinary Host ledger.
            turn.reject(match receipt {
                Some((session_id, reason)) => {
                    let retry = EngineRetryReceipt {
                        session_id,
                        mode: RetryMode::Continue,
                        reason,
                        unfinished_work: false,
                        reconcile_tools: None,
                        release_tools: None,
                        retry_after_ms: None,
                        usage,
                    };
                    engine_retryable_error(failure.message(), retry, Some(failure.clone()))
                }
                None => errors::with_failed_turn_usage(failure, usage.as_ref()),
            });
        };
        let Some(usage) = usage else { return reject(None) };
        let cost = self.turn_cost_usd(worker, frame);
        tb_js::spawn(async move {
            let cost_usd = cost.await.ok().flatten();
            reject(Some(tb_engine_api::AdapterUsage { cost_usd, ..usage }));
        });
    }

    /// This foreground result's cost from Claude's session-cumulative ledger; the
    /// same normalization serves success and failure receipts. Background review
    /// results are not baselines, so their cost folds into the next recorded
    /// foreground turn instead of being lost.
    pub(super) fn turn_cost_usd(&self, worker: &WorkerRef, frame: &Value) -> Promise<Option<f64>> {
        let Some(session_id) = worker.session().filter(|session| !session.is_empty()) else { return Promise::resolved(None) };
        let (this, worker) = (self.clone(), worker.clone());
        let (total, result_id) = (frame.prop("total_cost_usd").cloned(), frame.str_prop("uuid").map(str::to_owned));
        Promise::start(async move {
            let recorded = this
                .session_usage
                .record_result(RecordResult {
                    session_id: &session_id,
                    workspace: worker.workspace_path.as_deref(),
                    total_cost_usd: total.as_ref(),
                    result_id: result_id.as_deref(),
                    fresh_ledger: worker.fresh_cost_ledger.get(),
                })
                .await;
            // Until a baseline is stored, a fresh session's ledger still counts from zero.
            if recorded.baseline_saved {
                worker.fresh_cost_ledger.set(false);
            }
            Ok(recorded.cost_usd)
        })
    }

    pub(super) fn task_notification_turn_busy(&self, worker: &Worker) -> bool {
        // The terminal system notification only records ownership metadata. Give
        // Claude a bounded window to start its synthetic review, but do not reserve
        // stdin forever when that follow-up frame never arrives.
        worker.task_notification_turn_active.get()
            || worker
                .pending_task_notification
                .borrow()
                .as_ref()
                .is_some_and(|pending| now_ms() - pending.borrow().last_seen_at < self.task_notification_start_grace_ms)
    }

    pub(super) fn active_pending_turn(&self, worker: &Worker) -> Option<TurnRef> {
        worker.pending().filter(|turn| !turn.native_admission.get() || turn.native_started.get())
    }

    pub(super) fn result_names_turn(&self, frame: &Value, turn: &Turn) -> bool {
        frame.str_prop("type") == Some("result") && markers(frame).contains(&turn.native_command.borrow().as_str())
    }

    pub(super) fn review_input_protocol_ready(&self, worker: &Worker) -> bool {
        self.soft_stop_ready(worker) && worker.control.has(CLAUDE_REQUEST_MARKER_LISTS)
    }

    /// `owner_key` comes from [`review_owner`].
    pub(super) fn can_admit_review_input(&self, worker: &Worker, owner_key: Option<&str>, own_pending: Option<&TurnRef>) -> bool {
        let Some(owner_key) = owner_key else { return false };
        if worker.retired.get()
            || worker.pending_turn.borrow().as_ref().is_some_and(|turn| !is_turn(own_pending, turn))
            || worker.continuation_turn.borrow().is_some()
            || worker.stop_fence.borrow().is_some()
            || !self.review_input_protocol_ready(worker)
            || !worker.control.can_track()
            || !self.has_native_input_room(worker)
        {
            return false;
        }
        let owns = |task: &TaskRef| {
            let task = task.borrow();
            task.input_owner_key.as_deref() == Some(owner_key) && task.is_bound()
        };
        // The CLI may choose a queued review before taking this prompt. Even a
        // later review must belong to the same conversation, never a shared one.
        worker.pending_task_notification.borrow().as_ref().is_some_and(owns)
            && worker.background_tasks.borrow().values().all(owns)
            && self.unstarted_background_calls(worker).iter().all(owns)
            && worker.queued_task_notifications.borrow().iter().all(|queued| owns(&queued.entry))
    }

    pub(super) fn review_input_target(&self, session_id: &str, owner_key: &str) -> Option<String> {
        let worker = self.worker(session_id)?;
        if self.is_destroyed()
            || worker.pending_turn.borrow().is_some()
            || worker.continuation_turn.borrow().is_some()
            || worker.discussion_answer.borrow().is_some()
            || !self.task_notification_turn_busy(&worker)
            || !self.can_admit_review_input(&worker, filled(Some(owner_key)), None)
        {
            return None;
        }
        let review = worker.notification()?;
        let token = review.borrow_mut().review_input_token.get_or_insert_with(uuid).clone();
        let task_id = review.borrow().meta.task_id.clone();
        if let Some(task) = filled(task_id.as_deref()).and_then(|id| worker.task(id)) {
            task.borrow_mut().review_input_token = Some(token.clone());
        }
        Some(token)
    }

    pub(super) fn start_review_input(&self, worker: &WorkerRef, pending: &TurnRef) {
        if pending.native_started.replace(true) {
            return;
        }
        let native = worker.native_input_by_uuid.borrow().get(pending.native_command.borrow().as_str()).cloned();
        if let Some(native) = native {
            self.report_native_input(&native, tb_engine_api::NativeInputState::Dequeued, None);
        }
        let event = EngineStreamEvent::NativeInputWait { status: "finished".to_owned(), session_id: worker.session(), engine: None };
        self.emit_engine_event(worker, event, pending.on_engine_event.as_ref());
        worker.on_engine_event.borrow_mut().clone_from(&pending.on_engine_event);
        self.adopt_review_for_turn(worker, Some(pending));
        worker.native_turn_open.set(true);
        self.arm_turn_inactivity_watchdog(worker);
    }

    pub(super) fn adopt_review_for_turn(&self, worker: &WorkerRef, pending: Option<&TurnRef>) {
        if !worker.task_notification_turn_active.get() {
            return;
        }
        if worker.native_turn_open.get() {
            if let Some(pending) = pending {
                pending.absorbed_review.set(true);
            }
            self.finish_review(worker, &json!({ "type": "review_adopted" }), true);
        }
        // A preinstalled notification is bookkeeping, not evidence that its
        // native turn has begun. Keep it pending behind this actual human turn.
        if worker.task_notification_turn_active.get()
            && let Some(entry) = worker.pending_task_notification.take()
        {
            worker.queued_task_notifications.borrow_mut().insert(0, QueuedNotification { entry, review_turn: false });
            worker.task_notification_turn_active.set(false);
            worker.suppress_next_task_notification_assistant.set(false);
            worker.clear_review_text();
        }
    }

    fn settle_expired_task_notification(&self, worker: &WorkerRef) {
        if worker.task_notification_turn_active.get() {
            return;
        }
        let expired = worker.notification().filter(|pending| now_ms() - pending.borrow().last_seen_at >= self.task_notification_start_grace_ms);
        let Some(pending) = expired else { return };
        worker.pending_task_notification.take();
        if worker.pending_turn.borrow().is_none() && worker.continuation_turn.borrow().is_none() && !worker.task_notification_turn_active.get() {
            worker.native_turn_open.set(false);
        }
        let pending = pending.borrow().clone();
        let Some(task_id) = filled(pending.meta.task_id.as_deref()) else { return };
        let Some(task_ref) = worker.task(task_id).filter(|_| worker.finished_background_task_ids.borrow().contains(task_id)) else { return };

        // The notification slot can expire before the originating model request
        // returns. Keep that task owned through the discussion's own deadline.
        if self.active_pending_turn(worker).is_some_and(|turn| owns_discussion_answer_task(&turn, Some(&task_ref))) {
            return;
        }
        let task = task_ref.borrow().clone();
        if let Some(work) = &task.discussion_work
            && (work.timed_out.get() || worker.discussion_answer.borrow().as_ref().is_some_and(|answer| Rc::ptr_eq(&answer.work, work)))
        {
            return;
        }

        if let Some(scope) = &pending.review_scope {
            worker.scoped.finish(scope, "unknown");
        }
        if let Some(lifetime) = &task.artifact_binding_lifetime {
            lifetime.abort();
        }
        worker.background_tasks.borrow_mut().shift_remove(task_id);
        worker.collected_background_task_ids.borrow_mut().insert(task_id.to_owned());
        if task.discussion_owned == Some(true) {
            self.retire_background_task(worker, task_id);
        }
        let tool_use_id = pending.meta.tool_use_id.clone().or_else(|| task.meta.tool_use_id.clone());
        if let Some(id) = filled(tool_use_id.as_deref()) {
            worker.forget_call(&background_call_key(id, pending.parent_tool_use_id.as_deref().or(task.parent_tool_use_id.as_deref())));
        }
        let status = pending.meta.status.clone().or_else(|| task.meta.status.clone()).unwrap_or_else(|| "unknown".to_owned());
        let summary = pending.meta.summary.clone().or_else(|| task.meta.summary.clone());
        let output_file = pending.meta.output_file.clone().or_else(|| task.meta.output_file.clone());
        let label = summary.as_deref().map(trim).filter(|summary| !summary.is_empty()).unwrap_or("Background task");
        let event = TaskNotification {
            origin: bound(task.is_bound()),
            scope_id: pending.review_scope.as_ref().map(|scope| scope.scope.id.clone()),
            reason: Some("no_result".to_owned()),
            text: format!("{label}: {status}; no separate review started within the bounded grace window."),
            session_id: worker.session(),
            task_id: Some(task_id.to_owned()),
            status: Some(status),
            suppress_user_delivery: Some(true),
            summary: some_text(summary.as_deref()),
            output_file: some_text(output_file.as_deref()),
            ..TaskNotification::default()
        };
        self.notify(worker, event, task.on_engine_event.as_ref());
    }

    /// True when a review turn is running for a DIFFERENT task than `task_id`.
    pub(super) fn foreign_review_active(&self, worker: &Worker, task_id: Option<&str>) -> bool {
        worker.task_notification_turn_active.get()
            && task_id.is_some()
            && worker.pending_task_notification.borrow().as_ref().is_some_and(|pending| {
                let pending = pending.borrow();
                pending.meta.task_id.is_some() && pending.meta.task_id.as_deref() != task_id
            })
    }

    /// Anchor the start-grace window of unstarted task notifications to when the
    ///  blocking review or foreground turn actually ended, so a long blocking turn
    ///  does not expire queued notifications with 0ms grace while stale entries
    ///  still expire once grace elapses after turn release.
    pub(super) fn anchor_queued_task_notifications(&self, worker: &Worker, now: i64) {
        if !worker.task_notification_turn_active.get()
            && let Some(pending) = worker.pending_task_notification.borrow().as_ref()
        {
            pending.borrow_mut().last_seen_at = now;
        }
        for queued in worker.queued_task_notifications.borrow().iter().filter(|queued| !queued.review_turn) {
            queued.entry.borrow_mut().last_seen_at = now;
        }
    }

    /// Install the next queued cross-turn notification once the slot is free.
    ///  The finished banner already went out when the task completed; installing
    ///  only restores the attribution/review bookkeeping the clobber used to
    ///  destroy.
    fn install_next_queued_task_notification(&self, worker: &WorkerRef) {
        if self.task_notification_turn_busy(worker) || worker.queued_task_notifications.borrow().is_empty() {
            return;
        }
        let next = worker.queued_task_notifications.borrow_mut().remove(0);
        let mut entry = next.entry.borrow().clone();
        if next.review_turn {
            entry.last_seen_at = now_ms();
        }
        let entry = entry.into_ref();
        *worker.pending_task_notification.borrow_mut() = Some(entry.clone());
        if next.review_turn {
            self.ensure_review_scope(worker, &entry);
            worker.task_notification_turn_active.set(true);
            worker.clear_review_text();
        }
    }

    /// A background call made while reviewing a task that can queue App files
    /// keeps that task's file capability: same originating signal and session,
    /// so its own review publishes through the same conversation publisher. Only
    /// plain chains inherit; Teamwork, monitor, discussion and subagent reviews,
    /// a stop, an aborted origin or a session change leave the call without it.
    pub(super) fn inherited_artifact_capability(&self, worker: &Worker, review: &BackgroundTask) -> Option<(AbortSignal, String)> {
        let signal = review.background_artifact_signal.clone().filter(|signal| !signal.is_aborted())?;
        let session_id = review.artifact_session_id.clone().filter(|session| !session.is_empty())?;
        let slots = review.background_artifact_slots.as_ref()?;
        let reviewed = filled(review.meta.task_id.as_deref()).and_then(|id| worker.task(id))?;
        let reviewed = reviewed.borrow();
        let plain = Some(&session_id) == worker.current_session_id.borrow().as_ref()
            && same_rc(reviewed.background_artifact_slots.as_ref(), Some(slots))
            && filled(review.parent_tool_use_id.as_deref()).is_none()
            && !review.is_monitor()
            && review.discussion_owned != Some(true)
            && reviewed.discussion_work.is_none()
            && review.teamwork_background_artifact_signal.is_none()
            && worker.stop_fence.borrow().is_none()
            && is_reviewable_artifact_status(review.meta.status.as_deref());
        plain.then_some((signal, session_id))
    }

    pub(super) fn remember_background_tool(&self, worker: &Worker, id: &str, owner: TaskRef) {
        if id.is_empty() || tb_js::string::len16(id) > 512 {
            return;
        }
        let key = background_call_key(id, owner.borrow().parent_tool_use_id.as_deref());
        if worker.ambiguous_background_calls.borrow().contains(&key) {
            return;
        }
        let previous = worker.background_tool_owners.borrow().get(&key).cloned();
        if let Some(previous) = previous {
            let (previous, owner) = (previous.borrow(), owner.borrow());
            if previous.input_owner_key != owner.input_owner_key
                || previous.turn_id != owner.turn_id
                || !same_sinks(previous.on_engine_event.as_ref(), owner.on_engine_event.as_ref())
                || !same_rc(previous.review_identity.as_ref(), owner.review_identity.as_ref())
            {
                worker.forget_call(&key);
                let mut ambiguous = worker.ambiguous_background_calls.borrow_mut();
                ambiguous.insert(key);
                trim_oldest(&mut ambiguous, 1024);
            }
            // Keep the first binding and its acknowledgement marker on a replay.
            return;
        }
        if worker.background_tool_owners.borrow().len() >= 1024 {
            return;
        }
        if let Some(turn) = self.active_pending_turn(worker)
            && let Some(tools) = &turn.app_platform_tools
            && !worker.task_notification_turn_active.get()
        {
            let mut owner = owner.borrow_mut();
            if filled(owner.parent_tool_use_id.as_deref()).is_none() && owner.turn_id == Some(turn.turn_id) {
                owner.teamwork_background_artifact_signal = turn.teamwork_background_artifact_signal.clone();
                owner.background_artifact_signal = tools.background_artifact_signal.clone();
                owner.artifact_session_id = worker.session();
            }
        }
        worker.background_tool_owners.borrow_mut().insert(key.clone(), owner);
        worker.explicit_background_tool_use_ids.borrow_mut().insert(key);
    }

    /// Existing explicit call bindings that have not acquired a native task ID.
    /// A per-read projection, not another task registry; completed/collected tasks
    /// keep their existing cleanup and must never acquire a new start grace.
    pub(super) fn unstarted_background_calls(&self, worker: &Worker) -> Vec<TaskRef> {
        let owners = worker.background_tool_owners.borrow();
        if owners.is_empty() {
            return Vec::new();
        }
        let registered: HashSet<String> = worker.background_tasks.borrow().values().filter_map(|task| task.borrow().call_key()).collect();
        let explicit = worker.explicit_background_tool_use_ids.borrow();
        owners.iter().filter(|(key, _)| explicit.contains(*key) && !registered.contains(*key)).map(|(_, owner)| owner.clone()).collect()
    }

    /// The parent Agent call of a subagent-launched background task, from its
    /// tracked task or its unique explicit call binding. A main-thread binding
    /// of the same call ID, or more than one parent, resolves nothing.
    pub(super) fn nested_background_call_parent(&self, worker: &Worker, frame: &Value) -> Option<String> {
        if let Some(tracked) = frame.str_prop("task_id").and_then(|id| worker.task(id)) {
            return tracked.borrow().parent_tool_use_id.clone().filter(|parent| !parent.is_empty());
        }
        let call_id = filled(frame.str_prop("tool_use_id"))?;
        let explicit = worker.explicit_background_tool_use_ids.borrow();
        if explicit.contains(call_id) {
            return None;
        }
        let owners = worker.background_tool_owners.borrow();
        let mut parents = explicit.iter().filter_map(|key| {
            let parent = owners.get(key)?.borrow().parent_tool_use_id.clone().filter(|parent| !parent.is_empty())?;
            (*key == background_call_key(call_id, Some(&parent))).then_some(parent)
        });
        let parent = parents.next()?;
        parents.all(|other| other == parent).then_some(parent)
    }

    pub(super) fn track_background_task(&self, worker: &Worker, metadata: &TaskMetadata, child_owner: Option<&BackgroundTask>) {
        let Some(task_id) = filled(metadata.task_id.as_deref()) else { return };
        if worker.retired_background_task_ids.borrow().contains(task_id) {
            return;
        }
        let tool_use_id = filled(metadata.tool_use_id.as_deref());
        // The CLI can report task_started AFTER the originating foreground turn
        // completed. A call-id binding outranks whichever turn is active now.
        let captured = tool_use_id.and_then(|id| {
            let key = background_call_key(id, child_owner.and_then(|owner| owner.parent_tool_use_id.as_deref()));
            worker.background_tool_owners.borrow().get(&key).cloned()
        });
        // A replay cannot replace a task's captured owner.
        if tool_use_id.is_some() && captured.is_none() || worker.background_tasks.borrow().contains_key(task_id) {
            return;
        }
        // A start without a native call ID has no provable foreground owner.
        // Keep its lifecycle, but never borrow a newer prompt or its permissions.
        let captured = captured.map(|owner| owner.borrow().clone());
        let owner = captured.as_ref().or(child_owner).cloned().unwrap_or_default();
        worker.scoped.bind_task(tool_use_id, task_id);
        worker.collected_background_task_ids.borrow_mut().shift_remove(task_id);
        worker.finished_background_task_ids.borrow_mut().shift_remove(task_id);
        let mut task = BackgroundTask {
            meta: metadata.clone(),
            input_owner_key: owner.input_owner_key,
            turn_id: owner.turn_id,
            on_engine_event: owner.on_engine_event.or_else(|| if tool_use_id.is_none() { worker.on_engine_event.read() } else { None }),
            on_approval_request: owner.on_approval_request,
            discussion_owned: owner.discussion_owned,
            discussion_answer_task: owner.discussion_answer_task,
            discussion_work: owner.discussion_work,
            parent_tool_use_id: child_owner.and_then(|owner| owner.parent_tool_use_id.clone()),
            last_seen_at: now_ms(),
            ..BackgroundTask::default()
        };
        if let Some(work) = &task.discussion_work {
            work.task_ids.borrow_mut().insert(task_id.to_owned());
        }
        if let Some(captured) = captured.filter(|_| child_owner.is_none()) {
            if captured.background_artifact_signal.is_some() && filled(captured.artifact_session_id.as_deref()).is_some() {
                task.artifact_session_id = captured.artifact_session_id;
                task.background_artifact_signal = captured.background_artifact_signal;
                task.background_artifact_slots = Some(Rc::default());
            }
            if captured.teamwork_background_artifact_signal.is_some() {
                task.teamwork_background_artifact_signal = captured.teamwork_background_artifact_signal;
                task.teamwork_artifact_directives = Some(Rc::default());
            }
        }
        let (is_bound, sink) = (task.is_bound(), task.on_engine_event.clone());
        worker.background_tasks.borrow_mut().insert(task_id.to_owned(), task.into_ref());
        let event = EngineStreamEvent::BackgroundTaskStarted {
            origin: bound(is_bound),
            task_id: task_id.to_owned(),
            tool_use_id: tool_use_id.map(str::to_owned),
            session_id: worker.session(),
            description: some_text(metadata.summary.as_deref()),
        };
        self.emit_engine_event(worker, event, sink.as_ref());
    }

    pub(super) fn ensure_review_scope(&self, worker: &Worker, task: &TaskRef) {
        let task_id = task.borrow().meta.task_id.clone().filter(|id| !id.is_empty());
        if task_id
            .as_ref()
            .is_some_and(|id| worker.collected_background_task_ids.borrow().contains(id) || worker.retired_background_task_ids.borrow().contains(id))
        {
            return;
        }
        let identity = task.borrow_mut().review_identity.get_or_insert_with(Rc::default).clone();
        let registered = task_id.as_deref().and_then(|id| worker.task(id));
        // Native notification replays copy the registered task into a fresh slot
        // object. Retain this review's identity until its result, even without UI.
        if let Some(registered) = &registered {
            registered.borrow_mut().review_identity = Some(identity);
        }
        let known = task.borrow().clone();
        if known.review_scope.as_ref().is_some_and(|scope| !scope.closed()) {
            return;
        }
        let (Some(turn_id), Some(emit)) = (known.turn_id, known.on_engine_event) else { return };
        let owner = ClaudeScopeOwner { emit, turn_id: Some(turn_id), origin: Origin::Bound, input_owner_key: known.input_owner_key };
        let scope = worker.scoped.start_review(owner, task_id.as_deref(), known.meta.summary.as_deref());
        task.borrow_mut().review_scope.clone_from(&scope);
        if let Some(registered) = registered {
            registered.borrow_mut().review_scope = scope;
        }
    }

    pub(super) async fn wait_for_review_admission(&self, worker: &WorkerRef, input: &UserMessageInput) -> Res {
        if input.native_review_admission {
            return if self.can_admit_review_input(worker, review_owner(input), None) { Ok(()) } else { Err(self.reject_review_input(input)) };
        }
        if !self.task_notification_turn_busy(worker) {
            return Ok(());
        }
        let report = async |status: &str| {
            if let Some(sink) = &input.on_engine_event {
                let event = EngineStreamEvent::BackgroundReviewWait { status: status.to_owned(), session_id: worker.session(), engine: None };
                let _ = self.emit_engine_event(worker, event, Some(sink)).await;
            }
        };
        report("started").await;
        while self.task_notification_turn_busy(worker) {
            if let Err(error) = self.wait_for_task_notification_turn(worker, input.abort_signal.as_ref()).await {
                report("cancelled").await;
                return Err(error);
            }
        }
        report("finished").await;
        Ok(())
    }

    fn grace_timer(&self, worker: &WorkerRef, waiter: &Rc<NotificationWaiter>) {
        let Some(pending) = worker.notification() else { return };
        let left = (self.task_notification_start_grace_ms - (now_ms() - pending.borrow().last_seen_at)).max(0);
        let (this, worker, fired) = (self.clone(), worker.clone(), Rc::downgrade(waiter));
        let timer = set_timeout(left as u64 + 1, move || {
            if let Some(waiter) = fired.upgrade() {
                waiter.grace_timer.take();
            }
            this.resolve_task_notification_waiters(&worker);
        });
        *waiter.grace_timer.borrow_mut() = Some(timer);
    }

    fn wait_for_task_notification_turn(&self, worker: &WorkerRef, signal: Option<&AbortSignal>) -> Promise<()> {
        if !self.task_notification_turn_busy(worker) {
            return Promise::resolved(());
        }
        let stopped = || JsError::new("Task was stopped by user");
        if tb_engine_api::is_aborted(signal) {
            return Promise::rejected(stopped());
        }
        let waiter = Rc::new(NotificationWaiter { done: Deferred::new(), abort_listener: RefCell::default(), grace_timer: RefCell::default() });
        if let Some(signal) = signal {
            let (worker, aborted) = (Rc::downgrade(worker), Rc::downgrade(&waiter));
            let listener = signal.on_abort(move |_| {
                let Some(waiter) = aborted.upgrade() else { return };
                if let Some(worker) = worker.upgrade() {
                    worker.task_notification_waiters.borrow_mut().retain(|known| !Rc::ptr_eq(known, &waiter));
                }
                waiter.grace_timer.take();
                waiter.done.reject(stopped());
            });
            *waiter.abort_listener.borrow_mut() = Some(listener);
        }
        worker.task_notification_waiters.borrow_mut().push(waiter.clone());
        if !worker.task_notification_turn_active.get() {
            self.grace_timer(worker, &waiter);
        }
        waiter.done.promise()
    }

    pub(super) fn resolve_task_notification_waiters(&self, worker: &WorkerRef) {
        self.advance_task_notification_queue(worker);
        if self.task_notification_turn_busy(worker) {
            // Still busy — either a review turn runs, or a (possibly just-installed or
            // replaced) notification holds a fresh grace window. A waiter whose grace
            // timer already fired has none left, and nothing else re-arms it: before
            // this re-arm, a notification replaced during the window left queued
            // foreground turns waiting forever (stdin never written) until /stop,
            // worker death, or the 6h prune.
            if !worker.task_notification_turn_active.get() {
                let waiters = worker.task_notification_waiters.read();
                for waiter in waiters.iter().filter(|waiter| waiter.grace_timer.borrow().is_none()) {
                    self.grace_timer(worker, waiter);
                }
            }
            return;
        }
        for waiter in worker.task_notification_waiters.take() {
            waiter.grace_timer.take();
            waiter.abort_listener.take();
            waiter.done.resolve(());
        }
    }

    pub(super) fn advance_task_notification_queue(&self, worker: &WorkerRef) {
        // Drain already-expired system-only notifications before releasing a
        // foreground waiter. With a zero grace (tests/operator override), more
        // than one queued completion may be ready in the same stdout batch.
        loop {
            self.settle_expired_task_notification(worker);
            self.install_next_queued_task_notification(worker);
            if self.task_notification_turn_busy(worker) || worker.pending_task_notification.borrow().is_none() {
                break;
            }
        }
    }

    pub(super) fn reject_task_notification_waiters(&self, worker: &Worker, error: &JsError) {
        for waiter in worker.task_notification_waiters.take() {
            waiter.grace_timer.take();
            waiter.abort_listener.take();
            waiter.done.reject(error.clone());
        }
    }
}

/// `BackgroundArtifactCall` as the event carries it.
fn background_artifact_value(call: &tb_engine_kit::app_artifact_args::BackgroundArtifactCall) -> Value {
    use tb_engine_kit::app_artifact_args::BackgroundArtifactCall::{Batch, File};
    let (File { arguments, call_id } | Batch { arguments, call_id }) = call;
    json!({ "name": call.name(), "arguments": arguments, "callId": call_id })
}
