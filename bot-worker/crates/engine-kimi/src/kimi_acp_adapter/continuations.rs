//! Review turns Kimi starts by itself after a background task: holding prompts
//! back while one runs, and delivering what it wrote once it has ended.
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, Origin, TaskNotification, UserMessageInput};
use tb_engine_kit::generated_files::append_saved_artifact_delivery_tags;
use tb_js::string::trim;
use tb_js::time::{now_ms, sleep};
use tb_js::timer::set_timeout;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, re, spawn};

use super::tasks::{is_suppressed, started_in, task_session};
use super::types::{Continuation, HookTerminal, PlanRetry, TerminalTask, Worker, emit};
use super::wire::{kimi_output_tail, list_kimi_session_wire_paths};
use super::{Adapter, HOOK_RELAY_DRAIN_TIMEOUT_MS, KIMI_PLAN_RETRY_DELAYS_MS, STOPPED_BY_USER, log_failure, with_timeout};
use crate::kimi_plan_wire::PlanReadState;

/// Like Claude, Codex and Antigravity: a result whose starting turn is known is "bound" to that request,
/// otherwise "unattributed". Either way the App shows it as the folded background-task report instead of
/// the whole output as a plain message.
pub fn notification_origin(started_in_turn_id: Option<i64>) -> Origin {
    if started_in_turn_id.is_some() { Origin::Bound } else { Origin::Unattributed }
}

/// `Promise.race([delivery, stopped])`: a hung event delivery must not outlast a stop.
async fn unless_stopped(signal: Option<&AbortSignal>, delivery: Promise<()>) -> Res {
    let Some(signal) = signal else {
        let _ = delivery.await;
        return Ok(());
    };
    tokio::select! {
        biased;
        _ = signal.cancelled() => Err(JsError::new(STOPPED_BY_USER)),
        _ = delivery => Ok(()),
    }
}

fn is_same(a: Option<Rc<Continuation>>, b: &Rc<Continuation>) -> bool {
    a.is_some_and(|a| Rc::ptr_eq(&a, b))
}

fn filled(text: Option<String>) -> Option<String> {
    text.map(|text| trim(&text).to_owned()).filter(|text| !text.is_empty())
}

impl Adapter {
    pub(super) fn background_continuation_for_update(&self, worker: &Worker) -> Option<Rc<Continuation>> {
        let active = worker.active_hook_turn.get();
        if let Some(active_task_id) = active.as_ref().and_then(|active| active.reviews()) {
            return worker.background_continuations.get(active_task_id);
        }
        if worker.pending_turn.is_some() || worker.background_continuations.is_empty() {
            return None;
        }
        let mut candidates = unstarted(worker).into_iter();
        candidates.next().filter(|_| candidates.next().is_none())
    }

    pub(super) fn background_continuation_turn_busy(&self, worker: &Worker) -> bool {
        // An ignored duplicate review is still a turn Kimi runs: a prompt sent now
        // would be queued behind it and answered at once with an empty end_turn.
        !worker.background_continuations.is_empty() || self.is_ignored_kimi_hook_turn_running(worker, now_ms())
    }

    /// Hold a foreground prompt until no Kimi-owned turn is running, and show
    /// the hold as the existing background-review admission wait.
    pub(super) async fn wait_for_kimi_owned_turns(self: &Rc<Self>, worker: &Rc<Worker>, input: &UserMessageInput) -> Res {
        self.refresh_ignored_kimi_hook_turn_from_wire(worker).await;
        // The worker can be removed during any await here. Nothing would release a
        // waiter added afterwards, so stop holding and let the turn report why the
        // worker is gone.
        if worker.removed.get() || !self.background_continuation_turn_busy(worker) {
            return Ok(());
        }
        // No turn is registered yet, so a stop reaches this hold only here.
        let signal = input.abort_signal.as_ref();
        let report = |status: &str| {
            let event = EngineStreamEvent::BackgroundReviewWait { status: status.to_owned(), session_id: worker.session_id(), engine: Some("kimi".to_owned()) };
            unless_stopped(signal, emit(&input.on_engine_event, event))
        };
        let held = async {
            report("started").await?;
            // Re-check after every wake-up: another review can start in the same
            // relay batch that completed the previous one.
            while !worker.removed.get() && self.background_continuation_turn_busy(worker) {
                self.wait_for_background_continuation(worker, signal).await?;
            }
            Ok(())
        };
        if let Err(error) = held.await {
            let _ = report("cancelled").await;
            return Err(error);
        }
        report(if worker.removed.get() { "cancelled" } else { "finished" }).await
    }

