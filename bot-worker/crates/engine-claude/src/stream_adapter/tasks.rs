//! The host's view of native tasks and sessions: lists, stops, restarts, history.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use indexmap::IndexMap;
use tb_engine_api::{
    ControlOutcome, EngineTask, HistoryBlocked, HistoryChange, HistoryRejection, HistoryResult, HistoryState, HistoryStateInput, RestartOptions,
    RestartOutcome, TaskControlResult, TaskSnapshot, TaskStatus,
};
use tb_engine_kit::engine_session_restart::{RestartProcess, Step, observe_engine_process_exit};
use tb_engine_kit::task_input::{bind_engine_task, task_event_input};
use tb_engine_kit::turn_cancellation::APP_STOP_PROCESS_GRACE_MS;
use tb_js::hash::uuid;
use tb_js::string::{head16, trim};
use tb_js::{Map, Promise, Res, Value, json, re};
use tb_state::logical_session::is_logical_session_id;

use super::ClaudeStreamAdapter;
use super::types::*;
use crate::clock::now_ms;
use crate::history::{BlockedFn, ClaudeForkInput, ClaudeHistoryHelper, ClaudeHistoryStateInput, claude_fork_history, claude_history_state};
use crate::kill::{KillOptions, kill_process_tree};
use crate::native_control::{ClaudeNativeTask, is_rejected_control};
use crate::side_question::resolve_claude_config_dir;

/// The shared bound of a task list.
const MAX_LISTED_TASKS: usize = 128;

fn task_result(outcome: ControlOutcome, reason: Option<&str>) -> TaskControlResult {
    TaskControlResult { outcome, reason: reason.map(str::to_owned) }
}

fn stale() -> TaskControlResult {
    task_result(ControlOutcome::Rejected, Some("stale"))
}

/// Who a listed task belongs to; a subagent's own tool calls belong to
/// whoever owns that subagent.
struct Owners<'a> {
    adapter: &'a ClaudeStreamAdapter,
    worker: &'a Worker,
    all: &'a IndexMap<String, ClaudeNativeTask>,
    known: RefCell<HashMap<String, &'static str>>,
}

impl Owners<'_> {
    fn of(&self, task: &ClaudeNativeTask, depth: u8) -> &'static str {
        if let Some(known) = self.known.borrow().get(&task.task_id) {
            return known;
        }
        let tracked = self.worker.task(&task.task_id);
        let parent = task.parent_task_id.as_ref().filter(|_| tracked.is_none() && depth < 8).and_then(|parent| self.all.get(parent));
        let owner = match (parent, tracked) {
            (Some(parent), _) => self.of(parent, depth + 1),
            (None, Some(tracked)) if tracked.borrow().is_bound() => "bound",
            (None, None) if !task.background && self.adapter.active_pending_turn(self.worker).is_some() => "bound",
            _ => "unattributed",
        };
        self.known.borrow_mut().insert(task.task_id.clone(), owner);
        owner
    }
}

impl ClaudeStreamAdapter {
    /// What this adapter itself has going on in the session, its own end included. Synchronous: asked again right before a fork starts.
    pub(super) fn history_block(&self, session_id: &str) -> Option<HistoryBlocked> {
        // A retired adapter starts nothing, whatever its sessions look like.
        if self.is_destroyed() {
            return Some(HistoryBlocked::NotReady);
        }
        let worker = self.worker(session_id).filter(|worker| !worker.retired.get())?;
        if worker.goal.armed.get() {
            return Some(HistoryBlocked::GoalActive);
        }
        if worker.pending_turn.borrow().is_some()
            || worker.continuation_turn.borrow().is_some()
            || worker.discussion_answer.borrow().is_some()
            || worker.stop_fence.borrow().is_some()
            || worker.native_turn_open.get()
        {
            return Some(HistoryBlocked::Busy);
        }
        self.worker_has_pending_work(&worker).then_some(HistoryBlocked::BackgroundWork)
    }

