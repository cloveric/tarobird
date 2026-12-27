//! Background jobs of a session, the runs that started them and the turns the
//! Harness starts by itself: when a job ends later, or for a goal of the model.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use indexmap::IndexMap;
use tb_engine_api::{EngineStreamEvent, EventSink, Origin, RunScope, ScopeKind, Scoped, ScopedEvent, TaskNotification};
use tb_js::json::ValueExt;
use tb_js::string::{head16, trim};
use tb_js::{Promise, Res, Value, hash};

use super::Adapter;
use super::parse::{Job, NOTHING, tool_results};
use super::state::{BackgroundTurn, Claim, GoalWatcher, ModelGoal, Owner, Target, deliver};
use crate::clock::now_ms;

const MAX_ENDED_JOBS_PER_SESSION: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BackgroundEnd {
    Completed,
    Aborted,
    Failed,
    /// The user's own message joined the turn.
    Merged,
    /// The harness process or the session is gone.
    Lost,
}

fn within(scope: &RunScope, event: ScopedEvent) -> EngineStreamEvent {
    EngineStreamEvent::Scoped(Box::new(Scoped {
        scope: scope.clone(),
        root_scope: None,
        origin: Origin::Bound,
        event,
        task_id: None,
        detached: true,
        conversation_work: false,
    }))
}

/// What the App shows of such a turn, as part of the background work.
fn background_sink(receive: EventSink, scope: RunScope) -> EventSink {
    Rc::new(move |event| {
        let event = match event {
            EngineStreamEvent::Thinking(text) => ScopedEvent::Thinking(text),
            EngineStreamEvent::AssistantText(text) => ScopedEvent::AssistantText(text),
            EngineStreamEvent::ToolUse(call) => ScopedEvent::ToolUse(call),
            EngineStreamEvent::ToolResult(result) => ScopedEvent::ToolResult(result),
            EngineStreamEvent::PermissionRequest(call) => ScopedEvent::PermissionRequest(call),
            EngineStreamEvent::Scoped(_) => return receive(event),
            _ => return Promise::resolved(()),
        };
        receive(within(&scope, event))
    })
}

impl Adapter {
    pub(super) fn job_owner(&self, session_id: &str, job_id: &str) -> Option<Rc<Claim>> {
        self.job_owners.borrow().get(session_id)?.get(job_id).cloned()
    }

    fn forget_job_owner(&self, session_id: &str, job_id: &str) {
        if let Some(owners) = self.job_owners.borrow_mut().get_mut(session_id) {
            owners.remove(job_id);
        }
    }

    pub(super) async fn handle_jobs(&self, payload: &Value) -> Res {
        let Some(session_id) = payload.str_prop("sessionId").filter(|id| !id.is_empty()) else { return Ok(()) };
        let Some(listed) = payload.arr_prop("jobs") else { return Ok(()) };
        let mut current = IndexMap::new();
        for job in listed.iter().filter_map(Job::of) {
            current.insert(job.id.clone(), Rc::new(job));
        }
        // The legacy list has neither the call still waiting for a command
        // nor its log lifecycle. Only job/settled can end a logged job.
        let previous = {
            let mut sessions = self.jobs.borrow_mut();
            let previous = sessions.entry(session_id.to_owned()).or_default();
            for job in previous.values().filter(|job| job.logged) {
                current.insert(job.id.clone(), job.clone());
            }
            std::mem::replace(previous, current.clone())
        };
        let active_owner = self.active_claim_for_session(session_id);
        for job in current.values().filter(|job| !job.logged) {
            let prior = previous.get(&job.id);
            if job.is_live() && prior.is_none() {
                if let Some(owner) = &active_owner {
                    self.job_owners.borrow_mut().entry(session_id.to_owned()).or_default().insert(job.id.clone(), owner.clone());
                    self.emit_background_job_started(session_id, owner, job).await?;
                }
            } else if let Some(owner) = self.job_owner(session_id, &job.id) {
                if job.is_live() {
                    self.track_live_background_job(session_id, &owner, &job.id);
                } else if prior.is_some_and(|prior| prior.is_live()) {
                    self.emit_background_job_finished(session_id, &owner, job).await?;
                    self.forget_job_owner(session_id, &job.id);
                }
            }
        }
        for prior in previous.values().filter(|prior| prior.is_live() && !current.contains_key(&prior.id)) {
            if let Some(owner) = self.job_owner(session_id, &prior.id) {
                let gone = Job { status: "completed".to_owned(), ..(**prior).clone() };
                self.emit_background_job_finished(session_id, &owner, &gone).await?;
                self.forget_job_owner(session_id, &prior.id);
            }
        }
        let mut owners = self.job_owners.borrow_mut();
        if owners.get(session_id).is_some_and(|owners| owners.is_empty()) {
            owners.remove(session_id);
        }
        drop(owners);
        if let Some(pending) = self.pending(session_id).filter(|pending| pending.is_only_waiting_for_review()) {
            self.wait_for_background_review(&pending);
        }
        Ok(())
    }

