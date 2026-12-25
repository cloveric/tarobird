//! What the hooks of the Kimi CLI say about turns: whose turn runs now, and how
//! it ended.
use std::collections::HashSet;
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, Origin, RunScope, ScopeKind, Scoped, ScopedEvent};
use tb_js::time::now_ms;
use tb_js::timer::set_timeout;
use tb_js::{Res, hash, spawn};

use super::continuations::{notification_origin, unstarted};
use super::parse::parse_kimi_task_turn_prompt;
use super::types::{
    Continuation, ConversationWork, Handler, HookTerminal, HookTurn, IgnoredHookTurn, PendingHookTerminal, PlanOwner, Table, Task, Turn, Worker, emit_later,
};
use super::wire::{ForegroundReceipt, kimi_prompt_matches, read_kimi_turn_end_from_wire, read_kimi_turn_id_for_prompt_from_wire};
use super::{Adapter, KIMI_NATIVE_AUTONOMOUS_ORIGINS, PENDING_HOOK_TERMINAL_TTL_MS};
use crate::kimi_hook_relay::{KimiHook, KimiHookEvent};
use crate::kimi_plan_wire::KimiContinuationPlanReader;

/// The fields of a `TurnStarted` hook.
struct TurnStarted<'a> {
    session_id: &'a str,
    turn_id: &'a str,
    origin_kind: &'a str,
    origin_name: Option<&'a str>,
    origin_task_id: Option<&'a str>,
    prompt: Option<&'a str>,
}

impl HookTerminal {
    /// How the conversation work of the turn ended.
    pub fn work_status(&self) -> &'static str {
        if self.note == Some("review_interrupted") {
            "stopped"
        } else if self.failed {
            "error"
        } else {
            "done"
        }
    }
}

fn emit_kimi_conversation_work(work: &ConversationWork, status: &str) {
    emit_later(
        &work.handler,
        EngineStreamEvent::Scoped(Box::new(Scoped {
            scope: RunScope { id: work.scope_id.clone(), kind: ScopeKind::Background, parent_id: None, parent_call_id: None, label: None },
            root_scope: None,
            origin: work.origin,
            event: ScopedEvent::ScopeStatus { status: status.to_owned(), text: None },
            task_id: None,
            detached: true,
            conversation_work: true,
        })),
    );
}

fn same<T>(a: Option<Rc<T>>, b: &Rc<T>) -> bool {
    a.is_some_and(|a| Rc::ptr_eq(&a, b))
}

impl Adapter {
    pub(super) fn find_worker_for_hook(&self, session_id: &str) -> Option<Rc<Worker>> {
        let serves = |worker: &Rc<Worker>| !worker.removed.get() && worker.current_session_id.is(session_id);
        self.workers.get(session_id).filter(serves).or_else(|| self.workers.values().into_iter().find(serves))
    }

    fn start_kimi_conversation_work(&self, worker: &Worker, turn_id: &str, handler: Handler, origin: Origin) -> Option<Rc<ConversationWork>> {
        let previous = worker.conversation_work.get();
        if previous.as_ref().is_some_and(|previous| previous.turn_id == turn_id) {
            return previous;
        }
        handler.as_ref()?;
        let work = Rc::new(ConversationWork { turn_id: turn_id.to_owned(), scope_id: hash::uuid(), handler, origin });
        worker.conversation_work.set(Some(work.clone()));
        emit_kimi_conversation_work(&work, "running");
        if let Some(previous) = previous {
            emit_kimi_conversation_work(&previous, "done");
        }
        Some(work)
    }

    /// `status` is `done`, `error`, `stopped` or `unknown`.
    pub(super) fn finish_kimi_conversation_work(&self, worker: &Worker, status: &str, turn_id: Option<&str>) {
        let Some(work) = worker.conversation_work.get().filter(|work| turn_id.is_none_or(|turn_id| work.turn_id == turn_id)) else { return };
        worker.conversation_work.set(None);
        emit_kimi_conversation_work(&work, status);
    }

    fn active_review(&self, worker: &Worker) -> Option<Rc<Continuation>> {
        let active = worker.active_hook_turn.get()?;
        worker.background_continuations.get(active.continuation_task_id.as_deref()?)
    }