    async fn wait_for_background_continuation(&self, worker: &Worker, signal: Option<&AbortSignal>) -> Res {
        if signal.is_some_and(AbortSignal::is_aborted) {
            return Err(JsError::new(STOPPED_BY_USER));
        }
        let waiter = Deferred::new();
        worker.background_continuation_waiters.borrow_mut().push(waiter.clone());
        self.resolve_background_continuation_waiters(worker);
        let Some(signal) = signal else { return waiter.promise().await };
        tokio::select! {
            biased;
            result = waiter.promise() => result,
            _ = signal.cancelled() => {
                worker.background_continuation_waiters.borrow_mut().retain(|other| !other.promise().same(&waiter.promise()));
                Err(JsError::new(STOPPED_BY_USER))
            }
        }
    }

    pub(super) fn resolve_background_continuation_waiters(&self, worker: &Worker) {
        if worker.background_continuation_waiters.borrow().is_empty() || self.background_continuation_turn_busy(worker) {
            return;
        }
        for waiter in worker.background_continuation_waiters.take() {
            waiter.resolve(());
        }
    }

    pub(super) fn reject_background_continuation_waiters(&self, worker: &Worker, error: &JsError) {
        for waiter in worker.background_continuation_waiters.take() {
            waiter.reject(error.clone());
        }
    }

    pub(super) fn schedule_kimi_continuation_finish(self: &Rc<Self>, worker: &Rc<Worker>, continuation: &Rc<Continuation>, terminal: HookTerminal) {
        if let Some(active) = worker.active_hook_turn.get().filter(|active| active.continuation_task_id.as_ref() == Some(&continuation.task_id)) {
            active.terminal_observed.set(true);
        }
        continuation.active_turn_id.set(None);
        continuation.last_seen_at.set(now_ms());
        let terminal = Rc::new(terminal);
        continuation.pending_terminal.set(Some(terminal.clone()));
        continuation.terminal_timer.clear();
        if self.hook_terminal_grace_ms == 0 {
            self.finish_kimi_continuation_after_session_updates(worker, continuation, terminal);
            return;
        }
        let (adapter, worker, owner) = (self.clone(), worker.clone(), continuation.clone());
        continuation.terminal_timer.set(set_timeout(self.hook_terminal_grace_ms, move || {
            owner.terminal_timer.clear();
            if let Some(pending_terminal) = owner.pending_terminal.get() {
                adapter.finish_kimi_continuation_after_session_updates(&worker, &owner, pending_terminal);
            }
        }));
    }

    fn finish_kimi_continuation_after_session_updates(self: &Rc<Self>, worker: &Rc<Worker>, continuation: &Rc<Continuation>, terminal: Rc<HookTerminal>) {
        // ACP text and the independent Stop Hook can arrive in either order. Queue
        // terminal delivery behind every accepted ACP update so finishing cannot
        // clear the continuation route while its final text is being dispatched.
        let (adapter, worker, continuation) = (self.clone(), worker.clone(), continuation.clone());
        spawn(async move {
            adapter.drain_kimi_session_updates(&worker).await;
            if !is_same(worker.background_continuations.get(&continuation.task_id), &continuation)
                || !continuation.pending_terminal.get().is_some_and(|pending| Rc::ptr_eq(&pending, &terminal))
            {
                return;
            }
            continuation.pending_terminal.set(None);
            adapter.finish_kimi_background_continuation(&worker, &continuation, &terminal).await;
        });
    }

    pub(super) fn arm_kimi_continuation_fallback(self: &Rc<Self>, worker: &Rc<Worker>, continuation: &Rc<Continuation>) {
        if continuation.fallback_timer.is_set() || self.background_continuation_grace_ms == 0 {
            return;
        }
        let (adapter, worker, owner) = (self.clone(), worker.clone(), continuation.clone());
        continuation.fallback_timer.set(set_timeout(self.background_continuation_grace_ms, move || {
            owner.fallback_timer.clear();
            spawn(async move { adapter.finish_kimi_continuation_after_relay_drain(&worker, &owner).await });
        }));
    }