    fn track_live_background_job(&self, session_id: &str, owner: &Claim, job_id: &str) {
        if let Some(pending) = self.pending_for_claim(session_id, owner) {
            pending.live_jobs.borrow_mut().insert(job_id.to_owned());
            self.note_turn_activity(&pending);
        }
    }

    async fn emit_background_job_started(&self, session_id: &str, owner: &Claim, job: &Job) -> Res {
        let Some(target) = self.target_for_claim(session_id, owner) else { return Ok(()) };
        if let Target::Turn(pending) = &target {
            pending.saw_background.set(true);
            pending.needs_background_review.set(true);
            self.track_live_background_job(session_id, owner, &job.id);
        }
        let started = EngineStreamEvent::BackgroundTaskStarted {
            origin: None,
            task_id: job.id.clone(),
            tool_use_id: None,
            session_id: Some(session_id.to_owned()),
            description: Some(job.label.clone()),
        };
        self.emit_to(&target, started).await
    }

    pub(super) async fn emit_background_job_finished(&self, session_id: &str, owner: &Claim, job: &Job) -> Res {
        let finished = EngineStreamEvent::BackgroundTaskFinished {
            origin: None,
            task_id: job.id.clone(),
            session_id: Some(session_id.to_owned()),
            status: Some(job.status.clone()),
            summary: job.detail.clone(),
            output_file: None,
        };
        if let Some(target) = self.target_for_claim(session_id, owner) {
            if let Target::Turn(pending) = &target {
                pending.live_jobs.borrow_mut().remove(&job.id);
                pending.needs_background_review.set(true);
                self.note_turn_activity(pending);
            }
            return self.emit_to(&target, finished).await;
        }
        // Lifecycle bookkeeping must outlive a cancelled foreground turn. The
        // event is not rendered, but the service restart guard needs it to pair
        // off the earlier background_task_started marker.
        match deliver(owner.on_engine_event.as_ref(), finished) {
            Some(delivery) => delivery.await,
            None => Ok(()),
        }
    }

    /// Every shell command is a job, also the one its call waits for.
    pub(super) async fn handle_job_event(&self, session_id: &str, data: &Value, registered: bool) -> Res {
        let Some(job) = Job::logged(data, registered) else { return Ok(()) };
        let Some(job) = self.note_logged_job(session_id, job, data, registered) else { return Ok(()) };
        if registered {
            let owner = match self.active_claim_for_session(session_id) {
                Some(claim) if claim.owner == Owner::Background => self.background_turn(session_id).map(|background| background.origin.clone()),
                claim => claim,
            };
            if let Some(owner) = owner {
                self.job_owners.borrow_mut().entry(session_id.to_owned()).or_default().insert(job.id.clone(), owner);
            }
            if job.call_id.is_some() {
                return Ok(());
            }
        }
        self.report_logged_job(session_id, &job, None).await
    }

    /// `None`: the end of a command its call has waited for.
    fn note_logged_job(&self, session_id: &str, mut job: Job, data: &Value, registered: bool) -> Option<Rc<Job>> {
        let mut sessions = self.jobs.borrow_mut();
        let jobs = sessions.entry(session_id.to_owned()).or_default();
        let known = jobs.get(&job.id);
        job.call_id = if registered {
            data.prop("toolCall").and_then(|call| call.str_prop("rootCallId")).filter(|id| !id.is_empty()).map(str::to_owned)
        } else {
            known.and_then(|known| known.call_id.clone())
        };
        if !registered && (job.call_id.is_some() || known.is_none()) {
            jobs.shift_remove(&job.id);
            self.forget_job_owner(session_id, &job.id);
            return None;
        }
        let job = Rc::new(job);
        jobs.insert(job.id.clone(), job.clone());
        if !registered {
            let excess = jobs.len().saturating_sub(MAX_ENDED_JOBS_PER_SESSION);
            let oldest: Vec<_> = jobs.values().filter(|old| !old.is_live()).take(excess).map(|old| old.id.clone()).collect();
            for id in &oldest {
                jobs.shift_remove(id);
                self.forget_job_owner(session_id, id);
            }
        }
        Some(job)
    }

