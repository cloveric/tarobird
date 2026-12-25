//! Background tasks of a Kimi process: their start, their end, and what the
//! App lists of them.
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, EngineTask, TaskNotification, TaskSnapshot, TaskStatus};
use tb_engine_kit::generated_files::append_saved_artifact_delivery_tags;
use tb_js::json::{json, stringify};
use tb_js::string::{head16, trim};
use tb_js::time::now_ms;
use tb_js::{JsError, Promise, Res, hash, next_turn, re};

use super::continuations::notification_origin;
use super::parse::{
    WaitForTask, parse_kimi_background_task_output, parse_kimi_stopped_task_output, parse_kimi_wait_for_output, task_status_from_notification_type,
};
use super::types::{Approval, Continuation, Handler, HookTerminal, Task, TaskListEntry, TerminalTask, Turn, Worker, emit, emit_later};
use super::{Adapter, DEFAULT_BACKGROUND_TASK_TOMBSTONE_TTL_MS, with_timeout};
use crate::kimi_hook_relay::KimiHook;

const UNNAMED_TASK: &str = "Kimi background task";

/// A task started by a background review inherits that review's route, even during another foreground turn.
pub fn kimi_task_start_turn(pending: Option<&Rc<Turn>>, continuation: Option<&Rc<Continuation>>) -> Option<i64> {
    match continuation {
        Some(continuation) => continuation.started_in_turn_id.get(),
        None => pending.filter(|pending| pending.on_engine_event.is_some() && !pending.awaiting_queued_turn.get()).map(|pending| pending.turn_id),
    }
}

/// `continuation?.onEngineEvent ?? worker.pendingTurn?.onEngineEvent ?? worker.onEngineEvent`
fn work_handler(worker: &Worker, continuation: Option<&Rc<Continuation>>) -> Handler {
    let reviewed = continuation.and_then(|continuation| continuation.on_engine_event.get());
    let foreground = || worker.pending_turn.get().and_then(|pending| pending.on_engine_event.clone());
    reviewed.or_else(foreground).or_else(|| worker.on_engine_event.get())
}

fn work_approval(worker: &Worker, continuation: Option<&Rc<Continuation>>) -> Approval {
    let reviewed = continuation.and_then(|continuation| continuation.on_approval_request.get());
    reviewed.or_else(|| worker.pending_turn.get().and_then(|pending| pending.on_approval_request.clone()))
}

fn notification(event: TaskNotification) -> EngineStreamEvent {
    EngineStreamEvent::TaskNotification(Box::new(event))
}

fn no_result(content: &str) -> Option<String> {
    content.is_empty().then(|| "no_result".to_owned())
}

impl Task {
    fn handler(&self, worker: &Worker) -> Handler {
        self.on_engine_event.get().or_else(|| worker.on_engine_event.get())
    }

    fn name(&self) -> String {
        self.description.get().unwrap_or_else(|| UNNAMED_TASK.to_owned())
    }

    fn session(&self, worker: &Worker) -> Option<String> {
        self.session_id.get().or_else(|| worker.session_id())
    }

    /// The tombstone of a task that ended with `status`.
    fn tombstone(&self, worker: &Worker, session_id: Option<String>, status: &str) -> TerminalTask {
        TerminalTask {
            terminal_at: 0,
            started_in_turn_id: self.started_in_turn_id.get(),
            workflow_id: self.workflow_id.get(),
            session_id,
            status: Some(status.to_owned()),
            summary: self.description.get(),
            on_engine_event: self.handler(worker),
            on_approval_request: self.on_approval_request.get(),
            task_origin_review_started: false,
            suppress_user_delivery: self.suppress_user_delivery.get(),
        }
    }
}

impl Adapter {
    /// `task` as a newly seen or already known detached task of this worker.
    fn started_task(
        self: &Rc<Self>,
        worker: &Rc<Worker>,
        existing: Option<Rc<Task>>,
        task_id: &str,
        session_id: Option<String>,
        continuation: Option<&Rc<Continuation>>,
        describe: impl FnOnce(&Task),
    ) -> Rc<Task> {
        let now = now_ms();
        let task = existing.unwrap_or_else(|| {
            let workflow_id = continuation.map_or_else(|| task_id.to_owned(), |continuation| continuation.workflow_id.get());
            let task = Task::new(task_id, workflow_id, now);
            let pending = worker.pending_turn.get();
            task.session_id.set(session_id);
            task.owner_turn_id.set(pending.as_ref().map(|pending| pending.turn_id));
            task.started_in_turn_id.set(kimi_task_start_turn(pending.as_ref(), continuation));
            task.on_engine_event.set(work_handler(worker, continuation));
            task.on_approval_request.set(work_approval(worker, continuation));
            Rc::new(task)
        });
        if let Some(continuation) = continuation {
            self.adopt_kimi_workflow(worker, &task.workflow_id.get(), &continuation.workflow_id.get());
        }
        describe(&task);
        task.last_seen_at.set(now);
        task.on_engine_event.fill(work_handler(worker, continuation));
        task.on_approval_request.fill(work_approval(worker, continuation));
        if let Some(continuation) = continuation {
            task.workflow_id.set(continuation.workflow_id.get());
        }
        if task.owner_turn_id.get().is_none() {
            task.owner_turn_id.set(worker.pending_turn.get().map(|pending| pending.turn_id));
        }
        if let Some(continuation) = continuation {
            self.attach_nested_task_to_continuation(worker, &task, continuation);
        }
        worker.background_tasks.set(&task.task_id, task.clone());
        task
    }

    pub(super) async fn capture_background_task_tool_output(self: &Rc<Self>, worker: &Rc<Worker>, tool_name: &str, output: Option<&str>, is_error: bool) {
        // TaskStop and a successful WaitFor are authoritative terminal signals.
        // Other tool output is only a start fallback and still relies on the hook
        // relay for completion.
        if !worker.hook_relay_active {
            return;
        }
        let waited_tasks = if is_error { None } else { parse_kimi_wait_for_output(tool_name, output) };
        if let Some(waited_tasks) = waited_tasks {
            for waited_task in waited_tasks {
                self.settle_wait_for_background_task(worker, &waited_task).await;
                // Events of the turn that wait already go out before the next notice.
                next_turn().await;
            }
            return;
        }
        if let Some((task_id, reason)) = parse_kimi_stopped_task_output(tool_name, output) {
            self.settle_stopped_background_task(worker, &task_id, reason).await;
            return;
        }
        let Some(metadata) = parse_kimi_background_task_output(output) else { return };
        let now = now_ms();
        if self.is_terminal_background_task(worker, &metadata.task_id, now) {
            return;
        }
        let continuation = self.background_continuation_for_update(worker);
        if let Some(continuation) = &continuation {
            continuation.last_seen_at.set(now);
        }
        let existing = worker.background_tasks.get(&metadata.task_id);
        if existing.as_ref().is_some_and(|task| task.terminal_observed.get()) {
            return;
        }
        let task = self.started_task(worker, existing, &metadata.task_id, worker.session_id(), continuation.as_ref(), |task| {
            task.description.update(metadata.description.clone());
            task.subagent_id.update(metadata.subagent_id.clone());
            task.subagent_name.update(metadata.subagent_name.clone());
            if metadata.subagent_name.is_some() {
                task.kind.set(Some("agent".to_owned()));
            }
            task.status.set(Some("running".to_owned()));
        });
        self.emit_background_task_started(worker, &task);
    }