    async fn handle_kimi_turn_started(self: &Rc<Self>, worker: &Rc<Worker>, event: TurnStarted<'_>) {
        let pending = worker.pending_turn.get();
        if let Some(queued_turn) = self.queued_kimi_turn_open(worker).filter(|queued| !queued.kimi_turn_id.is(event.turn_id)) {
            // While more input is queued Kimi runs no Stop hook; the next turn's
            // start is the end of the queued prompt's turn.
            self.end_queued_kimi_turn(&queued_turn, HookTerminal::COMPLETED);
        }
        if KIMI_NATIVE_AUTONOMOUS_ORIGINS.contains(&event.origin_kind) {
            let now = now_ms();
            self.start_kimi_conversation_work(worker, event.turn_id, worker.on_engine_event.get(), Origin::Unattributed);
            let previous = self.active_review(worker);
            worker.active_hook_turn.set(None);
            worker.ignored_hook_turn.set(Some(Rc::new(IgnoredHookTurn {
                turn_id: event.turn_id.to_owned(),
                started_at: now,
                ended_at: None.into(),
                native_autonomous: true,
            })));
            self.arm_kimi_turn_watch(worker, self.hook_terminal_grace_ms);
            if let Some(previous) = previous {
                self.finish_kimi_background_continuation(worker, &previous, &HookTerminal::COMPLETED).await;
            }
            if let Some(terminal) = self.take_pending_kimi_hook_terminal(worker, Some(event.turn_id)) {
                self.handle_kimi_hook_terminal(worker, terminal, Some(event.turn_id)).await;
            }
            return;
        }
        if event.origin_kind != "task" {
            self.handle_foreground_turn_started(worker, pending, event).await;
            return;
        }

        let (prompt_task_id, prompt_status) = parse_kimi_task_turn_prompt(event.prompt);
        let filled = |id: Option<&str>| id.filter(|id| !id.is_empty()).map(str::to_owned);
        let explicit_task_ids = [filled(prompt_task_id.as_deref()), filled(event.origin_task_id), filled(event.origin_name)];
        let unmatched_continuations = unstarted(worker);
        let matched_origin_name = filled(event.origin_name).filter(|name| worker.background_tasks.has(name) || worker.background_continuations.has(name));
        let named = filled(prompt_task_id.as_deref()).or_else(|| filled(event.origin_task_id)).or(matched_origin_name);
        let recovered_task_id = if named.is_some() {
            None
        } else {
            let mut wire_candidate_ids = worker.background_tasks.keys();
            wire_candidate_ids.extend(worker.background_continuations.keys());
            wire_candidate_ids.extend(worker.terminal_background_tasks.keys());
            let mut seen = HashSet::new();
            wire_candidate_ids.retain(|id| seen.insert(id.clone()));
            (self.resolve_task_origin)(self.engine_home_path.clone(), event.session_id.to_owned(), wire_candidate_ids).await.ok().flatten()
        };
        if worker.removed.get() {
            return;
        }
        let known_tasks = worker.background_tasks.values().into_iter();
        let mut unmatched_tasks = known_tasks.filter(|entry| !worker.background_continuations.has(&entry.task_id));
        let task_id = named
            .or(recovered_task_id)
            .or_else(|| match unmatched_continuations.as_slice() {
                [only] => Some(only.task_id.clone()),
                _ => None,
            })
            .or_else(|| unmatched_tasks.next().filter(|_| unmatched_tasks.next().is_none()).map(|task| task.task_id.clone()))
            .unwrap_or_else(|| format!("kimi-task-turn-{}", event.turn_id));
        let now = now_ms();
        let mut resurrection_probe: Vec<String> = explicit_task_ids.into_iter().flatten().collect();
        resurrection_probe.push(task_id.clone());
        let late_terminal = resurrection_probe
            .into_iter()
            .filter_map(|id| self.get_terminal_background_task(worker, &id, now).map(|terminal| (id, terminal)))
            .find(|(id, _)| !worker.background_continuations.has(id));
        // Handler and launch turn of whichever record knows this task.
        let known_review = worker.background_continuations.get(&task_id).map(|entry| (entry.on_engine_event.get(), entry.started_in_turn_id.get()));
        let known_task = || worker.background_tasks.get(&task_id).map(|entry| (entry.on_engine_event.get(), entry.started_in_turn_id.get()));
        let known_end = || late_terminal.as_ref().map(|(_, entry)| (entry.on_engine_event.clone(), entry.started_in_turn_id));
        let (source_handler, source_turn) = known_review.or_else(known_task).or_else(known_end).unwrap_or_default();
        let work =
            self.start_kimi_conversation_work(worker, event.turn_id, source_handler.or_else(|| worker.on_engine_event.get()), notification_origin(source_turn));
        if let Some((late_id, mut terminal)) = late_terminal {
            let active = worker.active_hook_turn.get();
            let other_review = active.as_ref().and_then(|active| active.reviews()).is_some_and(|id| !id.is_empty() && id != late_id);
            if terminal.status.as_deref() == Some("cancelled") || terminal.task_origin_review_started || other_review {
                self.mark_ignored_kimi_hook_turn(worker, event.turn_id, now, false);
                return;
            }

            // The raw Notification fallback may have already been delivered, but a
            // later synthetic review still owns its ACP text. Restore only the
            // continuation route (not the completed task entry), so the final review
            // is delivered as a follow-up without emitting another start event.
            terminal.task_origin_review_started = true;
            terminal.terminal_at = now;
            worker.terminal_background_tasks.set(&late_id, terminal.clone());
            let continuation = Rc::new(Continuation::new(&late_id, terminal.workflow_id, now, true));
            continuation.session_id.set(Some(event.session_id.to_owned()));
            continuation.status.set(prompt_status.or(terminal.status));
            continuation.summary.set(terminal.summary);
            continuation.on_engine_event.set(terminal.on_engine_event.or_else(|| worker.on_engine_event.get()));
            continuation.on_approval_request.set(terminal.on_approval_request);
            continuation.active_turn_id.set(Some(event.turn_id.to_owned()));
            continuation.review_turn_id.set(Some(event.turn_id.to_owned()));
            continuation.task_origin_review_started.set(true);
            continuation.work.set(work);
            continuation.started_in_turn_id.set(terminal.started_in_turn_id);
            continuation.suppress_user_delivery.set(terminal.suppress_user_delivery);
            self.follow_kimi_review(worker, &continuation, event.turn_id, event.origin_kind);
            return;
        }

        let existing_continuation = worker.background_continuations.get(&task_id);
        if let Some(active) = worker.active_hook_turn.get().filter(|active| active.is_task()) {
            let previous = self.active_review(worker);
            let same_task = active.continuation_task_id.as_ref() == Some(&task_id);
            if active.turn_id.get() == event.turn_id || previous.is_some() && same_task {
                if let Some(previous) = previous {
                    previous.last_seen_at.set(now);
                    previous.active_turn_id.set(Some(event.turn_id.to_owned()));
                    previous.review_turn_id.set(Some(event.turn_id.to_owned()));
                    previous.work.set(work);
                    active.turn_id.set(event.turn_id.to_owned());
                    self.arm_kimi_continuation_fallback(worker, &previous);
                }
                return;
            }
            if let Some(previous) = previous {
                self.finish_kimi_background_continuation(worker, &previous, &HookTerminal::COMPLETED).await;
            }
        }
        let source_task = worker.background_tasks.get(&task_id).unwrap_or_else(|| {
            let task = Task::new(&task_id, task_id.clone(), now_ms());
            task.on_engine_event.set(worker.on_engine_event.get());
            Rc::new(task)
        });
        source_task.session_id.fill(Some(event.session_id.to_owned()));
        source_task.status.update(prompt_status.clone());
        source_task.last_seen_at.set(now_ms());
        source_task.on_engine_event.fill(worker.on_engine_event.get());
        worker.background_tasks.set(&task_id, source_task.clone());
        self.emit_background_task_started(worker, &source_task);
        self.promote_nested_main_task_review(&source_task, existing_continuation.as_ref()).await;

        let continuation = existing_continuation
            .or_else(|| worker.background_continuations.get(&task_id))
            .unwrap_or_else(|| Rc::new(Continuation::new(&task_id, source_task.workflow_id.get(), now_ms(), false)));
        self.adopt_kimi_workflow(worker, &continuation.workflow_id.get(), &source_task.workflow_id.get());
        continuation.workflow_id.set(source_task.workflow_id.get());
        continuation.session_id.fill(Some(event.session_id.to_owned()));
        continuation.status.fill(prompt_status);
        continuation.summary.fill(source_task.description.get());
        continuation.last_seen_at.set(now_ms());
        continuation.on_engine_event.fill(source_task.on_engine_event.get().or_else(|| worker.on_engine_event.get()));
        continuation.on_approval_request.fill(source_task.on_approval_request.get());
        continuation.started_in_turn_id.set(continuation.started_in_turn_id.get().or(source_task.started_in_turn_id.get()));
        continuation.active_turn_id.set(Some(event.turn_id.to_owned()));
        continuation.review_turn_id.set(Some(event.turn_id.to_owned()));
        continuation.task_origin_review_started.set(true);
        continuation.work.set(work);
        continuation.suppress_user_delivery.set(continuation.suppress_user_delivery.get() || source_task.suppress_user_delivery.get());
        continuation.fallback_timer.clear();
        if worker.removed.get() {
            return;
        }
        self.follow_kimi_review(worker, &continuation, event.turn_id, event.origin_kind);
    }