    /// A call has returned and what it started still runs: from here on it is
    /// background work.
    pub(super) async fn leave_jobs_in_background(&self, session_id: &str, data: &Value) -> Res {
        let jobs: Vec<_> = self.jobs_of(session_id).into_iter().filter(|job| job.call_id.is_some()).collect();
        if jobs.is_empty() {
            return Ok(());
        }
        // A failed call ends its command itself; that end is still on its way.
        let mut returned = tool_results(data, &IndexMap::new(), session_id);
        returned.retain(|result| result.is_error != Some(true));
        for job in jobs.into_iter().filter(|job| returned.iter().any(|result| result.tool_use_id == job.call_id)) {
            let left = Rc::new(Job { call_id: None, ..(*job).clone() });
            if let Some(jobs) = self.jobs.borrow_mut().get_mut(session_id) {
                jobs.insert(left.id.clone(), left.clone());
            }
            self.report_logged_job(session_id, &left, job.call_id.clone()).await?;
        }
        Ok(())
    }

    /// The turn goes on or ends without waiting for the job, as with a
    /// background shell of the other engines.
    async fn report_logged_job(&self, session_id: &str, job: &Job, tool_use_id: Option<String>) -> Res {
        let Some(owner) = self.job_owner(session_id, &job.id) else { return Ok(()) };
        let (origin, task_id, session) = (Some(Origin::Bound), job.id.clone(), Some(session_id.to_owned()));
        let event = if job.is_live() {
            let description = Some(job.label.clone());
            EngineStreamEvent::BackgroundTaskStarted { origin, task_id, tool_use_id, session_id: session, description }
        } else {
            let (status, summary) = (Some(job.status.clone()), job.detail.clone());
            EngineStreamEvent::BackgroundTaskFinished { origin, task_id, session_id: session, status, summary, output_file: None }
        };
        self.deliver_to_owner(session_id, &owner, event).await
    }

    /// The Harness answers a job that ended after its turn in a turn of its own,
    /// whose first input is the notice.
    pub(super) fn start_job_turn(&self, session_id: &str, notice: &str) {
        let Some(job) = self.jobs_of(session_id).into_iter().find(|job| notice.contains(&job.id)) else { return };
        let Some(origin) = self.job_owner(session_id, &job.id) else { return };
        self.start_background_turn(session_id, (&job.id, &job.label, &job.status), &origin, false);
    }

    /// `(id, label, status)`
    pub(super) fn start_background_turn(&self, session_id: &str, task: (&str, &str, &str), origin: &Rc<Claim>, goal_active: bool) {
        let Some(turn) = self.open_turn(session_id) else { return };
        if self.routing.borrow().get(session_id).is_some_and(|routing| routing.owners.contains_key(&turn)) {
            return;
        }
        let Some(receive) = origin.on_engine_event.clone() else { return };
        let background = match self.background_turn(session_id) {
            Some(background) => {
                drop(background.watcher.final_text.take());
                background
            }
            None => {
                let label = head16(task.1, 500).to_owned();
                let scope = RunScope { id: hash::uuid(), kind: ScopeKind::Background, parent_id: None, parent_call_id: None, label: Some(label.clone()) };
                let sink = background_sink(receive, scope.clone());
                let (workspace, approve) = (origin.workspace.clone(), origin.on_approval_request.clone());
                let background = Rc::new(BackgroundTurn {
                    watcher: Rc::new(GoalWatcher::new(Owner::Background, session_id, workspace, Some(sink), approve)),
                    scope,
                    task_id: task.0.to_owned(),
                    label,
                    status: RefCell::new(task.2.to_owned()),
                    goal_active: Cell::new(goal_active),
                    started_at: now_ms(),
                    origin: origin.clone(),
                });
                self.background_turns.borrow_mut().insert(session_id.to_owned(), background.clone());
                background
            }
        };
        // What outlives this turn goes to the receiver itself.
        let origin = &background.origin;
        let claim = Claim {
            owner: Owner::Background,
            id: background.watcher.claim.id.clone(),
            on_engine_event: origin.on_engine_event.clone(),
            on_approval_request: origin.on_approval_request.clone(),
            workspace: origin.workspace.clone(),
        };
        self.with_routing(session_id, |routing| {
            routing.owners.insert(turn, Owner::Background);
            routing.claims.insert(turn, Rc::new(claim));
            routing.pending_starts.remove(&turn);
        });
    }

    pub(super) fn has_background_goal(&self, session_id: &str) -> bool {
        self.background_turn(session_id).is_some_and(|background| background.goal_active.get())
    }