    /// The `TaskStarted` hook of detached work.
    pub(super) async fn handle_kimi_task_started(self: &Rc<Self>, worker: &Rc<Worker>, session_id: &str, hook: &KimiHook) {
        let KimiHook::TaskStarted { task_id, kind, description, status, detached, .. } = hook else { return };
        // Foreground tools also use Kimi's task service. Only detached work can
        // outlive the foreground turn and therefore belongs in restart guards.
        let autonomous = worker.ignored_hook_turn.get().is_some_and(|ignored| ignored.native_autonomous);
        if *detached == Some(false) || autonomous && self.is_ignored_kimi_hook_turn_running(worker, now_ms()) {
            return;
        }
        let now = now_ms();
        if self.is_terminal_background_task(worker, task_id, now) {
            return;
        }
        let continuation = self.background_continuation_for_update(worker);
        let existing = worker.background_tasks.get(task_id);
        if existing.as_ref().is_some_and(|task| task.terminal_observed.get()) {
            return;
        }
        let task = self.started_task(worker, existing, task_id, Some(session_id.to_owned()), continuation.as_ref(), |task| {
            task.session_id.set(Some(session_id.to_owned()));
            task.description.update(description.clone());
            task.kind.update(kind.clone());
            task.status.set(Some(status.clone().unwrap_or_else(|| "running".to_owned())));
        });
        self.bind_detached_question_task(worker, &task);
        self.adopt_nested_kimi_task_workflow(worker, &task).await;
        self.emit_background_task_started(worker, &task);
    }

    /// The `Notification` hook of a background task.
    pub(super) async fn handle_kimi_task_notification(self: &Rc<Self>, worker: &Rc<Worker>, session_id: &str, hook: KimiHook) -> Res {
        let KimiHook::Notification { notification_type, source_id, source_kind, .. } = &hook else { return Ok(()) };
        if source_kind.as_deref().is_some_and(|kind| kind != "background_task") {
            return Ok(());
        }
        let now = now_ms();
        if self.is_terminal_background_task(worker, source_id, now) {
            return Ok(());
        }
        let existing = worker.background_tasks.get(source_id);
        if existing.as_ref().is_some_and(|task| task.terminal_observed.get()) {
            return Ok(());
        }
        let task = existing.unwrap_or_else(|| {
            let task = Task::new(source_id, source_id.clone(), now);
            task.session_id.set(Some(session_id.to_owned()));
            task.owner_turn_id.set(worker.pending_turn.get().map(|pending| pending.turn_id));
            task.on_engine_event.set(work_handler(worker, None));
            task.on_approval_request.set(work_approval(worker, None));
            Rc::new(task)
        });
        let status = task_status_from_notification_type(notification_type);
        task.status.set(Some(status.clone()));
        task.last_seen_at.set(now);
        task.pending_notification.set(Some(Rc::new(hook)));
        worker.background_tasks.set(&task.task_id, task.clone());
        // Finishing an internal stage resumes its parent review, which then owes
        // another terminal hook after the intermediate Stop already observed.
        if task.internal_continuation_stage.get()
            && let Some(parent) = task.continuation_task_id.get()
            && let Some(active) = worker.active_hook_turn.get()
            && active.continuation_task_id.as_deref() == Some(&parent)
        {
            active.terminal_observed.set(false);
        }
        if let Some(continuation) = worker.background_continuations.get(&task.task_id) {
            continuation.status.set(Some(status));
            continuation.last_seen_at.set(now);
            for nested_task in self.nested_tasks_for_continuation(worker, &continuation.task_id) {
                self.attach_nested_task_to_continuation(worker, &nested_task, &continuation);
            }
        }
        if task.subagent_response.is_some() {
            return self.flush_kimi_task_notification(worker, &task).await;
        }
        let (adapter, owner, waiting) = (self.clone(), worker.clone(), task.clone());
        task.notification_timer.set(tb_js::timer::set_timeout(super::SUBAGENT_NOTIFICATION_GRACE_MS, move || {
            tb_js::promise::spawn_quiet(async move { adapter.flush_kimi_task_notification(&owner, &waiting).await });
        }));
        Ok(())
    }

    /// The `SubagentStop` hook: the reply of a background agent.
    pub(super) async fn handle_kimi_subagent_stop(self: &Rc<Self>, worker: &Rc<Worker>, agent_name: Option<&str>, response: Option<&str>) -> Res {
        let candidates: Vec<_> =
            worker.background_tasks.values().into_iter().filter(|task| task.kind.is("agent") && task.subagent_response.is_none()).collect();
        let name_matches: Vec<_> = candidates.iter().filter(|task| agent_name.is_some_and(|name| task.subagent_name.is(name))).collect();
        let task = match (name_matches.as_slice(), candidates.as_slice()) {
            ([task], _) => (*task).clone(),
            (_, [task]) => task.clone(),
            _ => return Ok(()),
        };
        let Some(response) = response else { return Ok(()) };
        task.subagent_response.set(Some(response.to_owned()));
        task.last_seen_at.set(now_ms());
        if task.pending_notification.is_some() {
            self.flush_kimi_task_notification(worker, &task).await?;
        }
        Ok(())
    }