    /// Routes the updates of the review turn that just started to its task.
    fn follow_kimi_review(self: &Rc<Self>, worker: &Rc<Worker>, continuation: &Rc<Continuation>, turn_id: &str, origin_kind: &str) {
        worker.background_continuations.set(&continuation.task_id, continuation.clone());
        self.clear_ignored_kimi_hook_turn(worker, "done");
        worker.active_hook_turn.set(Some(HookTurn::new(turn_id, origin_kind, Some(&continuation.task_id))));
        worker.keep_tools_of_turn(turn_id);
        match self.take_pending_kimi_hook_terminal(worker, Some(turn_id)) {
            Some(terminal) => self.schedule_kimi_continuation_finish(worker, continuation, terminal),
            None => self.arm_kimi_continuation_fallback(worker, continuation),
        }
    }

    /// A turn that neither a task nor Kimi's own schedule started.
    async fn handle_foreground_turn_started(self: &Rc<Self>, worker: &Rc<Worker>, pending: Option<Rc<Turn>>, event: TurnStarted<'_>) {
        // Kimi runs its queue in order: the first turn with an abandoned prompt's
        // text is that prompt's, even when a waiting message has the same text.
        let abandoned = worker.abandoned_queued_prompts.borrow().iter().position(|text| kimi_prompt_matches(event.prompt, text));
        if let Some(index) = abandoned {
            worker.abandoned_queued_prompts.borrow_mut().remove(index);
        }
        let own_turn =
            pending.filter(|pending| abandoned.is_none() && pending.kimi_turn_id.is_none() && kimi_prompt_matches(event.prompt, &pending.prompt_text));
        let after_autonomous_turn = worker.ignored_hook_turn.get().is_some_and(|ignored| ignored.native_autonomous);
        self.finish_kimi_conversation_work(worker, "done", None);
        self.clear_ignored_kimi_hook_turn(worker, "done");
        if worker.active_hook_turn.get().is_some_and(|active| active.is_task())
            && let Some(previous) = self.active_review(worker)
        {
            self.finish_kimi_background_continuation(worker, &previous, &HookTerminal::COMPLETED).await;
        }
        let terminal_already_arrived = self.take_pending_kimi_hook_terminal(worker, Some(event.turn_id)).is_some();
        worker.active_hook_turn.set((!terminal_already_arrived).then(|| HookTurn::new(event.turn_id, event.origin_kind, None)));
        if let Some(pending) = own_turn {
            pending.kimi_turn_id.set(Some(event.turn_id.to_owned()));
            if event.origin_kind == "user" {
                if let Some(scope) = pending.foreground_scope.get().filter(|scope| scope.receipt.borrow().is_none()) {
                    let at = if after_autonomous_turn { now_ms() } else { scope.sent_at };
                    scope.receipt.replace(Some(ForegroundReceipt { turn_id: event.turn_id.to_owned(), at: at as f64 }));
                }
                worker.foreground_plan_owner.set(pending.on_engine_event.clone().map(|on_engine_event| {
                    Rc::new(PlanOwner {
                        reader: KimiContinuationPlanReader::new(event.turn_id),
                        on_engine_event,
                        abort_signal: pending.abort_signal.clone(),
                        plan_retries: Table::default(),
                        published_plan: None.into(),
                    })
                }));
            }
            pending.kimi_turn_changed.notify_waiters();
        }
        worker.keep_tools_of_turn(event.turn_id);
    }