    async fn finish_kimi_continuation_after_relay_drain(self: &Rc<Self>, worker: &Rc<Worker>, continuation: &Rc<Continuation>) {
        if let Some(relay) = self.hook_relay_runtime.get() {
            let drained = with_timeout(HOOK_RELAY_DRAIN_TIMEOUT_MS, "Kimi Hook relay drain timed out", relay.drain_accepted_events()).await;
            log_failure(drained);
        }
        if !worker.background_continuations.has(&continuation.task_id) {
            return;
        }
        if worker.pending_turn.is_some() {
            self.arm_kimi_continuation_fallback(worker, continuation);
            return;
        }
        let settled = || HookTerminal::of(continuation.status.is("failed"));
        if let Some(active) = worker.active_hook_turn.get() {
            if active.reviews() != Some(&continuation.task_id) {
                self.arm_kimi_continuation_fallback(worker, continuation);
                return;
            }
            // The native store can commit progress while this review is still open.
            // Reuse this continuation's existing wire check to surface those writes.
            self.publish_kimi_continuation_plans(worker, continuation, true);
            if self.has_internal_stage_for_continuation(worker, &continuation.task_id) {
                self.arm_kimi_continuation_fallback(worker, continuation);
                return;
            }

            let review_session_id = continuation.session_id.get().or_else(|| worker.session_id());
            let review_turn_id = continuation.review_turn_id.get().or_else(|| continuation.active_turn_id.get());
            let Some(recovered_review) = self.recovered_review(review_session_id, continuation, review_turn_id).await else {
                // The review may be in a long silent tool call. Keep waiting until the
                // wire itself records turn.ended; elapsed time alone is not terminal.
                self.arm_kimi_continuation_fallback(worker, continuation);
                return;
            };
            if trim(&continuation.assistant_text.borrow()).is_empty() && !trim(&recovered_review).is_empty() {
                continuation.assistant_text.replace(recovered_review);
            }
            self.finish_kimi_background_continuation(worker, continuation, &settled()).await;
            return;
        }
        let terminal = self.take_pending_kimi_hook_terminal(worker, None).unwrap_or_else(settled);
        self.finish_kimi_background_continuation(worker, continuation, &terminal).await;
    }

    /// The text of the review as Kimi's own record has it, once that turn ended.
    async fn recovered_review(&self, session_id: Option<String>, continuation: &Continuation, turn_id: Option<String>) -> Option<String> {
        let session_id = session_id.filter(|id| !id.is_empty())?;
        let turn_id = turn_id.filter(|id| !id.is_empty())?;
        (self.read_task_review_text)(self.engine_home_path.clone(), session_id, continuation.task_id.clone(), turn_id).await.ok().flatten()
    }