    async fn settle_wait_for_background_task(self: &Rc<Self>, worker: &Rc<Worker>, waited_task: &WaitForTask) {
        let now = now_ms();
        let task_id = waited_task.task_id.as_str();
        let status = Some(waited_task.status.clone());
        let active = worker.active_hook_turn.get().filter(|active| active.reviews() == Some(task_id));
        if active.is_some() {
            let active_task = worker.background_tasks.get(task_id);
            let active_continuation = worker.background_continuations.get(task_id);
            if active_task.is_some() || active_continuation.is_some() {
                if let Some(task) = active_task {
                    task.status.set(status.clone());
                    task.description.fill(waited_task.description.clone());
                    task.last_seen_at.set(now);
                }
                if let Some(continuation) = active_continuation {
                    continuation.status.set(status);
                    continuation.summary.fill(waited_task.description.clone());
                    continuation.last_seen_at.set(now);
                    self.arm_kimi_continuation_fallback(worker, &continuation);
                }
                return;
            }
        }
        if let Some(existing) = self.get_terminal_background_task(worker, task_id, now) {
            self.remember_terminal_background_task(
                worker,
                task_id,
                TerminalTask {
                    status,
                    summary: waited_task.description.clone().or(existing.summary),
                    task_origin_review_started: true,
                    suppress_user_delivery: true,
                    ..existing
                },
            );
            return;
        }
        let task = worker.background_tasks.get(task_id);
        let continuation = worker.background_continuations.get(task_id);
        if !waited_task.finished && task.is_none() && continuation.is_none() {
            return;
        }
        self.drop_task_and_review(worker, task_id, task.as_ref(), continuation.as_ref());
        if let Some(active) = active {
            self.mark_ignored_kimi_hook_turn(worker, &active.turn_id.get(), now, active.terminal_observed.get());
            worker.active_hook_turn.set(None);
        }
        self.resolve_background_continuation_waiters(worker);

        let session_id = task_session(worker, task.as_ref(), continuation.as_ref());
        let summary = waited_task
            .description
            .clone()
            .or_else(|| continuation.as_ref().and_then(|continuation| continuation.summary.get()))
            .or_else(|| task.as_ref().and_then(|task| task.description.get()));
        let task_handler = || task.as_ref().and_then(|task| task.on_engine_event.get());
        let handler = continuation.as_ref().and_then(|continuation| continuation.on_engine_event.get()).or_else(task_handler);
        let handler = handler.or_else(|| work_handler(worker, None));
        let task_approval = || task.as_ref().and_then(|task| task.on_approval_request.get());
        let approval_handler = continuation.as_ref().and_then(|continuation| continuation.on_approval_request.get()).or_else(task_approval);
        self.remember_terminal_background_task(
            worker,
            task_id,
            TerminalTask {
                terminal_at: 0,
                started_in_turn_id: started_in(task.as_ref(), continuation.as_ref()),
                workflow_id: workflow_of(task_id, task.as_ref(), continuation.as_ref()),
                session_id: session_id.clone(),
                status: status.clone(),
                summary: summary.clone(),
                on_engine_event: handler.clone(),
                on_approval_request: approval_handler.or_else(|| work_approval(worker, None)),
                // WaitFor already delivered the terminal result to the active model turn;
                // a late synthetic task-origin turn would duplicate that delivery.
                task_origin_review_started: true,
                suppress_user_delivery: true,
            },
        );
        let name = summary.as_deref().unwrap_or(UNNAMED_TASK);
        let _ = emit(
            &handler,
            notification(TaskNotification {
                text: format!("{name}: {}; result collected by WaitFor in the active turn.", waited_task.status),
                session_id,
                task_id: Some(task_id.to_owned()),
                status,
                summary: summary.filter(|summary| !summary.is_empty()),
                suppress_user_delivery: Some(true),
                ..TaskNotification::default()
            }),
        )
        .await;
    }

    /// Stops the timers and approvals of a task that ended, and forgets both of its records.
    fn drop_task_and_review(&self, worker: &Worker, task_id: &str, task: Option<&Rc<Task>>, continuation: Option<&Rc<Continuation>>) {
        if let Some(task) = task {
            task.notification_timer.clear();
        }
        if let Some(continuation) = continuation {
            continuation.fallback_timer.clear();
            continuation.terminal_timer.clear();
            continuation.approval_abort.abort();
        }
        worker.background_tasks.delete(task_id);
        worker.background_continuations.delete(task_id);
    }

    async fn settle_stopped_background_task(self: &Rc<Self>, worker: &Rc<Worker>, task_id: &str, reason: Option<String>) {
        if let Some(owner) = worker.foreground_plan_owner.get() {
            for retry in owner.plan_retries.values() {
                if retry.task_id == task_id {
                    retry.controller.abort();
                }
            }
        }
        let task = worker.background_tasks.get(task_id);
        let continuation = worker.background_continuations.get(task_id);
        if task.is_none() && continuation.is_none() && self.is_terminal_background_task(worker, task_id, now_ms()) {
            return;
        }
        self.drop_task_and_review(worker, task_id, task.as_ref(), continuation.as_ref());
        if let Some(work) = continuation.as_ref().and_then(|continuation| continuation.work.get()) {
            self.finish_kimi_conversation_work(worker, "stopped", Some(&work.turn_id));
        }
        if let Some(active) = worker.active_hook_turn.get().filter(|active| active.continuation_task_id.as_deref() == Some(task_id)) {
            self.mark_ignored_kimi_hook_turn(worker, &active.turn_id.get(), now_ms(), active.terminal_observed.get());
            worker.active_hook_turn.set(None);
        }
        self.resolve_background_continuation_waiters(worker);

        let session_id = task_session(worker, task.as_ref(), continuation.as_ref());
        let task_description = || task.as_ref().and_then(|task| task.description.get());
        let summary = continuation.as_ref().and_then(|continuation| continuation.summary.get()).or_else(task_description);
        let task_handler = || task.as_ref().and_then(|task| task.on_engine_event.get());
        let handler = continuation.as_ref().and_then(|continuation| continuation.on_engine_event.get()).or_else(task_handler);
        let handler = handler.or_else(|| worker.on_engine_event.get());
        let task_approval = || task.as_ref().and_then(|task| task.on_approval_request.get());
        self.remember_terminal_background_task(
            worker,
            task_id,
            TerminalTask {
                terminal_at: 0,
                started_in_turn_id: started_in(task.as_ref(), continuation.as_ref()),
                workflow_id: workflow_of(task_id, task.as_ref(), continuation.as_ref()),
                session_id: session_id.clone(),
                status: Some("cancelled".to_owned()),
                summary: summary.clone(),
                on_engine_event: handler.clone(),
                on_approval_request: continuation.as_ref().and_then(|continuation| continuation.on_approval_request.get()).or_else(task_approval),
                task_origin_review_started: continuation.as_ref().is_some_and(|continuation| continuation.task_origin_review_started.get()),
                suppress_user_delivery: is_suppressed(task.as_ref(), continuation.as_ref()),
            },
        );
        let name = summary.as_deref().unwrap_or(UNNAMED_TASK);
        let _ = emit(
            &handler,
            notification(TaskNotification {
                text: match reason {
                    Some(reason) => format!("{name} was stopped: {reason}"),
                    None => format!("{name} was stopped."),
                },
                session_id,
                task_id: Some(task_id.to_owned()),
                status: Some("cancelled".to_owned()),
                summary: summary.filter(|summary| !summary.is_empty()),
                suppress_user_delivery: Some(true),
                ..TaskNotification::default()
            }),
        )
        .await;
    }