    pub(super) fn take_pending_kimi_hook_terminal(&self, worker: &Worker, turn_id: Option<&str>) -> Option<HookTerminal> {
        let pending = worker.pending_hook_terminal.get()?;
        if now_ms() - pending.received_at > PENDING_HOOK_TERMINAL_TTL_MS {
            worker.pending_hook_terminal.set(None);
            return None;
        }
        if pending.turn_id.is_some() && pending.turn_id.as_deref() != turn_id {
            return None;
        }
        worker.pending_hook_terminal.set(None);
        Some(pending.terminal)
    }

    pub(super) fn prune_ignored_kimi_hook_terminals(&self, worker: &Worker, now: i64) {
        let mut starts = worker.ignored_hook_terminal_starts.borrow_mut();
        while starts.front().is_some_and(|start| now - start > PENDING_HOOK_TERMINAL_TTL_MS) {
            starts.pop_front();
        }
    }

    pub(super) fn mark_ignored_kimi_hook_turn(self: &Rc<Self>, worker: &Rc<Worker>, turn_id: &str, now: i64, terminal_observed: bool) {
        self.prune_ignored_kimi_hook_terminals(worker, now);
        // An already handled terminal must not leave a second expectation that
        // would consume the next live turn's Stop, including an internal stage.
        // Stop/StopFailure can also arrive before TurnStarted. If one is already
        // buffered, it belongs to this ignored tombstoned turn and must not be
        // inherited by the next live continuation. Either way this turn is over.
        let over = terminal_observed || self.take_pending_kimi_hook_terminal(worker, Some(turn_id)).is_some();
        let ignored = IgnoredHookTurn { turn_id: turn_id.to_owned(), started_at: now, ended_at: over.then_some(now).into(), native_autonomous: false };
        if over {
            self.finish_kimi_conversation_work(worker, "done", Some(turn_id));
            worker.ignored_hook_turn.set(Some(Rc::new(ignored)));
            self.resolve_background_continuation_waiters(worker);
            return;
        }
        worker.ignored_hook_turn.set(Some(Rc::new(ignored)));
        worker.ignored_hook_terminal_starts.borrow_mut().push_back(now);
        // A prompt_only turn ends at once without any Stop hook; only the wire
        // records it, so check soon instead of after the full fallback grace.
        self.arm_kimi_turn_watch(worker, self.hook_terminal_grace_ms);
    }

