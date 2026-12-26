//! The task list of a conversation: its sub-agents and background jobs.
use std::collections::HashSet;
use std::rc::Rc;

use tb_engine_api::{ControlOutcome, EngineTask, StopBackground, StopBackgroundResult, TaskControlResult, TaskSnapshot, TaskStatus};
use tb_engine_kit::task_input::{bind_engine_task, task_event_input};
use tb_js::json::ValueExt;
use tb_js::string::head16;
use tb_js::{Res, json, re, time};

use super::Adapter;
use super::parse::Job;
use super::state::{BackgroundTurn, Subagent};
use crate::clock::now_ms;
use crate::deepseek_harness_protocol::RPC_ERROR;

const MAX_TASKS: usize = 128;
const BACKGROUND_STOP_TIMEOUT_MS: i64 = 5000;

fn job_key(job: &Job) -> String {
    format!("job:{}", job.id)
}

fn goal_key(goal: &BackgroundTurn) -> String {
    format!("goal:{}", goal.watcher.claim.id)
}

/// `rows.slice(-room)`, and less room for the next.
fn keep_last<T>(mut rows: Vec<T>, room: &mut usize) -> Vec<T> {
    let kept = rows.split_off(rows.len().saturating_sub(*room));
    *room -= kept.len();
    kept
}

fn owner(is_bound: bool) -> Option<String> {
    Some(if is_bound { "bound" } else { "unattributed" }.to_owned())
}

fn control(outcome: ControlOutcome, reason: Option<&str>) -> TaskControlResult {
    TaskControlResult { outcome, reason: reason.map(str::to_owned) }
}

impl Adapter {
    // session.cancel cannot name a turn. Between rounds (or while a
    // different turn owns the session) there is no safe cancellation.
    fn can_stop_goal(&self, session_id: &str, goal: &BackgroundTurn) -> bool {
        goal.goal_active.get()
            && self.pending(session_id).is_none()
            && self.watcher(session_id).is_none()
            && self.open_turn(session_id).and_then(|turn| self.claim_of_turn(session_id, turn)).is_some_and(|claim| claim.id == goal.watcher.claim.id)
    }