    pub(super) fn nested_tasks_for_continuation(&self, worker: &Worker, continuation_task_id: &str) -> Vec<Rc<Task>> {
        let tasks = worker.background_tasks.values().into_iter();
        tasks.filter(|task| task.task_id != continuation_task_id && task.continuation_task_id.is(continuation_task_id)).collect()
    }

    pub(super) fn has_internal_stage_for_continuation(&self, worker: &Worker, continuation_task_id: &str) -> bool {
        let nested_tasks = self.nested_tasks_for_continuation(worker, continuation_task_id);
        nested_tasks.len() == 1 && nested_tasks[0].internal_continuation_stage.get()
    }

    fn attach_nested_task_to_continuation(self: &Rc<Self>, worker: &Rc<Worker>, task: &Rc<Task>, continuation: &Rc<Continuation>) {
        if task.task_id == continuation.task_id {
            return;
        }
        let newly_attached = !task.continuation_task_id.is(&continuation.task_id);
        task.continuation_task_id.set(Some(continuation.task_id.clone()));
        let mut nested_tasks = self.nested_tasks_for_continuation(worker, &continuation.task_id);
        if !nested_tasks.iter().any(|nested| Rc::ptr_eq(nested, task)) {
            nested_tasks.push(task.clone());
        }
        let was_internal_stage = task.internal_continuation_stage.get();
        let is_internal_stage = continuation.status.is("completed") && nested_tasks.len() == 1;
        if is_internal_stage {
            task.internal_continuation_stage.set(true);
            task.suppress_user_delivery.set(true);
        } else {
            // Failed-task retries and fan-out branches replace the current review;
            // they need their own later review and must not inherit internal-stage
            // suppression from the first child observed.
            for candidate in nested_tasks.iter().filter(|candidate| candidate.internal_continuation_stage.get()) {
                candidate.internal_continuation_stage.set(false);
                if is_main_owner(candidate) {
                    candidate.suppress_user_delivery.set(false);
                }
            }
        }
        continuation.last_seen_at.set(now_ms());

        // Text emitted before a nested detached stage is an intermediate status,
        // not the reviewed result that should eventually reach the user.
        if (newly_attached || !was_internal_stage) && is_internal_stage {
            continuation.assistant_text.borrow_mut().clear();
            continuation.assistant_boundary_pending.set(false);
        }

        // A Stop hook can race the TaskStarted hook. Once a nested stage is known,
        // cancel only a successful terminal candidate; failures remain terminal.
        if is_internal_stage && continuation.pending_terminal.get().is_some_and(|terminal| !terminal.failed) {
            continuation.pending_terminal.set(None);
            continuation.terminal_timer.clear();
            if let Some(active) = worker.active_hook_turn.get().filter(|active| active.reviews() == Some(&continuation.task_id)) {
                continuation.active_turn_id.set(Some(active.turn_id.get()));
            }
        }
        self.arm_kimi_continuation_fallback(worker, continuation);
    }

    pub(super) fn adopt_kimi_workflow(&self, worker: &Worker, current_workflow_id: &str, workflow_id: &str) {
        if current_workflow_id == workflow_id {
            return;
        }
        for task in worker.background_tasks.values() {
            if task.workflow_id.get() == current_workflow_id {
                task.workflow_id.set(workflow_id.to_owned());
            }
        }
        for continuation in worker.background_continuations.values() {
            if continuation.workflow_id.get() == current_workflow_id {
                continuation.workflow_id.set(workflow_id.to_owned());
            }
        }
        worker.terminal_background_tasks.each_mut(|terminal| {
            if terminal.workflow_id == current_workflow_id {
                terminal.workflow_id = workflow_id.to_owned();
            }
        });
    }

    async fn hydrate_kimi_task_ownership(&self, task: &Task) {
        let ownership = (self.read_background_task_ownership)(self.engine_home_path.clone(), task.session_id.get(), task.task_id.clone()).await;
        if let Ok(Some(ownership)) = ownership {
            task.owner_agent_id.fill(ownership.owner_agent_id);
            task.subagent_id.fill(ownership.subagent_id);
        }
    }

    pub(super) async fn promote_nested_main_task_review(&self, task: &Task, continuation: Option<&Rc<Continuation>>) {
        if !task.internal_continuation_stage.get() {
            return;
        }
        self.hydrate_kimi_task_ownership(task).await;
        if !is_main_owner(task) {
            return;
        }

        // A nested process becomes the workflow successor when Kimi gives it its
        // own task-origin review. It must no longer inherit the parent's internal
        // delivery suppression.
        task.internal_continuation_stage.set(false);
        task.continuation_task_id.set(None);
        task.suppress_user_delivery.set(false);
        if let Some(continuation) = continuation {
            continuation.suppress_user_delivery.set(false);
        }
    }

    async fn adopt_nested_kimi_task_workflow(&self, worker: &Rc<Worker>, task: &Rc<Task>) {
        if !task.is_process() {
            return;
        }
        self.hydrate_kimi_task_ownership(task).await;
        if is_main_owner(task) {
            return;
        }

        // Process tasks spawned inside a subagent are implementation stages. The
        // owning agent's reviewed response is the user-facing result, regardless
        // of whether that agent itself runs in the foreground or background.
        task.suppress_user_delivery.set(true);

        let tasks = worker.background_tasks.values().into_iter();
        let parent_candidates: Vec<_> = tasks.filter(|candidate| !Rc::ptr_eq(candidate, task) && candidate.kind.is("agent")).collect();
        for candidate in &parent_candidates {
            if candidate.subagent_id.get().is_none_or(|id| id.is_empty()) {
                self.hydrate_kimi_task_ownership(candidate).await;
            }
        }
        let owner = task.owner_agent_id.get();
        let Some(parent) = parent_candidates.iter().find(|candidate| candidate.subagent_id.get() == owner) else { return };

        self.adopt_kimi_workflow(worker, &task.workflow_id.get(), &parent.workflow_id.get());
        task.workflow_id.set(parent.workflow_id.get());
        task.owner_turn_id.set(parent.owner_turn_id.get());
        task.started_in_turn_id.set(parent.started_in_turn_id.get());
        task.on_engine_event.update(parent.on_engine_event.get());
        task.on_approval_request.update(parent.on_approval_request.get());
        task.continuation_task_id.set(parent.continuation_task_id.get());
    }