    fn clear_ignored_kimi_hook_turn(&self, worker: &Worker, status: &str) {
        if let Some(ignored) = worker.ignored_hook_turn.get() {
            self.finish_kimi_conversation_work(worker, status, Some(&ignored.turn_id));
        }
        worker.ignored_hook_turn.set(None);
        self.resolve_background_continuation_waiters(worker);
    }

    fn consume_ignored_kimi_hook_terminal(&self, worker: &Worker, status: &str) -> bool {
        self.prune_ignored_kimi_hook_terminals(worker, now_ms());
        if worker.ignored_hook_terminal_starts.borrow_mut().pop_front().is_none() {
            return false;
        }
        if worker.ignored_hook_terminal_starts.borrow().is_empty() {
            self.clear_ignored_kimi_hook_turn(worker, status);
        }
        true
    }

    /// The ignored turn still owns ACP updates: it runs, or ended moments ago.
    pub(super) fn is_ignored_kimi_hook_turn_active(&self, worker: &Worker, now: i64) -> bool {
        let Some(ignored) = worker.ignored_hook_turn.get() else { return false };
        // A running turn ends with its own terminal hook, the next TurnStarted or
        // its wire record, not after a fixed few seconds; the bound covers lost hooks.
        let expired = match ignored.ended_at.get() {
            Some(ended_at) => now - ended_at > PENDING_HOOK_TERMINAL_TTL_MS,
            None => now - ignored.started_at > self.task_turn_hold_safety_ms,
        };
        if expired {
            self.clear_ignored_kimi_hook_turn(worker, "unknown");
        }
        !expired
    }