    /// A history helper call belongs to no worker, so nothing else would wait for or end it.
    async fn track_history_run<T: Clone + 'static>(&self, run: impl Future<Output = T> + 'static) -> Res<T> {
        let run = Promise::start(async move { Ok(run.await) });
        let id = self.history_run_sequence.get() + 1;
        self.history_run_sequence.set(id);
        let watched = run.clone();
        let done = Promise::start(async move { watched.await.map(drop) });
        self.history_runs.borrow_mut().insert(id, done);
        let result = run.await;
        self.history_runs.borrow_mut().shift_remove(&id);
        result
    }

    fn advance_live_worker(&self, session_id: &str) {
        if let Some(worker) = self.worker(session_id).filter(|worker| !worker.retired.get()) {
            self.advance_task_notification_queue(&worker);
        }
    }

    /// The helper and the project directory to look in; without either, no history is offered.
    fn history_source(&self, workspace_override: Option<&str>) -> Option<(ClaudeHistoryHelper, String)> {
        let workspace = workspace_override.or(self.options.workspace_path.as_deref());
        self.history_helper.clone().zip(filled(workspace).map(str::to_owned))
    }

    fn blocked_fn(&self, session_id: &str) -> BlockedFn {
        let (this, session_id) = (self.clone(), session_id.to_owned());
        Rc::new(move || this.history_block(&session_id))
    }

    pub(super) fn history_preview(&self, session_id: &str, workspace_override: Option<&str>) -> HistoryState {
        let native = re!(r"^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$", "i").test(session_id);
        if !native || self.is_destroyed() || self.history_source(workspace_override).is_none() {
            return HistoryState { blocked: Some(HistoryBlocked::NotReady), ..HistoryState::default() };
        }
        self.advance_live_worker(session_id);
        HistoryState { fork: Some((true, true)), rewind: None, head: None, blocked: self.history_block(session_id) }
    }

    pub(super) async fn history_state(&self, session_id: &str, input: HistoryStateInput) -> Res<HistoryState> {
        if is_logical_session_id(session_id) || self.is_destroyed() {
            return Ok(HistoryState { blocked: Some(HistoryBlocked::NotReady), ..HistoryState::default() });
        }
        self.advance_live_worker(session_id);
        let Some((helper, workspace)) = self.history_source(input.workspace_override.as_deref()) else { return Ok(HistoryState::default()) };
        let inspection = ClaudeHistoryStateInput {
            helper,
            env: (*self.child_env).clone(),
            session_id: session_id.to_owned(),
            workspace,
            blocked: self.blocked_fn(session_id),
            signal: input.signal,
            lifetime: Some(self.history_abort.signal()),
        };
        if !input.allow_cached {
            return self.track_history_run(claude_history_state(inspection)).await;
        }
        let this = self.clone();
        let read = async move {
            let home = resolve_claude_config_dir(&this.child_env, this.options.platform);
            this.history_reads.read(&home, inspection).await
        };
        self.track_history_run(read).await
    }

    pub(super) async fn fork(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        if tb_engine_api::is_aborted(input.signal.as_ref()) {
            return Ok(HistoryResult::rejected(HistoryRejection::Cancelled));
        }
        if is_logical_session_id(session_id) {
            return Ok(HistoryResult::rejected(HistoryRejection::NotReady));
        }
        self.advance_live_worker(session_id);
        let Some((helper, workspace)) = self.history_source(input.workspace_override.as_deref()) else {
            return Ok(HistoryResult::rejected(HistoryRejection::Unsupported));
        };
        // A retired adapter is refused by history_block(), which is asked before anything else and again before the fork.
        let fork = claude_fork_history(ClaudeForkInput {
            helper,
            env: (*self.child_env).clone(),
            session_id: session_id.to_owned(),
            workspace,
            blocked: self.blocked_fn(session_id),
            anchor: input.anchor,
            expected_head: input.expected_head,
            signal: input.signal,
            lifetime: Some(self.history_abort.signal()),
        });
        self.track_history_run(fork).await
    }

    /// Read the same native lifecycle that protects idle workers. Do not query
    /// CLI state, start a turn, expire tasks or publish cards during a drain read.
    pub(super) fn pending_native_work(&self) -> bool {
        self.pending_event_deliveries.get() > 0
            || !self.history_runs.borrow().is_empty()
            || self.distinct_workers().iter().any(|worker| !worker.retired.get() && self.worker_has_pending_work(worker))
    }

    pub(super) fn worker_has_pending_work(&self, worker: &Worker) -> bool {
        let now = now_ms();
        let fresh = |task: &TaskRef| now - task.borrow().last_seen_at < self.task_notification_start_grace_ms;
        worker.pending_turn.borrow().is_some()
            || worker.continuation_turn.borrow().is_some()
            || worker.discussion_answer.borrow().is_some()
            || worker.stop_fence.borrow().is_some()
            || worker.running_task_count() > 0
            || self.unstarted_background_calls(worker).iter().any(fresh)
            || self.task_notification_turn_busy(worker)
            || worker.queued_task_notifications.borrow().iter().any(|queued| queued.review_turn || fresh(&queued.entry))
            || !worker.task_notification_waiters.borrow().is_empty()
            || worker.scoped.has_pending_deliveries()
    }

    /// The message that started a task, through the subagents above it.
    pub(super) fn task_source_input(&self, worker: &Worker, task: &ClaudeNativeTask, depth: u8) -> Option<String> {
        if let Some(tracked) = worker.task(&task.task_id) {
            let tracked = tracked.borrow();
            if tracked.turn_id.is_some() {
                return task_event_input(tracked.on_engine_event.as_ref());
            }
        }
        let parent = worker.control.task(filled(task.parent_task_id.as_deref())?)?;
        if depth < 8 { self.task_source_input(worker, &parent, depth + 1) } else { None }
    }

    /// Live and recently ended native tasks of this session's worker.
    pub(super) fn task_snapshot(&self, session_id: &str) -> TaskSnapshot {
        let Some(worker) = self.worker(session_id).filter(|worker| !worker.retired.get()) else {
            return TaskSnapshot { supported: true, ..TaskSnapshot::default() };
        };
        fn last(tasks: Vec<ClaudeNativeTask>, count: usize) -> Vec<ClaudeNativeTask> {
            let skipped = tasks.len().saturating_sub(count);
            tasks.into_iter().skip(skipped).collect()
        }
        // Shared bound: every live task first, then the most recent ended ones.
        let live = last(worker.control.list_tasks(), MAX_LISTED_TASKS);
        let ended = last(worker.control.ended_tasks(), MAX_LISTED_TASKS - live.len());
        let all: IndexMap<String, ClaudeNativeTask> = ended.iter().chain(&live).map(|task| (task.task_id.clone(), task.clone())).collect();
        let live_ids: HashSet<&str> = live.iter().map(|task| task.task_id.as_str()).collect();
        {
            let tasks = worker.background_tasks.borrow();
            let mut token_by_task = worker.token_by_task.borrow_mut();
            worker.task_tokens.borrow_mut().retain(|_, task_id| {
                let known = all.contains_key(task_id) || tasks.contains_key(task_id);
                if !known {
                    token_by_task.shift_remove(task_id);
                }
                known
            });
        }
        let owners = Owners { adapter: self, worker: &worker, all: &all, known: RefCell::default() };
        let view = |task: &ClaudeNativeTask| {
            let running = live_ids.contains(task.task_id.as_str());
            let parent = filled(task.parent_task_id.as_deref()).filter(|parent| all.contains_key(*parent));
            let parent_id = parent.map(|parent| self.task_token(&worker, parent));
            let label = [Some(task.description.as_str()), task.subagent_type.as_deref()].into_iter().find_map(filled).unwrap_or(task.kind);
            let view = EngineTask {
                label: label.to_owned(),
                kind: match task.kind {
                    "agent" => "subagent",
                    "bash" => "shell",
                    _ => "unknown",
                }
                .to_owned(),
                status: if running { TaskStatus::Running } else { task.ended.unwrap_or(TaskStatus::Unknown) },
                can_stop: running,
                started_at: Some(task.started_at as f64),
                progress: task.progress.clone().filter(|progress| !progress.is_empty()),
                parent_id,
                owner: Some(owners.of(task, 0).to_owned()),
                ..background_task(self.task_token(&worker, &task.task_id), if task.background { "background" } else { "foreground" }, task.updated_at)
            };
            bind_engine_task(view, self.task_source_input(&worker, task, 0).as_deref())
        };
        // What an App stop of the running turn also ends: the native interrupt ends
        // background subagents; the bounded process stop (no capability) ends all.
        let recovery = worker.fence().filter(|fence| fence.unconfirmed.get()).and_then(|fence| fence.recovery_token.read());
        TaskSnapshot {
            supported: true,
            tasks: ended.iter().chain(&live).map(view).collect(),
            foreground_stop_scope: Some(if self.soft_stop_ready(&worker) { "subagents" } else { "all" }.to_owned()),
            recovery: recovery.map(|token| json!({ "token": token, "reason": "stop_unconfirmed" })),
            swarm: None,
        }
    }

    pub(super) fn restart_impact(&self, session_id: &str) -> Vec<EngineTask> {
        let worker = self.worker(session_id);
        let tasks = self.task_snapshot(session_id).tasks;
        let mut impact: Vec<EngineTask> = tasks.iter().filter(|task| task.mode == "background" && task.status == TaskStatus::Running).cloned().collect();
        let Some(worker) = worker.filter(|worker| !worker.retired.get()) else { return impact };
        let tokens = worker.task_tokens.read();
        let reported: HashMap<&String, &EngineTask> = tasks.iter().filter_map(|task| Some((tokens.get(&task.id)?, task))).collect();
        let tracked: Vec<(String, TaskRef)> = worker.background_tasks.borrow().iter().map(|(id, task)| (id.clone(), task.clone())).collect();
        for (task_id, task) in tracked {
            let native = reported.get(&task_id);
            if worker.finished_background_task_ids.borrow().contains(&task_id)
                || native.is_some_and(|native| native.status != TaskStatus::Running || native.mode == "background")
            {
                continue;
            }
            // Older task_started receipts can be classified as foreground by the
            // native list, even though the adapter already tracked them as background.
            let task = task.borrow();
            let summary = task.meta.summary.as_deref().map(trim);
            let label = filled(summary).or_else(|| filled(native.map(|native| native.label.as_str()))).unwrap_or("Claude background task");
            impact.push(EngineTask {
                label: head16(label, 500).to_owned(),
                kind: native.map_or("unknown", |native| native.kind.as_str()).to_owned(),
                ..background_task(self.task_token(&worker, &task_id), "background", task.last_seen_at)
            });
        }
        impact
    }

    /// Native `stop_task` for one task token of this session's current worker.
    /// Its completion notification keeps the existing owner-bound delivery path.
    pub(super) async fn stop_native_task(&self, session_id: &str, token: &str, source_input_id: Option<&str>) -> TaskControlResult {
        let Some(worker) = self.worker(session_id).filter(|worker| !worker.retired.get()) else { return stale() };
        let task_id = worker.task_tokens.borrow().get(token).cloned();
        // Unknown, foreign, rebuilt-worker or already-ended tokens never reach Claude.
        let Some(task) = task_id.and_then(|task_id| worker.control.task(&task_id)) else { return stale() };
        let source = filled(source_input_id);
        if source.is_some() && self.task_source_input(&worker, &task, 0).as_deref() != source {
            return stale();
        }
        let fields = Map::from_iter([("task_id".to_owned(), Value::from(task.task_id))]);
        match worker.control.request("stop_task", fields, CLAUDE_TASK_STOP_ACK_TIMEOUT_MS).await {
            Ok(_) => task_result(ControlOutcome::Accepted, None),
            Err(error) if is_rejected_control(&error) && re!("not supported|unknown|unrecognized", "i").test(error.message()) => {
                task_result(ControlOutcome::Rejected, Some("unsupported"))
            }
            Err(error)
                if is_rejected_control(&error)
                    && re!("is not running|already finished|been stopped|never this session|not found", "i").test(error.message()) =>
            {
                stale()
            }
            Err(_) => task_result(ControlOutcome::Unknown, Some("uncertain")),
        }
    }

    /// Explicit recovery from an unconfirmed stop. Only the exact token of this
    /// session's current worker and its current unconfirmed fence is accepted, so
    /// a stale token can never reach a replacement worker or a later fence.
    /// `accepted` means the forced process-tree stop was issued, not that the
    /// process has already exited; outstanding background tasks are then
    /// terminalized as interrupted by the worker's close handling.
    pub(super) fn recover(&self, session_id: &str, token: &str) -> TaskControlResult {
        let Some(worker) = self.worker(session_id).filter(|worker| !worker.retired.get()) else { return stale() };
        let confirmed =
            worker.fence().is_some_and(|fence| fence.unconfirmed.get() && filled(fence.recovery_token.borrow().as_deref()).is_some_and(|known| known == token));
        if !confirmed {
            return stale();
        }
        self.force_stop_worker(&worker);
        task_result(ControlOutcome::Accepted, None)
    }

    pub(super) fn restart(&self, session_id: &str, options: RestartOptions) -> Promise<RestartOutcome> {
        let worker = self.worker(session_id).filter(|worker| !worker.retired.get() && self.session_restarts.exiting(session_id).is_none());
        let process = worker.map(|worker| {
            let this = self.clone();
            RestartProcess {
                exited: observe_engine_process_exit(&worker.child),
                stop: Rc::new(move || {
                    let stopped = if worker.retired.get() {
                        Some(kill_process_tree(worker.child.pid(), KillOptions::grace(APP_STOP_PROCESS_GRACE_MS)))
                    } else {
                        this.force_stop_worker(&worker)
                    };
                    Box::pin(async move {
                        match stopped {
                            Some(stopped) => stopped.await,
                            None => Ok(()),
                        }
                    })
                }),
            }
        });
        let before_stop = options.before_stop.map(|step| -> Step { Box::new(move || Box::pin(async move { step().await.map(drop) })) });
        self.session_restarts.close(session_id, process, before_stop)
    }

    fn task_token(&self, worker: &Worker, task_id: &str) -> String {
        if let Some(token) = worker.token_by_task.borrow().get(task_id) {
            return token.clone();
        }
        let token = uuid();
        worker.token_by_task.borrow_mut().insert(task_id.to_owned(), token.clone());
        worker.task_tokens.borrow_mut().insert(token.clone(), task_id.to_owned());
        token
    }
}

/// A running task the host cannot stop, with nothing else known about it.
fn background_task(id: String, mode: &str, updated_at: i64) -> EngineTask {
    EngineTask {
        id,
        label: String::new(),
        kind: "unknown".to_owned(),
        mode: mode.to_owned(),
        status: TaskStatus::Running,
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