    pub(super) fn emit_background_task_started(&self, worker: &Worker, task: &Task) {
        let listed = worker.task_list_entries.get(&task.task_id);
        let filled = |text: Option<String>| text.filter(|text| !text.is_empty());
        let label = filled(task.description.get())
            .or_else(|| filled(task.subagent_name.get()))
            .or_else(|| listed.as_ref().map(|listed| listed.label.clone()))
            .unwrap_or_default();
        worker.task_list_entries.set(
            &task.task_id,
            TaskListEntry {
                label: trim(&label).to_owned(),
                kind: task.kind.get().or_else(|| listed.as_ref().and_then(|listed| listed.kind.clone())),
                started_at: listed.map_or_else(now_ms, |listed| listed.started_at),
            },
        );
        if task.start_emitted.replace(true) {
            return;
        }
        emit_later(
            &task.handler(worker),
            EngineStreamEvent::BackgroundTaskStarted {
                origin: None,
                task_id: task.task_id.clone(),
                tool_use_id: None,
                session_id: task.session(worker),
                description: filled(task.description.get()),
            },
        );
    }

    async fn flush_kimi_task_notification(self: &Rc<Self>, worker: &Rc<Worker>, task: &Rc<Task>) -> Res {
        let Some(hook) = task.pending_notification.get().filter(|_| !task.terminal_observed.get()) else { return Ok(()) };
        let KimiHook::Notification { notification_type, title, body, .. } = &*hook else { return Ok(()) };
        task.terminal_observed.set(true);
        task.pending_notification.set(None);
        task.notification_timer.clear();
        // Mark terminal observation synchronously before output I/O yields. The
        // task remains in the active ledger until Kimi's synthetic task-origin turn
        // reviews the result; this keeps restart protection continuous while also
        // rejecting duplicate or late lifecycle hooks.
        let status = task_status_from_notification_type(notification_type);
        let session_id = task.session(worker);
        task.session_id.fill(session_id.clone());
        self.adopt_nested_kimi_task_workflow(worker, task).await;
        let process_output = if task.is_process() {
            (self.read_background_task_output)(self.engine_home_path.clone(), session_id.clone(), task.task_id.clone()).await?
        } else {
            None
        };
        let trimmed = |text: Option<&str>| text.map(trim).filter(|text| !text.is_empty()).map(str::to_owned);
        let content = trimmed(task.subagent_response.get().as_deref())
            .or_else(|| process_output.filter(|output| !output.is_empty()))
            .or_else(|| trimmed(body.as_deref()))
            .or_else(|| trimmed(title.as_deref()))
            .unwrap_or_default();
        // Nothing to show: only the task's name, and the App adds its own line (see the review's finish).
        let text = if content.is_empty() {
            task.name()
        } else if status == "completed" {
            append_saved_artifact_delivery_tags(&content, &worker.workspace_path).await
        } else {
            content.clone()
        };
        // TaskStop can race this output read. Once another terminal path removes
        // the task or installs a tombstone, this stale flush must not resurrect it.
        let still_known = worker.background_tasks.get(&task.task_id).is_some_and(|known| Rc::ptr_eq(&known, task));
        if !still_known || self.is_terminal_background_task(worker, &task.task_id, now_ms()) {
            return Ok(());
        }
        let parent = task.continuation_task_id.get().filter(|parent| !parent.is_empty() && *parent != task.task_id);
        let parent_continuation = parent.and_then(|parent| worker.background_continuations.get(&parent));
        let report = |settles_current_turn: Option<bool>| {
            notification(TaskNotification {
                text: text.clone(),
                reason: no_result(&content),
                session_id: session_id.clone(),
                task_id: Some(task.task_id.clone()),
                status: Some(status.clone()),
                summary: task.description.get().filter(|summary| !summary.is_empty()),
                settles_current_turn,
                suppress_user_delivery: Some(true),
                ..TaskNotification::default()
            })
        };
        if let Some(parent_continuation) = parent_continuation.filter(|_| task.internal_continuation_stage.get()) {
            worker.background_tasks.delete(&task.task_id);
            parent_continuation.last_seen_at.set(now_ms());
            self.arm_kimi_continuation_fallback(worker, &parent_continuation);
            let tombstone = task.tombstone(worker, session_id.clone(), &status);
            self.remember_terminal_background_task(
                worker,
                &task.task_id,
                TerminalTask { task_origin_review_started: true, suppress_user_delivery: true, ..tombstone },
            );
            let _ = emit(&task.handler(worker), report(None)).await;
            return Ok(());
        }
        let pending = worker.pending_turn.get().filter(|pending| task.owner_turn_id.get() == Some(pending.turn_id));
        if let Some(pending) = pending {
            if !pending.assistant_text.borrow().is_empty() {
                pending.assistant_boundary_pending.set(true);
            }
            worker.background_tasks.delete(&task.task_id);
            self.remember_terminal_background_task(worker, &task.task_id, task.tombstone(worker, session_id.clone(), &status));
            let _ = emit(&task.handler(worker), report(Some(true))).await;
            return Ok(());
        }
        let continuation = worker.background_continuations.get(&task.task_id).unwrap_or_else(|| {
            let continuation = Continuation::new(&task.task_id, task.workflow_id.get(), now_ms(), false);
            continuation.session_id.set(session_id.clone());
            continuation.on_engine_event.set(task.handler(worker));
            continuation.on_approval_request.set(task.on_approval_request.get());
            continuation.suppress_user_delivery.set(task.suppress_user_delivery.get());
            continuation.started_in_turn_id.set(task.started_in_turn_id.get());
            Rc::new(continuation)
        });
        self.adopt_kimi_workflow(worker, &continuation.workflow_id.get(), &task.workflow_id.get());
        continuation.workflow_id.set(task.workflow_id.get());
        continuation.session_id.fill(session_id);
        continuation.status.set(Some(status));
        continuation.summary.fill(task.description.get());
        // Only what the task itself gave: the review's finish decides what to say when there is nothing.
        continuation.raw_text.set((!content.is_empty()).then_some(text));
        continuation.last_seen_at.set(now_ms());
        continuation.on_engine_event.fill(task.handler(worker));
        continuation.on_approval_request.fill(task.on_approval_request.get());
        continuation.suppress_user_delivery.set(continuation.suppress_user_delivery.get() || task.suppress_user_delivery.get());
        continuation.started_in_turn_id.set(continuation.started_in_turn_id.get().or(task.started_in_turn_id.get()));
        worker.background_continuations.set(&task.task_id, continuation.clone());
        worker.background_tasks.set(&task.task_id, task.clone());
        self.emit_background_task_started(worker, task);
        if continuation.active_turn_id.get().is_none_or(|id| id.is_empty()) {
            self.arm_kimi_continuation_fallback(worker, &continuation);
        }
        Ok(())
    }