    pub(super) fn is_ignored_kimi_hook_turn_running(&self, worker: &Worker, now: i64) -> bool {
        self.is_ignored_kimi_hook_turn_active(worker, now) && worker.ignored_hook_turn.get().is_some_and(|ignored| ignored.ended_at.get().is_none())
    }

    pub(super) async fn refresh_ignored_kimi_hook_turn_from_wire(&self, worker: &Rc<Worker>) {
        let (Some(ignored), Some(session_id)) = (worker.ignored_hook_turn.get(), worker.session_id()) else { return };
        if !self.is_ignored_kimi_hook_turn_running(worker, now_ms()) {
            return;
        }
        let Some(reason) = read_kimi_turn_end_from_wire(self.engine_home_path.as_deref(), &session_id, &ignored.turn_id).await else { return };
        if !same(worker.ignored_hook_turn.get(), &ignored) || worker.removed.get() {
            return;
        }
        let status = match reason.as_deref() {
            Some("interrupted" | "cancelled") => "stopped",
            None | Some("" | "completed") => "done",
            Some(_) => "error",
        };
        if ignored.native_autonomous {
            self.end_native_autonomous_turn(worker, &ignored, status, &ignored.turn_id);
        } else {
            self.clear_ignored_kimi_hook_turn(worker, status);
        }
    }

    fn end_native_autonomous_turn(&self, worker: &Worker, ignored: &IgnoredHookTurn, status: &str, turn_id: &str) {
        self.finish_kimi_conversation_work(worker, status, Some(turn_id));
        ignored.ended_at.set(Some(now_ms()));
        self.resolve_background_continuation_waiters(worker);
    }

    /// A queued prompt's started turn that has not been seen to end yet.
    fn queued_kimi_turn_open(&self, worker: &Worker) -> Option<Rc<Turn>> {
        worker.pending_turn.get().filter(|pending| pending.awaiting_queued_turn.get() && pending.kimi_turn_id.is_some() && pending.kimi_turn_terminal.is_none())
    }

    /// A queued prompt with a real prompt id whose turn has not been seen to start yet.
    fn queued_kimi_prompt_unstarted(&self, worker: &Worker) -> Option<Rc<Turn>> {
        worker.pending_turn.get().filter(|pending| {
            pending.awaiting_queued_turn.get() && pending.kimi_turn_id.is_none() && pending.queued_prompt_id.is_some() && !pending.queued_prompt_id.is("queued")
        })
    }

    pub(super) fn end_queued_kimi_turn(&self, pending: &Turn, terminal: HookTerminal) {
        if pending.kimi_turn_terminal.is_some() {
            return;
        }
        pending.kimi_turn_terminal.set(Some(terminal));
        pending.kimi_turn_changed.notify_waiters();
    }

    /// Poll the wire for Kimi-owned turns that can end without any hook.
    pub(super) fn arm_kimi_turn_watch(self: &Rc<Self>, worker: &Rc<Worker>, delay_ms: u64) {
        if worker.kimi_turn_watch_timer.is_set() || worker.removed.get() || self.background_continuation_grace_ms == 0 {
            return;
        }
        let (adapter, watched) = (self.clone(), worker.clone());
        worker.kimi_turn_watch_timer.set(set_timeout(delay_ms, move || {
            watched.kimi_turn_watch_timer.clear();
            spawn(async move { adapter.check_kimi_turn_watch(&watched).await });
        }));
    }