    pub(super) fn list_tasks(&self, session_id: &str) -> TaskSnapshot {
        let snapshot = |tasks| TaskSnapshot { supported: true, tasks, foreground_stop_scope: Some("subagents".to_owned()), recovery: None, swarm: None };
        if self.destroyed.get() {
            return snapshot(Vec::new());
        }
        self.prune_ended_subagents(session_id, now_ms());
        let (running_subs, ended_subs): (Vec<_>, Vec<_>) = self.subagents_of(session_id).into_iter().partition(|sub| sub.is_running());
        let (running_jobs, ended_jobs): (Vec<_>, Vec<_>) =
            self.jobs_of(session_id).into_iter().filter(|job| job.call_id.is_none()).partition(|job| job.is_live());
        // What still runs matters most; the newest of the rest fill the list.
        let mut room = MAX_TASKS;
        let running_subs = keep_last(running_subs, &mut room);
        let running_jobs = keep_last(running_jobs, &mut room);
        let ended_subs = keep_last(ended_subs, &mut room);
        let ended_jobs = keep_last(ended_jobs, &mut room);

        let visible_subs: HashSet<&str> = running_subs.iter().chain(&ended_subs).map(|sub| sub.child_id.as_str()).collect();
        let goal = self.background_turn(session_id).filter(|background| background.goal_active.get());
        let jobs = running_jobs.iter().chain(&ended_jobs).map(|job| job_key(job));
        let visible_jobs: HashSet<String> = jobs.chain(goal.iter().map(|goal| goal_key(goal))).collect();
        if let Some(tokens) = self.task_tokens.borrow_mut().get_mut(session_id) {
            let is_visible = |native_id: &str| visible_subs.contains(native_id) || visible_jobs.contains(native_id);
            tokens.by_token.retain(|_, native_id| is_visible(native_id));
            tokens.by_task.retain(|native_id, _| is_visible(native_id));
        }

        let subagent_task = |sub: &Rc<Subagent>| {
            let parent = sub.parent_subagent_id.as_deref().filter(|parent| visible_subs.contains(parent));
            let title = if sub.title().is_empty() { "Subagent" } else { sub.title() };
            let progress = sub.progress.borrow();
            let task = EngineTask {
                parent_id: parent.map(|parent| self.task_token(session_id, parent)),
                id: self.task_token(session_id, &sub.child_id),
                label: head16(title, 500).to_owned(),
                kind: "subagent".to_owned(),
                can_stop: sub.is_running(),
                started_at: Some(sub.started_at),
                updated_at: sub.updated_at.get() as f64,
                progress: progress.as_deref().filter(|progress| !progress.is_empty()).map(|progress| head16(progress, 2000).to_owned()),
                owner: owner(sub.owner_bound.get()),
                ..background_task(sub.status.get())
            };
            let sender = sub.owner().and_then(|owner| task_event_input(owner.on_engine_event.as_ref()));
            bind_engine_task(task, sender.as_deref())
        };
        let job_task = |job: &Rc<Job>| {
            let status = match job.status.as_str() {
                "running" | "stopping" => TaskStatus::Running,
                "completed" => TaskStatus::Done,
                "killed" => TaskStatus::Stopped,
                _ => TaskStatus::Error,
            };
            let claim = self.job_owner(session_id, &job.id);
            let task = EngineTask {
                id: self.task_token(session_id, &job_key(job)),
                label: head16(&job.label, 500).to_owned(),
                can_stop: job.is_live() && job.logged,
                kind: if matches!(job.kind.as_str(), "shell" | "bash") { "shell" } else { "unknown" }.to_owned(),
                started_at: Some(job.started_at),
                updated_at: job.finished_at.unwrap_or(job.started_at),
                progress: job.detail.as_deref().map(|detail| head16(detail, 2000).to_owned()),
                owner: owner(claim.is_some()),
                ..background_task(status)
            };
            let sender = claim.and_then(|claim| task_event_input(claim.on_engine_event.as_ref()));
            bind_engine_task(task, sender.as_deref())
        };
        let ended = ended_subs.iter().map(subagent_task).chain(ended_jobs.iter().map(job_task));
        let running = running_subs.iter().map(subagent_task).chain(running_jobs.iter().map(job_task));
        let goal_task = |goal: &Rc<BackgroundTurn>| {
            let task = EngineTask {
                id: self.task_token(session_id, &goal_key(goal)),
                label: goal.label.clone(),
                kind: "unknown".to_owned(),
                can_stop: self.can_stop_goal(session_id, goal),
                started_at: Some(goal.started_at as f64),
                updated_at: goal.started_at as f64,
                owner: owner(true),
                ..background_task(TaskStatus::Running)
            };
            bind_engine_task(task, task_event_input(goal.origin.on_engine_event.as_ref()).as_deref())
        };
        snapshot(ended.chain(running).chain(goal.iter().map(goal_task)).collect())
    }

    pub(super) async fn stop_task(&self, session_id: &str, task_id: &str, source_input_id: Option<&str>) -> TaskControlResult {
        let _operation = self.use_harness();
        if self.destroyed.get() {
            return control(ControlOutcome::Rejected, Some("not_ready"));
        }
        let stale = control(ControlOutcome::Rejected, Some("stale"));
        let native_id = self.task_tokens.borrow().get(session_id).and_then(|tokens| tokens.by_token.get(task_id).cloned());
        if let Some(job_id) = native_id.as_deref().and_then(|native_id| native_id.strip_prefix("job:")) {
            return self.stop_job(session_id, job_id, source_input_id).await;
        }
        if let Some(key) = native_id.as_deref().filter(|key| key.starts_with("goal:")) {
            let Some(goal) = self.background_turn(session_id) else { return stale };
            if key != goal_key(&goal) || !self.can_stop_goal(session_id, &goal) {
                return stale;
            }
            if let Some(source) = source_input_id.filter(|source| !source.is_empty())
                && task_event_input(goal.origin.on_engine_event.as_ref()).as_deref() != Some(source)
            {
                return stale;
            }
            let stopped = self.stop_background_work(session_id, StopBackground::default()).await;
            return match stopped {
                Ok(result) if result.stopped => control(ControlOutcome::Accepted, None),
                _ => control(ControlOutcome::Unknown, Some("uncertain")),
            };
        }
        let sub = native_id.and_then(|native_id| self.subagents_by_root.borrow().get(session_id)?.get(&native_id).cloned());
        let Some(sub) = sub.filter(|sub| sub.is_running()) else { return stale };
        if let Some(source) = source_input_id.filter(|source| !source.is_empty()) {
            let sender = sub.owner().and_then(|owner| task_event_input(owner.on_engine_event.as_ref()));
            if sender.as_deref() != Some(source) {
                return stale;
            }
        }
        let request = json!({ "childSessionId": sub.child_id });
        match self.gateway().request("subagents.interruptByUser", request, None).await {
            Ok(answer) if answer.bool_prop("accepted") == Some(true) => control(ControlOutcome::Accepted, None),
            Err(error)
                if error.is(RPC_ERROR)
                    && (re!("not supported|unknown|unrecognized|not found", "i").test(error.message()) || error.has_code("gateway/not-found")) =>
            {
                control(ControlOutcome::Rejected, Some("unsupported"))
            }
            Err(error) if error.is(RPC_ERROR) && re!("unauthorized|not running|already|closed|invalid", "i").test(error.message()) => stale,
            _ => control(ControlOutcome::Unknown, Some("uncertain")),
        }
    }