    /// `context.terminal_at` is set here.
    pub(super) fn remember_terminal_background_task(&self, worker: &Worker, task_id: &str, context: TerminalTask) {
        self.clear_detached_question_task(worker, task_id, "Kimi background question task settled");
        let existing = worker.terminal_background_tasks.get(task_id).unwrap_or_default();
        worker.terminal_background_tasks.set(
            task_id,
            TerminalTask {
                terminal_at: now_ms(),
                started_in_turn_id: context.started_in_turn_id.or(existing.started_in_turn_id),
                workflow_id: context.workflow_id,
                session_id: context.session_id.or(existing.session_id),
                status: context.status.or(existing.status),
                summary: context.summary.or(existing.summary),
                on_engine_event: context.on_engine_event.or(existing.on_engine_event),
                on_approval_request: context.on_approval_request.or(existing.on_approval_request),
                task_origin_review_started: context.task_origin_review_started || existing.task_origin_review_started,
                suppress_user_delivery: context.suppress_user_delivery || existing.suppress_user_delivery,
            },
        );
    }

    pub(super) fn get_terminal_background_task(&self, worker: &Worker, task_id: &str, now: i64) -> Option<TerminalTask> {
        let terminal = worker.terminal_background_tasks.get(task_id)?;
        if now - terminal.terminal_at >= DEFAULT_BACKGROUND_TASK_TOMBSTONE_TTL_MS {
            worker.terminal_background_tasks.delete(task_id);
            return None;
        }
        Some(terminal)
    }

    pub(super) fn is_terminal_background_task(&self, worker: &Worker, task_id: &str, now: i64) -> bool {
        self.get_terminal_background_task(worker, task_id, now).is_some()
    }

    /// Drops task-list labels of work that is neither running nor within its tombstone window.
    fn forget_ended_task_list_entries(&self, worker: &Worker) {
        for task_id in worker.task_list_entries.keys() {
            if !worker.background_tasks.has(&task_id) && !worker.terminal_background_tasks.has(&task_id) {
                worker.task_list_entries.delete(&task_id);
            }
        }
    }

    pub(super) fn prune_expired_background_tasks(self: &Rc<Self>, worker: &Rc<Worker>, now: i64) {
        let max_age = self.background_task_max_age_ms;
        if max_age > 0 {
            for (task_id, task) in worker.background_tasks.entries() {
                if now - task.last_seen_at.get() < max_age {
                    continue;
                }
                task.notification_timer.clear();
                worker.background_tasks.delete(&task_id);
                if worker.background_continuations.has(&task_id) {
                    continue;
                }
                let session_id = task.session(worker);
                self.remember_terminal_background_task(worker, &task_id, task.tombstone(worker, session_id.clone(), "failed"));
                emit_later(
                    &task.handler(worker),
                    notification(TaskNotification {
                        // The text is the fallback for logs; a person reads the App's own line (reason).
                        text: format!("{} produced no terminal notification before the safety timeout and was settled quietly.", task.name()),
                        reason: Some("no_result".to_owned()),
                        session_id,
                        task_id: Some(task_id),
                        status: Some("failed".to_owned()),
                        suppress_user_delivery: Some(true),
                        summary: task.description.get().filter(|summary| !summary.is_empty()),
                        ..TaskNotification::default()
                    }),
                );
            }
            for continuation in worker.background_continuations.values() {
                if now - continuation.last_seen_at.get() < max_age {
                    continue;
                }
                let (adapter, worker) = (self.clone(), worker.clone());
                tb_js::spawn(async move {
                    let terminal = HookTerminal { note: Some("review_timeout"), safety_expiry: true, ..HookTerminal::FAILED };
                    adapter.finish_kimi_background_continuation(&worker, &continuation, &terminal).await;
                });
            }
        }
        for (task_id, terminal) in worker.terminal_background_tasks.entries() {
            if now - terminal.terminal_at >= DEFAULT_BACKGROUND_TASK_TOMBSTONE_TTL_MS {
                worker.terminal_background_tasks.delete(&task_id);
            }
        }
        // The task list is read only while its panel is open; forget its labels here too.
        self.forget_ended_task_list_entries(worker);
        if max_age > 0 {
            let expired = || JsError::new("Kimi background question expired before it was answered");
            for (tool_call_id, question) in worker.detached_questions.entries() {
                if now - question.last_seen_at.get() < max_age {
                    continue;
                }
                if let Some(approval) = worker.detached_approvals.delete(&tool_call_id) {
                    approval.controller.abort_with(expired());
                }
                worker.detached_questions.delete(&tool_call_id);
            }
            for (tool_call_id, approval) in worker.detached_approvals.entries() {
                if now - approval.started_at < max_age {
                    continue;
                }
                approval.controller.abort_with(expired());
                worker.detached_approvals.delete(&tool_call_id);
            }
        }
        self.prune_ignored_kimi_hook_terminals(worker, now);
        self.is_ignored_kimi_hook_turn_active(worker, now);
    }