    async fn check_kimi_turn_watch(self: &Rc<Self>, worker: &Rc<Worker>) {
        if worker.removed.get() {
            return;
        }
        self.refresh_ignored_kimi_hook_turn_from_wire(worker).await;
        let session_id = worker.session_id();
        let engine_home = self.engine_home_path.as_deref();
        // A lost or unmatched TurnStarted hook must not leave the queued prompt
        // waiting: Kimi's own record names the turn that runs this prompt id.
        if let (Some(unstarted), Some(session_id)) = (self.queued_kimi_prompt_unstarted(worker), &session_id) {
            let prompt_id = unstarted.queued_prompt_id.get().unwrap_or_default();
            let turn_id = read_kimi_turn_id_for_prompt_from_wire(engine_home, session_id, &prompt_id).await;
            if turn_id.is_some() && same(self.queued_kimi_prompt_unstarted(worker), &unstarted) {
                unstarted.kimi_turn_id.set(turn_id);
                unstarted.kimi_turn_changed.notify_waiters();
            }
        }
        if let (Some(pending), Some(session_id)) = (self.queued_kimi_turn_open(worker), &session_id) {
            let turn_id = pending.kimi_turn_id.get().unwrap_or_default();
            if let Some(reason) = read_kimi_turn_end_from_wire(engine_home, session_id, &turn_id).await
                && same(self.queued_kimi_turn_open(worker), &pending)
            {
                self.end_queued_kimi_turn(
                    &pending,
                    match reason.as_deref() {
                        None | Some("completed") => HookTerminal::COMPLETED,
                        Some(reason) => HookTerminal { error_text: Some(format!("Kimi ended the queued message's turn: {reason}.")), ..HookTerminal::FAILED },
                    },
                );
            }
        }
        if self.is_ignored_kimi_hook_turn_running(worker, now_ms())
            || self.queued_kimi_turn_open(worker).is_some()
            || self.queued_kimi_prompt_unstarted(worker).is_some()
        {
            self.arm_kimi_turn_watch(worker, self.background_continuation_grace_ms);
        }
    }

    async fn handle_kimi_hook_terminal(self: &Rc<Self>, worker: &Rc<Worker>, terminal: HookTerminal, turn_id: Option<&str>) {
        let active = worker.active_hook_turn.get();
        let ignored = worker.ignored_hook_turn.get();
        let owner_id = active.as_ref().map(|active| active.turn_id.get()).or_else(|| ignored.as_ref().map(|ignored| ignored.turn_id.clone()));
        if let (Some(turn_id), Some(owner_id)) = (turn_id, &owner_id)
            && turn_id != owner_id
        {
            return;
        }
        let status = terminal.work_status();
        if let Some(pending) = worker.pending_turn.get().filter(|pending| {
            pending.prompt_returned.get()
                && pending.kimi_turn_id.is_some()
                && pending.kimi_turn_terminal.is_none()
                && active.as_ref().map(|active| active.turn_id.get()) == pending.kimi_turn_id.get()
        }) {
            // The prompt's own turn ended after its ACP request had already returned.
            worker.active_hook_turn.set(None);
            self.end_queued_kimi_turn(&pending, terminal);
            return;
        }
        if let Some(ignored) = ignored.as_ref().filter(|ignored| ignored.native_autonomous && active.is_none()) {
            match turn_id {
                Some(turn_id) => self.end_native_autonomous_turn(worker, ignored, status, turn_id),
                None => self.refresh_ignored_kimi_hook_turn_from_wire(worker).await,
            }
            return;
        }
        let may_be_ignored = turn_id.is_none_or(|turn_id| ignored.as_ref().is_some_and(|ignored| ignored.turn_id == turn_id));
        if may_be_ignored && self.consume_ignored_kimi_hook_terminal(worker, status) {
            return;
        }
        let Some(active) = active else {
            if self.is_ignored_kimi_hook_turn_running(worker, now_ms()) {
                // No other turn can own this terminal: it ends the running ignored turn.
                worker.ignored_hook_terminal_starts.borrow_mut().clear();
                self.clear_ignored_kimi_hook_turn(worker, status);
                return;
            }
            let turn_id = turn_id.map(str::to_owned);
            worker.pending_hook_terminal.set(Some(PendingHookTerminal { turn_id, terminal, received_at: now_ms() }));
            return;
        };
        active.terminal_observed.set(true);
        let Some(task_id) = active.reviews() else {
            worker.active_hook_turn.set(None);
            return;
        };
        let Some(continuation) = worker.background_continuations.get(task_id) else {
            worker.active_hook_turn.set(None);
            return;
        };
        if !terminal.failed && self.has_internal_stage_for_continuation(worker, &continuation.task_id) {
            continuation.last_seen_at.set(now_ms());
            continuation.active_turn_id.set(Some(active.turn_id.get()));
            self.arm_kimi_continuation_fallback(worker, &continuation);
            return;
        }
        self.schedule_kimi_continuation_finish(worker, &continuation, terminal);
    }