    async fn stop_job(&self, session_id: &str, job_id: &str, source_input_id: Option<&str>) -> TaskControlResult {
        let stale = control(ControlOutcome::Rejected, Some("stale"));
        let job = self.jobs.borrow().get(session_id).and_then(|jobs| jobs.get(job_id).cloned());
        if !job.is_some_and(|job| job.logged && job.is_live()) {
            return stale;
        }
        if let Some(source) = source_input_id.filter(|source| !source.is_empty()) {
            let sender = self.job_owner(session_id, job_id).and_then(|owner| task_event_input(owner.on_engine_event.as_ref()));
            if sender.as_deref() != Some(source) {
                return stale;
            }
        }
        match self.gateway().request("job.kill", json!({ "sessionId": session_id, "jobId": job_id }), None).await {
            Ok(answer) if answer.str_prop("outcome") == Some("requested") => control(ControlOutcome::Accepted, None),
            Ok(answer) if answer.str_prop("outcome") == Some("already-finished") => stale,
            Err(error) if error.is(RPC_ERROR) && error.has_code("job/not-found") => stale,
            _ => control(ControlOutcome::Unknown, Some("uncertain")),
        }
    }

    /// Ends the turn no message waits for: one the Harness started by itself, or
    /// one whose own Stop stayed unconfirmed.
    pub(super) async fn stop_background_work(&self, session_id: &str, input: StopBackground) -> Res<StopBackgroundResult> {
        let _operation = self.use_harness();
        let ended = |stopped| StopBackgroundResult { stopped, summary: None };
        let Some(turn) = self.open_turn(session_id) else { return Ok(ended(false)) };
        if input.scope == Some("swarm") || self.destroyed.get() || self.pending(session_id).is_some() || self.watcher(session_id).is_some() {
            return Ok(ended(false));
        }
        self.gateway().request("session.cancel", json!({ "sessionId": session_id }), None).await?;
        let deadline = now_ms() + BACKGROUND_STOP_TIMEOUT_MS;
        while now_ms() < deadline {
            if self.open_turn(session_id) != Some(turn) {
                return Ok(ended(true));
            }
            time::sleep(50).await;
        }
        Ok(ended(false))
    }

    /// The App never sees a native id, only a name for it.
    fn task_token(&self, session_id: &str, native_id: &str) -> String {
        let mut sessions = self.task_tokens.borrow_mut();
        let tokens = sessions.entry(session_id.to_owned()).or_default();
        if let Some(token) = tokens.by_task.get(native_id) {
            return token.clone();
        }
        let token = tb_js::hash::uuid();
        tokens.by_task.insert(native_id.to_owned(), token.clone());
        tokens.by_token.insert(token.clone(), native_id.to_owned());
        token
    }
}

/// What every task of this engine has in common.
fn background_task(status: TaskStatus) -> EngineTask {
    EngineTask {
        id: String::new(),
        label: String::new(),
        kind: String::new(),
        mode: "background".to_owned(),
        status,
        can_stop: false,
        started_at: None,
        updated_at: 0.0,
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