    /// Ends all detached work of a process that is gone. The records change
    /// before this returns; the promises settle with the deliveries.
    pub(super) fn fail_background_tasks(&self, worker: &Rc<Worker>) -> Vec<Promise<()>> {
        self.finish_kimi_conversation_work(worker, "stopped", None);
        if worker.removed.get() || worker.background_tasks.is_empty() && worker.background_continuations.is_empty() {
            return Vec::new();
        }
        let mut deliveries = Vec::new();
        for continuation in worker.background_continuations.values() {
            continuation.fallback_timer.clear();
            continuation.terminal_timer.clear();
            continuation.approval_abort.abort();
            let task = worker.background_tasks.get(&continuation.task_id);
            if let Some(task) = &task {
                task.notification_timer.clear();
            }
            worker.background_tasks.delete(&continuation.task_id);
            let session_id = task_session(worker, task.as_ref(), Some(&continuation));
            let summary = continuation.summary.get().or_else(|| task.as_ref().and_then(|task| task.description.get()));
            let task_handler = || task.as_ref().and_then(|task| task.on_engine_event.get());
            let handler = continuation.on_engine_event.get().or_else(task_handler).or_else(|| worker.on_engine_event.get());
            let task_approval = || task.as_ref().and_then(|task| task.on_approval_request.get());
            let started_in_turn_id = started_in(task.as_ref(), Some(&continuation));
            let suppressed = is_suppressed(task.as_ref(), Some(&continuation));
            self.remember_terminal_background_task(
                worker,
                &continuation.task_id,
                TerminalTask {
                    terminal_at: 0,
                    started_in_turn_id,
                    workflow_id: continuation.workflow_id.get(),
                    session_id: session_id.clone(),
                    status: Some("failed".to_owned()),
                    summary: summary.clone(),
                    on_engine_event: handler.clone(),
                    on_approval_request: continuation.on_approval_request.get().or_else(task_approval),
                    task_origin_review_started: continuation.task_origin_review_started.get(),
                    suppress_user_delivery: suppressed,
                },
            );
            let workflow_id = continuation.workflow_id.get();
            let has_linked_replacement = worker.background_tasks.any(|candidate| candidate.workflow_id.get() == workflow_id);
            let name = summary.as_deref().unwrap_or(UNNAMED_TASK);
            deliveries.push(emit(
                &handler,
                notification(TaskNotification {
                    text: format!("{name} stopped because the Kimi engine process exited before its result review completed."),
                    reason: Some("engine_exit".to_owned()),
                    scope_id: continuation.work.get().map(|work| work.scope_id.clone()),
                    session_id,
                    task_id: Some(continuation.task_id.clone()),
                    status: Some("failed".to_owned()),
                    origin: Some(notification_origin(started_in_turn_id)),
                    summary: summary.filter(|summary| !summary.is_empty()),
                    suppress_user_delivery: (has_linked_replacement || suppressed).then_some(true),
                    ..TaskNotification::default()
                }),
            ));
        }
        worker.background_continuations.clear();
        for task in worker.background_tasks.values() {
            task.notification_timer.clear();
            let session_id = task.session(worker);
            self.remember_terminal_background_task(worker, &task.task_id, task.tombstone(worker, session_id.clone(), "failed"));
            deliveries.push(emit(
                &task.handler(worker),
                notification(TaskNotification {
                    text: format!("{} stopped because the Kimi engine process exited before completion.", task.name()),
                    reason: Some("engine_exit".to_owned()),
                    session_id,
                    task_id: Some(task.task_id.clone()),
                    status: Some("failed".to_owned()),
                    origin: Some(notification_origin(task.started_in_turn_id.get())),
                    summary: task.description.get().filter(|summary| !summary.is_empty()),
                    suppress_user_delivery: task.suppress_user_delivery.get().then_some(true),
                    ..TaskNotification::default()
                }),
            ));
        }
        worker.background_tasks.clear();
        worker.active_hook_turn.set(None);
        worker.ignored_hook_turn.set(None);
        worker.pending_hook_terminal.set(None);
        worker.ignored_hook_terminal_starts.borrow_mut().clear();
        deliveries
    }

    /// Detached Kimi work of this session's live worker, for the App task list:
    /// running tasks first by start, then those that ended within the tombstone
    /// window. Kimi's ACP has no per-task stop, so nothing is stoppable here.
    /// Ids are digests scoped to the worker, never Kimi task ids or paths.
    pub(super) fn list_tasks(&self, session_id: &str) -> TaskSnapshot {
        let Some(worker) = self.find_worker_for_hook(session_id) else { return TaskSnapshot { supported: true, ..TaskSnapshot::default() } };
        let now = now_ms();
        let handle = |task_id: &str| format!("kt_{}", &hash::sha256_hex(format!("{}\0{task_id}", worker.requested_session_id))[..32]);
        let label_of = |task_id: &str, kind: Option<&str>| {
            let listed = worker.task_list_entries.get(task_id).map(|entry| entry.label).filter(|label| !label.is_empty());
            let label = listed.unwrap_or_else(|| if kind == Some("agent") { "Kimi subagent" } else { UNNAMED_TASK }.to_owned());
            head16(&label, 500).to_owned()
        };
        let owner_of = |handler: bool| Some(if handler { "bound" } else { "unattributed" }.to_owned());
        let mut tasks = Vec::new();
        for (task_id, terminal) in worker.terminal_background_tasks.entries() {
            if worker.background_tasks.has(&task_id) || now - terminal.terminal_at >= DEFAULT_BACKGROUND_TASK_TOMBSTONE_TTL_MS {
                continue;
            }
            let entry = worker.task_list_entries.get(&task_id);
            let kind = entry.as_ref().and_then(|entry| entry.kind.as_deref());
            let status = status_of(Some(terminal.status.as_deref().unwrap_or("completed")));
            tasks.push(EngineTask {
                started_at: entry.as_ref().map(|entry| entry.started_at as f64),
                owner: owner_of(terminal.on_engine_event.is_some()),
                ..background_task(
                    handle(&task_id),
                    label_of(&task_id, kind),
                    kind_of(kind),
                    if status == TaskStatus::Running { TaskStatus::Unknown } else { status },
                    terminal.terminal_at,
                )
            });
        }
        tasks.sort_by(|a, b| a.updated_at.total_cmp(&b.updated_at));
        let running = worker.background_tasks.values();
        for task in running.iter().filter(|task| !task.internal_continuation_stage.get()) {
            let entry = worker.task_list_entries.get(&task.task_id);
            let owner = task.owner_agent_id.get().filter(|owner| !owner.is_empty());
            let parent = owner.and_then(|owner| running.iter().find(|other| !Rc::ptr_eq(other, task) && other.subagent_id.is(&owner)));
            let kind = task.kind.get();
            tasks.push(EngineTask {
                started_at: entry.map(|entry| entry.started_at as f64),
                parent_id: parent.map(|parent| handle(&parent.task_id)),
                owner: owner_of(task.on_engine_event.is_some()),
                ..background_task(
                    handle(&task.task_id),
                    label_of(&task.task_id, kind.as_deref()),
                    kind_of(kind.as_deref()),
                    status_of(task.status.get().as_deref()),
                    task.last_seen_at.get(),
                )
            });
        }
        self.forget_ended_task_list_entries(&worker);
        let extra = tasks.len().saturating_sub(128);
        TaskSnapshot { supported: true, tasks: tasks.split_off(extra), ..TaskSnapshot::default() }
    }