    /// Shows the checklist changes a review made, in the turn that owns the list.
    fn publish_kimi_continuation_plans(self: &Rc<Self>, worker: &Rc<Worker>, continuation: &Rc<Continuation>, active_review: bool) {
        let Some(owner) = worker.foreground_plan_owner.get() else { return };
        let Some(session_id) = worker.session_id().filter(|id| !id.is_empty()) else { return };
        let Some(review_id) = continuation.review_turn_id.get() else { return };
        let order = Some(&review_id).filter(|id| re!(r"^\d+$").test(id)).and_then(|id| id.parse::<i64>().ok());
        let Some(order) = order.filter(|order| (1..=9_007_199_254_740_991).contains(order)) else { return };
        if continuation.session_id.get().is_some_and(|id| !id.is_empty() && id != session_id) {
            return;
        }
        let retry = (!active_review).then(AbortController::new);
        if retry.is_some() && owner.plan_retries.has(&review_id) {
            return;
        }
        let still_owned = {
            let (worker, continuation, owner, retry) = (worker.clone(), continuation.clone(), owner.clone(), retry.clone());
            let (session_id, review_id) = (session_id.clone(), review_id.clone());
            move || {
                let reviewing = || {
                    let active = worker.active_hook_turn.get();
                    active.is_some_and(|active| {
                        active.turn_id.get() == review_id
                            && active.continuation_task_id.as_ref() == Some(&continuation.task_id)
                            && !active.terminal_observed.get()
                    }) && is_same(worker.background_continuations.get(&continuation.task_id), &continuation)
                };
                !worker.removed.get()
                    && worker.session_id().as_ref() == Some(&session_id)
                    && worker.foreground_plan_owner.get().is_some_and(|current| Rc::ptr_eq(&current, &owner))
                    && !owner.abort_signal.as_ref().is_some_and(AbortSignal::is_aborted)
                    && !retry.as_ref().is_some_and(|retry| retry.signal().is_aborted())
                    && order >= owner.published_plan.get().map_or(0, |(review, _)| review)
                    && (!active_review || reviewing())
            }
        };
        if !still_owned() {
            return;
        }
        if let Some(retry) = &retry {
            owner.plan_retries.set(&review_id, PlanRetry { task_id: continuation.task_id.clone(), controller: retry.clone() });
        }
        let (adapter, task_id) = (self.clone(), continuation.task_id.clone());
        spawn(async move {
            let delays: &[u64] = if active_review { &[0] } else { &KIMI_PLAN_RETRY_DELAYS_MS };
            'read: for ms in delays {
                if !still_owned() {
                    break;
                }
                if *ms > 0 {
                    let Some(retrying) = retry.as_ref().map(|retry| retry.signal()) else { break };
                    tokio::select! {
                        biased;
                        _ = retrying.cancelled() => break,
                        () = sleep(*ms) => {}
                    }
                }
                if !still_owned() {
                    break;
                }
                let wire_paths = list_kimi_session_wire_paths(adapter.engine_home_path.as_deref(), &session_id).await;
                if !still_owned() {
                    break;
                }
                let Ok(observed) = owner.reader.read(&wire_paths, &review_id, &task_id, active_review).await else { break };
                for (index, todos) in observed.snapshots.into_iter().enumerate() {
                    if !still_owned() {
                        break 'read;
                    }
                    if owner.published_plan.get().is_some_and(|(review, snapshots)| review == order && index < snapshots) {
                        continue;
                    }
                    // The periodic read and terminal read can overlap. Claim each
                    // committed snapshot before awaiting delivery.
                    owner.published_plan.set(Some((order, index + 1)));
                    let event = EngineStreamEvent::PlanUpdate { todos, continuation: true, session_id: Some(session_id.clone()) };
                    let _ = (owner.on_engine_event)(event).await;
                }
                if observed.state != PlanReadState::Pending {
                    break;
                }
            }
            if retry.is_some() {
                owner.plan_retries.delete(&review_id);
            }
        });
    }

    pub(super) async fn finish_kimi_background_continuation(self: &Rc<Self>, worker: &Rc<Worker>, continuation: &Rc<Continuation>, terminal: &HookTerminal) {
        let task_id = continuation.task_id.as_str();
        if !is_same(worker.background_continuations.get(task_id), continuation) {
            return;
        }
        continuation.fallback_timer.clear();
        continuation.terminal_timer.clear();
        continuation.pending_terminal.set(None);
        continuation.approval_abort.abort();
        worker.background_continuations.delete(task_id);
        if let Some(work) = continuation.work.get() {
            let status = if terminal.safety_expiry { "unknown" } else { terminal.work_status() };
            self.finish_kimi_conversation_work(worker, status, Some(&work.turn_id));
        }
        if worker.active_hook_turn.get().is_some_and(|active| active.continuation_task_id.as_deref() == Some(task_id)) {
            worker.active_hook_turn.set(None);
        }
        self.resolve_background_continuation_waiters(worker);

        let source_task = worker.background_tasks.get(task_id);
        if let Some(task) = &source_task {
            task.notification_timer.clear();
        }
        worker.background_tasks.delete(task_id);

        let workflow_id = continuation.workflow_id.get();
        let intermediate = worker.background_tasks.any(|task| task.workflow_id.get() == workflow_id)
            || worker.background_continuations.any(|candidate| candidate.workflow_id.get() == workflow_id);
        // The underlying task's own completion survives a failed or timed-out
        // REVIEW turn: the result was already captured (continuation.rawText), so
        // a lost Stop hook or the safety timeout degrades to "deliver what we
        // have, with a note" — never to "failed" with the real output dropped.
        let failed = continuation.status.is("failed") || terminal.failed && !(terminal.safety_expiry && continuation.status.is("completed"));
        let final_status = if failed { "failed" } else { "completed" };
        let streamed_assistant_text = trim(&continuation.assistant_text.borrow()).to_owned();
        let mut captured_text = filled(continuation.raw_text.get()).unwrap_or_default();
        let command = source_task.as_ref().is_some_and(|task| task.kind.is("process")) || task_id.starts_with("bash-");
        let session_id = task_session(worker, source_task.as_ref(), Some(continuation));
        let task_handler = || source_task.as_ref().and_then(|task| task.on_engine_event.get());
        let handler = continuation.on_engine_event.get().or_else(task_handler).or_else(|| worker.on_engine_event.get());
        let task_approval = || source_task.as_ref().and_then(|task| task.on_approval_request.get());
        let summary = continuation.summary.get().or_else(|| source_task.as_ref().and_then(|task| task.description.get()));
        let suppressed = is_suppressed(source_task.as_ref(), Some(continuation));
        let started_in_turn_id = started_in(source_task.as_ref(), Some(continuation));
        self.remember_terminal_background_task(
            worker,
            task_id,
            TerminalTask {
                terminal_at: 0,
                started_in_turn_id,
                workflow_id,
                session_id: session_id.clone(),
                status: Some(final_status.to_owned()),
                summary: summary.clone(),
                on_engine_event: handler.clone(),
                on_approval_request: continuation.on_approval_request.get().or_else(task_approval),
                task_origin_review_started: continuation.task_origin_review_started.get(),
                suppress_user_delivery: suppressed,
            },
        );
        // Stop can arrive before the wire commits the final snapshot. Retry in
        // the background; completing it must never hold report or file delivery.
        let cancelled = continuation.status.is("cancelled") || source_task.as_ref().is_some_and(|task| task.status.is("cancelled"));
        if !terminal.failed && !cancelled {
            self.publish_kimi_continuation_plans(worker, continuation, false);
        }
        let recovered_assistant_text = if continuation.task_origin_review_started.get() {
            self.recovered_review(session_id.clone(), continuation, continuation.review_turn_id.get()).await
        } else {
            None
        };
        let assistant_text = filled(recovered_assistant_text).unwrap_or(streamed_assistant_text);
        let error_text = filled(terminal.error_text.clone());
        if continuation.late_after_fallback && assistant_text.is_empty() && captured_text.is_empty() && error_text.is_none() && terminal.note.is_none() {
            return;
        }
        // Kimi can start the review of a command without ever sending that task's own Notification hook (seen with
        // 2.7.2 when the command ends while another turn runs), and the review can end on a tool call when the next
        // notification takes over. Then nothing was read and nothing was said, while what the command printed is
        // on disk. A person is about to read this notice: give them the end of that output.
        if captured_text.is_empty() && assistant_text.is_empty() && !intermediate && !suppressed && command {
            let output = (self.read_background_task_output)(self.engine_home_path.clone(), session_id.clone(), task_id.to_owned()).await;
            captured_text = kimi_output_tail(output.ok().flatten().as_deref());
        }
        let command_output = command && assistant_text.is_empty() && !captured_text.is_empty();
        let mut parts = Vec::new();
        if terminal.failed {
            parts.extend(Some(captured_text.as_str()).filter(|text| *text != assistant_text));
            parts.push(&assistant_text);
        } else {
            parts.push(if assistant_text.is_empty() { &captured_text } else { &assistant_text });
        }
        parts.extend(error_text.as_deref());
        parts.retain(|part| !part.is_empty());
        let content = parts.join("\n\n");
        // With nothing to show, the App writes the line itself in the reader's language (reason "no_result",
        // next to the task's name). The text is only the name: engine-side English is never put before a person.
        let text = if content.is_empty() {
            summary.clone().unwrap_or_else(|| "Kimi background task".to_owned())
        } else if final_status == "completed" {
            append_saved_artifact_delivery_tags(&content, &worker.workspace_path).await
        } else {
            content.clone()
        };
        let event = TaskNotification {
            scope_id: continuation.work.get().map(|work| work.scope_id.clone()),
            content_kind: command_output.then(|| "command_output".to_owned()),
            text,
            reason: content.is_empty().then(|| "no_result".to_owned()),
            note: terminal.note.map(str::to_owned),
            session_id,
            task_id: Some(task_id.to_owned()),
            status: Some(final_status.to_owned()),
            origin: Some(notification_origin(started_in(source_task.as_ref(), Some(continuation)))),
            summary: summary.filter(|summary| !summary.is_empty()),
            suppress_user_delivery: (intermediate || suppressed).then_some(true),
            ..TaskNotification::default()
        };
        let _ = emit(&handler, EngineStreamEvent::TaskNotification(Box::new(event))).await;
    }
}

/// Reviews Kimi has not started yet.
pub fn unstarted(worker: &Worker) -> Vec<Rc<Continuation>> {
    let waiting = |entry: &Rc<Continuation>| entry.active_turn_id.get().is_none_or(|id| id.is_empty());
    worker.background_continuations.values().into_iter().filter(waiting).collect()
}