    /// `PreCompact` and `PostCompact`
    fn handle_kimi_compaction(&self, worker: &Rc<Worker>, session_id: String, turn_id: Option<&str>, starts: bool) {
        // Hooks include an exact native session. Without a live foreground owner
        // (or during a task-origin continuation), never update a newer request.
        let Some(pending) = worker.pending_turn.get() else { return };
        let active = worker.active_hook_turn.get();
        if active.as_ref().is_some_and(|active| active.is_task())
            || self.is_ignored_kimi_hook_turn_active(worker, now_ms())
            || turn_id.is_some_and(|turn_id| active.as_ref().is_none_or(|active| active.turn_id.get() != turn_id))
        {
            return;
        }
        let known = pending.compaction_id.get();
        let (id, status) = match (starts, known) {
            (true, None) => (hash::uuid(), "started"),
            (false, Some(id)) => (id, "completed"),
            _ => return,
        };
        pending.compaction_id.set(starts.then(|| id.clone()));
        pending.queue_event(EngineStreamEvent::ContextCompaction {
            id,
            status: status.to_owned(),
            checkpoint: None,
            duration_ms: None,
            session_id: Some(session_id),
        });
    }

    pub(super) async fn handle_kimi_hook_event(self: &Rc<Self>, event: KimiHookEvent) -> Res {
        let Some(worker) = self.find_worker_for_hook(&event.session_id) else { return Ok(()) };
        let worker = &worker;
        self.mark_activity(worker);
        match &event.hook {
            KimiHook::PreCompact { turn_id } => self.handle_kimi_compaction(worker, event.session_id, turn_id.as_deref(), true),
            KimiHook::PostCompact { turn_id } => self.handle_kimi_compaction(worker, event.session_id, turn_id.as_deref(), false),
            KimiHook::TurnStarted { turn_id, origin_kind, origin_name, origin_task_id, prompt } => {
                let started = TurnStarted {
                    session_id: &event.session_id,
                    turn_id,
                    origin_kind,
                    origin_name: origin_name.as_deref(),
                    origin_task_id: origin_task_id.as_deref(),
                    prompt: prompt.as_deref(),
                };
                self.handle_kimi_turn_started(worker, started).await;
            }
            KimiHook::Stop { turn_id, .. } => self.handle_kimi_hook_terminal(worker, HookTerminal::COMPLETED, turn_id.as_deref()).await,
            KimiHook::UserPromptQueued { prompt_id, prompt, .. } => {
                // Kimi 2.7 queues a prompt that arrives during its own turn and answers
                // the ACP request at once; this receipt keeps the foreground turn open.
                if let Some(pending) = worker.pending_turn.get()
                    && pending.queued_prompt_id.is_none()
                    && kimi_prompt_matches(prompt.as_deref(), &pending.prompt_text)
                {
                    pending.queued_prompt_id.set(Some(prompt_id.clone().unwrap_or_else(|| "queued".to_owned())));
                    pending.kimi_turn_changed.notify_waiters();
                }
            }
            KimiHook::StopFailure { turn_id, error_type, error_message } => {
                let error_text = error_message.clone().or_else(|| error_type.clone());
                let note = error_text.is_none().then_some("review_failed");
                self.handle_kimi_hook_terminal(worker, HookTerminal { error_text, note, ..HookTerminal::FAILED }, turn_id.as_deref()).await;
            }
            KimiHook::Interrupt { turn_id, reason } => {
                let retry = worker.foreground_plan_owner.get().and_then(|owner| owner.plan_retries.get(turn_id.as_deref()?));
                if let Some(retry) = retry {
                    retry.controller.abort();
                    if worker.active_hook_turn.get().map(|active| active.turn_id.get()) != *turn_id {
                        return Ok(());
                    }
                }
                let terminal = HookTerminal { note: Some("review_interrupted"), error_text: reason.clone(), ..HookTerminal::FAILED };
                self.handle_kimi_hook_terminal(worker, terminal, turn_id.as_deref()).await;
            }
            KimiHook::TaskStarted { .. } => self.handle_kimi_task_started(worker, &event.session_id, &event.hook).await,
            KimiHook::SubagentStop { agent_name, response } => {
                return self.handle_kimi_subagent_stop(worker, agent_name.as_deref(), response.as_deref()).await;
            }
            KimiHook::Notification { .. } => return self.handle_kimi_task_notification(worker, &event.session_id, event.hook.clone()).await,
        }
        Ok(())
    }
}