    pub(super) async fn list_restart_tasks(self: &Rc<Self>, session_id: &str) -> Res<Vec<EngineTask>> {
        let Some(worker) = self.workers.get(session_id) else { return Ok(Vec::new()) };
        if let Some(relay) = self.hook_relay_runtime.get().filter(|_| worker.hook_relay_active) {
            let pending = if relay.tells_sessions_apart() { relay.pending_for_session(session_id) } else { Some(relay.drain_accepted_events()) };
            if let Some(pending) = pending {
                with_timeout(super::HOOK_RELAY_DRAIN_TIMEOUT_MS, "Kimi restart hook relay busy", pending).await?;
            }
        }
        let drained = async {
            self.drain_kimi_session_updates(&worker).await;
            Ok(())
        };
        with_timeout(super::HOOK_RELAY_DRAIN_TIMEOUT_MS, "Kimi restart updates busy", drained).await?;
        self.refresh_ignored_kimi_hook_turn_from_wire(&worker).await;
        Ok(self.restart_impact(&worker))
    }

    /// A completed task can still own a live review or permission request. The
    /// App task list omits internal reviews and only retains 128 entries.
    pub(super) fn restart_impact(self: &Rc<Self>, worker: &Rc<Worker>) -> Vec<EngineTask> {
        let mut tasks: Vec<EngineTask> = Vec::new();
        let mut add = |group: &str, key: &str, label: &str, kind: &'static str| {
            let id = hash::sha256_hex(stringify(&json!([worker.child.pid(), group, key])));
            if !tasks.iter().any(|task| task.id == id) {
                tasks.push(background_task(id, label.to_owned(), kind, TaskStatus::Running, worker.last_activity_at.get()));
            }
        };
        const REVIEW: &str = "Kimi background review";
        for id in worker.background_tasks.keys() {
            let label = worker.task_list_entries.get(&id).map(|entry| entry.label).filter(|label| !label.is_empty());
            add("task", &id, label.as_deref().unwrap_or(UNNAMED_TASK), "unknown");
        }
        for id in worker.background_continuations.keys() {
            add("task", &id, REVIEW, "subagent");
        }
        if let Some(active) = worker.active_hook_turn.get().filter(|active| active.is_task() && !active.terminal_observed.get()) {
            match &active.continuation_task_id {
                Some(task_id) => add("task", task_id, REVIEW, "subagent"),
                None => add("review", &active.turn_id.get(), REVIEW, "subagent"),
            }
        }
        if let Some(ignored) = worker.ignored_hook_turn.get().filter(|_| self.is_ignored_kimi_hook_turn_running(worker, now_ms())) {
            add("review", &ignored.turn_id, REVIEW, "subagent");
        }
        let questions = worker.detached_questions.entries().into_iter().map(|(id, question)| (id, question.task_id.get()));
        let approvals = worker.detached_approvals.entries().into_iter().map(|(id, approval)| (id, approval.task_id));
        for (id, task_id) in questions.chain(approvals) {
            match task_id.filter(|task_id| !task_id.is_empty()) {
                Some(task_id) => add("task", &task_id, UNNAMED_TASK, "unknown"),
                None => add("approval", &id, "Kimi permission request", "unknown"),
            }
        }
        let foreground = worker.pending_turn.get().map(|pending| pending.turn_id);
        for terminal in worker.terminals.values() {
            if !terminal.has_exited() && (foreground.is_none() || terminal.foreground_turn_id != foreground) {
                add("terminal", &terminal.terminal_id, "Kimi terminal", "shell");
            }
        }
        tasks
    }
}

/// `!task.ownerAgentId || task.ownerAgentId === "main"`
fn is_main_owner(task: &Task) -> bool {
    task.owner_agent_id.get().is_none_or(|owner| owner.is_empty() || owner == "main")
}

/// `continuation?.sessionId ?? task?.sessionId ?? worker.currentSessionId`
pub fn task_session(worker: &Worker, task: Option<&Rc<Task>>, continuation: Option<&Rc<Continuation>>) -> Option<String> {
    let reviewed = continuation.and_then(|continuation| continuation.session_id.get());
    reviewed.or_else(|| task.and_then(|task| task.session_id.get())).or_else(|| worker.session_id())
}

/// `continuation?.startedInTurnId ?? task?.startedInTurnId`
pub fn started_in(task: Option<&Rc<Task>>, continuation: Option<&Rc<Continuation>>) -> Option<i64> {
    let reviewed = continuation.and_then(|continuation| continuation.started_in_turn_id.get());
    reviewed.or_else(|| task.and_then(|task| task.started_in_turn_id.get()))
}

pub fn is_suppressed(task: Option<&Rc<Task>>, continuation: Option<&Rc<Continuation>>) -> bool {
    continuation.is_some_and(|continuation| continuation.suppress_user_delivery.get()) || task.is_some_and(|task| task.suppress_user_delivery.get())
}

fn workflow_of(task_id: &str, task: Option<&Rc<Task>>, continuation: Option<&Rc<Continuation>>) -> String {
    let reviewed = continuation.map(|continuation| continuation.workflow_id.get());
    reviewed.or_else(|| task.map(|task| task.workflow_id.get())).unwrap_or_else(|| task_id.to_owned())
}

fn kind_of(kind: Option<&str>) -> &'static str {
    match kind {
        Some("agent") => "subagent",
        Some("process" | "bash" | "shell") => "shell",
        _ => "unknown",
    }
}

fn status_of(status: Option<&str>) -> TaskStatus {
    let value = status.unwrap_or_default().to_lowercase();
    if matches!(value.as_str(), "" | "running" | "started" | "pending") {
        TaskStatus::Running
    } else if re!(r"^(completed|done|succeeded|success)$").test(&value) {
        TaskStatus::Done
    } else if re!(r"^(failed|error|errored|timeout|timed_out)$").test(&value) {
        TaskStatus::Error
    } else if re!(r"^(stopped|cancelled|canceled|killed|terminated|interrupted)$").test(&value) {
        TaskStatus::Stopped
    } else {
        TaskStatus::Unknown
    }
}

fn background_task(id: String, label: String, kind: &str, status: TaskStatus, updated_at: i64) -> EngineTask {
    EngineTask {
        id,
        label,
        kind: kind.to_owned(),
        mode: "background".to_owned(),
        status,
        can_stop: false,
        started_at: None,
        updated_at: updated_at as f64,
        progress: None,
        parent_id: None,
        owner: None,
        role: None,
        swarm_state: None,
        model: None,
        helper: None,
        task_kind: None,
        phase: None,
        type_name: None,
        group_key: None,
        inspectable: None,
    }
}