    /// A goal the App did not set goes on in turns nobody waits for. They belong
    /// to the run in which the model set it.
    pub(super) async fn handle_goal_change(&self, session_id: &str, data: &Value) {
        let goal = data.prop("goal").unwrap_or(NOTHING);
        let phase = goal.str_prop("phase");
        if let (Some("active"), Some(id)) = (phase, goal.str_prop("id").filter(|id| !id.is_empty())) {
            if let Some(origin) = self.active_claim_for_session(session_id).filter(|claim| claim.owner == Owner::Foreground) {
                let label = goal.str_prop("objective").unwrap_or(id).to_owned();
                self.model_goals.borrow_mut().insert(session_id.to_owned(), Rc::new(ModelGoal { id: id.to_owned(), label, origin }));
            }
            return;
        }
        self.model_goals.borrow_mut().remove(session_id);
        let Some(background) = self.background_turn(session_id).filter(|background| background.goal_active.get()) else { return };
        background.goal_active.set(false);
        let status = match phase {
            Some("complete") => "completed",
            Some("blocked") => "failed",
            _ => "killed",
        };
        background.status.replace(status.to_owned());
        if self.active_claim_for_session(session_id).is_some_and(|claim| claim.id == background.watcher.claim.id) {
            return; // Its last turn still speaks.
        }
        self.finish_background_turn(session_id, if status == "killed" { BackgroundEnd::Aborted } else { BackgroundEnd::Completed }).await;
    }

    pub(super) async fn finish_background_turn(&self, session_id: &str, end: BackgroundEnd) {
        let Some(background) = self.background_turns.borrow_mut().shift_remove(session_id) else { return };
        let BackgroundTurn { watcher, scope, origin, .. } = &*background;
        watcher.settled.set(true);
        watcher.abort.abort();
        let text = watcher.final_text.take().filter(|text| !trim(text).is_empty()).unwrap_or_default();
        let status = match end {
            BackgroundEnd::Completed | BackgroundEnd::Merged => "done",
            BackgroundEnd::Aborted => "stopped",
            BackgroundEnd::Failed => "error",
            BackgroundEnd::Lost => "unknown",
        };
        let notification = TaskNotification {
            scope_id: Some(scope.id.clone()),
            origin: Some(Origin::Bound),
            session_id: Some(session_id.to_owned()),
            task_id: Some(background.task_id.clone()),
            summary: Some(background.label.clone()),
            status: Some(if end == BackgroundEnd::Failed { "failed".to_owned() } else { background.status.take() }),
            reason: text.is_empty().then(|| if end == BackgroundEnd::Lost { "engine_exit" } else { "no_result" }.to_owned()),
            note: match end {
                BackgroundEnd::Aborted => Some("review_interrupted".to_owned()),
                BackgroundEnd::Failed => Some("review_failed".to_owned()),
                _ => None,
            },
            // The user's own message joined this turn, whose answer now belongs to that message.
            suppress_user_delivery: (end == BackgroundEnd::Merged).then_some(true),
            text,
            ..TaskNotification::default()
        };
        let told = async {
            let sink = origin.on_engine_event.as_ref();
            for event in
                [within(scope, ScopedEvent::ScopeStatus { status: status.to_owned(), text: None }), EngineStreamEvent::TaskNotification(Box::new(notification))]
            {
                if let Some(delivery) = deliver(sink, event) {
                    delivery.await?;
                }
            }
            Ok(())
        };
        // The receiver reports its own delivery failures. The session goes on.
        let _: Res = told.await;
    }

    pub(super) async fn close_process_local_jobs_after_host_restart(&self) {
        let (sessions, owners) = (self.jobs.take(), self.job_owners.take());
        let background: Vec<_> = self.background_turns.borrow().keys().cloned().collect();
        for session_id in background {
            self.finish_background_turn(&session_id, BackgroundEnd::Lost).await;
        }
        for (session_id, jobs) in sessions {
            for job in jobs.into_values() {
                let owner = owners.get(&session_id).and_then(|owners| owners.get(&job.id));
                let Some(owner) = owner.filter(|_| job.is_live() && job.call_id.is_none()) else { continue };
                let lost = Job {
                    status: "failed".to_owned(),
                    detail: Some("DeepSeek Harness restarted before the background job reported completion".to_owned()),
                    finished_at: Some(now_ms() as f64),
                    ..(*job).clone()
                };
                if let Err(error) = self.emit_background_job_finished(&session_id, owner, &lost).await {
                    match self.target_for_claim(&session_id, owner) {
                        Some(Target::Turn(pending)) => self.settle_failure(&pending, error),
                        Some(Target::Goal(watcher)) => self.reject_goal_watcher(&watcher, error),
                        None => {}
                    }
                }
            }
        }
    }
}
