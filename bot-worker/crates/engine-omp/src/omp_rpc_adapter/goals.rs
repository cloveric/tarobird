//! Native OMP Goal Mode (aligned with Codex thread goals, works across restarts).
use std::cell::{Cell, RefCell};

use tb_engine_api::{ClearGoal, EngineStreamEvent, GoalStatus, GoalWatchMode, SetGoal, ThreadGoal, ThreadGoalResponse, UpdateGoal, WatchGoal};
use tb_js::json::ValueExt;
use tb_js::time::sleep;
use tb_js::{AbortSignal, Deferred, JsError, Res, Value};

use super::types::{GoalWatcher, Worker, drop_pending_steers};
use super::wire::to_codex_thread_goal;
use super::*;
use crate::omp_rpc_client::{OmpRpcErrorDetails, omp_rpc_command_error};

const GOAL_WATCH_ABORTED: &str = "Goal watch aborted";

/// The goal inside a `goal` answer.
fn goal_in(session_id: &str, answer: &Value) -> Option<ThreadGoal> {
    to_codex_thread_goal(session_id, answer.prop("goal"), answer.prop("state"))
}

fn budget(tokens: Option<Option<u64>>) -> Option<u64> {
    tokens.flatten().filter(|tokens| *tokens > 0)
}

fn response(session_id: String, goal: Option<ThreadGoal>) -> ThreadGoalResponse {
    ThreadGoalResponse { goal, session_id: Some(session_id) }
}

fn paused(goal: ThreadGoal) -> ThreadGoal {
    ThreadGoal { status: GoalStatus::Paused, ..goal }
}

/// Reserve the session before starting or reconfiguring its process.
struct GoalChange<'a> {
    adapter: &'a OmpRpcAdapter,
    session: String,
}

impl Drop for GoalChange<'_> {
    fn drop(&mut self) {
        self.adapter.0.goal_changes.borrow_mut().shift_remove(&self.session);
    }
}

impl OmpRpcAdapter {
    pub(super) fn assert_goal_allows_message(&self, session: &str, compact: bool) -> Res {
        // An established goal accepts steering, never a manual compaction.
        if self.0.goal_changes.borrow().contains(session)
            || self
                .worker(session)
                .is_some_and(|worker| worker.goal_watcher.borrow().as_ref().is_some_and(|watcher| compact || !watcher.started.get() || watcher.settled.get()))
        {
            return Err(JsError::new(OMP_GOAL_BLOCKED));
        }
        Ok(())
    }

    fn reserve_goal_change(&self, session: &str, allow_watched: bool) -> Res<GoalChange<'_>> {
        if self.worker(session).is_some_and(|worker| worker.active_turn().is_some() || worker.message_turns.get() > 0) {
            return Err(JsError::new(OMP_GOAL_BLOCKED));
        }
        self.reserve_goal(session, allow_watched)
    }

    fn reserve_goal(&self, session: &str, allow_watched: bool) -> Res<GoalChange<'_>> {
        let busy =
            self.worker(session).is_some_and(|worker| worker.goal_watcher.borrow().as_ref().is_some_and(|watcher| !allow_watched || watcher.settled.get()));
        if busy || !self.0.goal_changes.borrow_mut().insert(session.to_owned()) {
            return Err(JsError::new(OMP_GOAL_BLOCKED));
        }
        Ok(GoalChange { adapter: self, session: session.to_owned() })
    }

    pub(super) async fn read_goal(self, session_id: String, workspace: Option<String>) -> Res<ThreadGoalResponse> {
        let worker = self.existing_worker(&session_id, workspace.as_deref(), None).await;
        let Some(worker) = worker.filter(|worker| worker.client.alive()) else { return Ok(ThreadGoalResponse::default()) };
        let answer = worker.client.goal("get", None, None).await?;
        worker.touch();
        let goal = goal_in(&session_id, &answer);
        Ok(response(session_id, goal))
    }

    async fn goal_change_worker<'a>(&'a self, session: &str, workspace: Option<&str>, allow_watched: bool) -> Res<(Worker, GoalChange<'a>)> {
        // Reserve before opening the session. A caller joining an existing startup
        // first validates its workspace, then checks whether the worker is free.
        let joining = self.0.starting.borrow().contains_key(session);
        let reservation = if joining { None } else { Some(self.reserve_goal_change(session, allow_watched)?) };
        let worker = self.get_or_start_worker(session, workspace, None, None, None, None).await?;
        let change = match reservation {
            Some(change) => change,
            None => self.reserve_goal_change(session, allow_watched)?,
        };
        Ok((worker, change))
    }

    pub(super) async fn create_goal(self, session_id: String, input: SetGoal) -> Res<ThreadGoalResponse> {
        let (worker, _change) = self.goal_change_worker(&session_id, input.workspace_override.as_deref(), false).await?;
        let answer = worker.client.goal("create", Some(&input.objective), budget(input.token_budget)).await?;
        worker.touch();
        let goal = goal_in(&session_id, &answer);
        Ok(response(session_id, goal))
    }

    pub(super) async fn change_goal(self, session_id: String, input: UpdateGoal) -> Res<ThreadGoalResponse> {
        let allow_watched = input.objective.is_none() && input.token_budget.is_none();
        let (worker, _change) = self.goal_change_worker(&session_id, input.workspace_override.as_deref(), allow_watched).await?;
        if let Some(is_current) = &input.is_current_session
            && !is_current().await?
        {
            return Err(JsError::new("Session changed before goal update"));
        }
        let client = &worker.client;
        // If editing objective or tokenBudget, recreate with updated fields while preserving paused status.
        let answer = if input.objective.is_some() || input.token_budget.is_some() {
            let before = client.goal("get", None, None).await?;
            let Some(current) = goal_in(&session_id, &before) else { return Ok(response(session_id, None)) };
            let objective = input.objective.as_deref().unwrap_or(&current.objective);
            let token_budget = budget(input.token_budget.or(Some(current.token_budget)));
            let _ = client.goal("drop", None, None).await;
            let created = client.goal("create", Some(objective), token_budget).await?;
            if input.status.unwrap_or(current.status) == GoalStatus::Paused { client.goal("pause", None, None).await? } else { created }
        } else {
            let operation = match input.status {
                Some(GoalStatus::Paused) => "pause",
                Some(GoalStatus::Active) => "resume",
                _ => "get",
            };
            client.goal(operation, None, None).await?
        };
        worker.touch();
        let goal = goal_in(&session_id, &answer);
        Ok(response(session_id, goal))
    }

    /// The process of a goal is started for it. One that was started for messages makes room when it has nothing to do.
    async fn goal_worker(&self, session_id: &str, workspace_override: Option<&str>, signal: Option<&AbortSignal>) -> Res<Worker> {
        let mut folders = Vec::new();
        loop {
            let worker = self.get_or_start_worker(session_id, workspace_override, signal, None, None, Some(&folders)).await?;
            while !worker.closed.get() && (worker.active_turn().is_some() || worker.message_turns.get() > 0) {
                sleep(OMP_GOAL_WAIT_MS).await;
                self.assert_not_destroyed()?;
                throw_if_aborted_with(signal, GOAL_WATCH_ABORTED)?;
            }
            if worker.closed.get() {
                continue;
            }
            // omp goes on with an active goal as soon as such a process opens the session, before anyone listens.
            let left = worker.client.goal("get", None, None).await?;
            if goal_in(session_id, &left).is_some_and(|goal| goal.status == GoalStatus::Active) {
                if worker.pursues_goals {
                    let _ = worker.client.abort_and_restore_queue().await;
                }
                let _ = worker.client.goal("pause", None, None).await;
            }
            if worker.pursues_goals {
                return Ok(worker);
            }
            if worker.is_in_use() {
                return Err(JsError::new(OMP_GOAL_BLOCKED));
            }
            folders.clone_from(&worker.extra_workspaces);
            self.close_worker(&worker, None, false).await?;
        }
    }

    pub(super) async fn watch_goal(self, session_id: String, input: WatchGoal) -> Res<ThreadGoalResponse> {
        self.assert_not_destroyed()?;
        let signal = input.abort_signal.clone();
        let signal = signal.as_ref();
        throw_if_aborted_with(signal, GOAL_WATCH_ABORTED)?;
        let observes = input.mode == Some(GoalWatchMode::Observe);
        let preparing = if observes { self.reserve_goal_change(&session_id, false)? } else { self.reserve_goal(&session_id, false)? };
        if let Some(is_current) = &input.is_current_session
            && !is_current().await?
        {
            return Err(JsError::new("Session changed before goal watch"));
        }
        let workspace = input.workspace_override.as_deref();
        let worker = if observes {
            self.get_or_start_worker(&session_id, workspace, signal, None, None, None).await?
        } else {
            self.goal_worker(&session_id, workspace, signal).await?
        };
        self.assert_open(&worker)?;
        throw_if_aborted_with(signal, GOAL_WATCH_ABORTED)?;
        let runtime = self.load_runtime_config(None).await?;
        self.assert_open(&worker)?;
        self.sync_config_to_worker(&worker, &runtime).await?;
        self.assert_open(&worker)?;
        self.apply_gate(&worker, runtime.gate, Vec::new()).await?;
        self.assert_open(&worker)?;
        throw_if_aborted_with(signal, GOAL_WATCH_ABORTED)?;

        let watcher = Rc::new(GoalWatcher {
            source_message_id: input.source_message_id.clone(),
            abort_scope: AbortController::new(),
            on_engine_event: input.on_engine_event.clone(),
            on_approval_request: input.on_approval_request.clone(),
            done: Deferred::new(),
            settled: Cell::new(false),
            started: Cell::new(false),
            goal: RefCell::default(),
            failure: RefCell::default(),
            abort_listener: RefCell::default(),
            pending_steers: RefCell::default(),
        });
        if let Some(signal) = signal {
            let (worker, watcher_ref) = (worker.clone(), watcher.clone());
            let listener = signal.on_abort(move |_| stop_watching(&worker, &watcher_ref));
            *watcher.abort_listener.borrow_mut() = Some(listener);
        }
        // The goal runs from the next command on, so its first event must already find the watcher.
        *worker.goal_watcher.borrow_mut() = Some(watcher.clone());
        let started = start_goal(&worker, &watcher, &input).await;
        drop(preparing);
        if let Err(error) = started
            && !watcher.settled.replace(true)
        {
            worker.release_watcher(&watcher);
            watcher.abort_scope.abort();
            drop(watcher.abort_listener.take());
            drop_pending_steers(&watcher.pending_steers, "not_started", None);
            return Err(error);
        }
        watcher.done.promise().await
    }

    pub(super) async fn drop_goal(self, session_id: String, input: ClearGoal) -> Res<(bool, Option<String>)> {
        let _change = self.reserve_goal_change(&session_id, true)?;
        let worker = self.existing_worker(&session_id, input.workspace_override.as_deref(), None).await;
        let Some(worker) = worker.filter(|worker| worker.client.alive()) else { return Ok((false, Some(session_id))) };
        if let Some(is_current) = &input.is_current_session
            && !is_current().await?
        {
            return Ok((false, Some(session_id)));
        }
        if worker.goal_watcher.borrow().as_ref().is_some_and(|watcher| watcher.settled.get()) {
            return Err(JsError::new(OMP_GOAL_BLOCKED));
        }
        let watcher = worker.unsettled_watcher();
        if let Some(watcher) = &watcher {
            watcher.settled.set(true);
            watcher.abort_scope.abort();
            // The run would go on without its goal, so it ends too, unless it also answers a message.
            if worker.active_turn().is_none() {
                let _ = worker.client.abort_and_restore_queue().await;
            }
        }
        let dropped = worker.client.goal("drop", None, None).await;
        if let Some(watcher) = watcher {
            worker.release_watcher(&watcher);
            watcher.finish(dropped.clone().map(|_| response(session_id.clone(), None)), "stopped");
        }
        dropped?;
        worker.touch();
        Ok((true, Some(session_id)))
    }

    /// `frame` is an `OmpGoalUpdatedFrame`.
    pub(super) fn handle_goal_updated(&self, worker: &Worker, frame: &Value) {
        // The model still gives its last answer after it has completed the goal: the watch ends when the session settles.
        if let Some(watcher) = worker.unsettled_watcher().filter(|watcher| watcher.started.get()) {
            *watcher.goal.borrow_mut() = Some(goal_in(&worker.session_key, frame));
        }
    }
}

/// Sets or resumes the goal and finds out whether omp works on it.
async fn start_goal(worker: &Worker, watcher: &GoalWatcher, input: &WatchGoal) -> Res {
    let client = &worker.client;
    let observes = input.mode == Some(GoalWatchMode::Observe);
    let replaces = matches!(input.mode, None | Some(GoalWatchMode::Replace));
    if replaces {
        let _ = client.goal("drop", None, None).await;
    }
    if watcher.settled.get() {
        return Ok(());
    }
    watcher.started.set(true);
    let current = if replaces {
        client.goal("create", Some(&input.objective), budget(input.token_budget)).await?
    } else {
        client.goal(if observes { "get" } else { "resume" }, None, None).await?
    };
    if watcher.settled.get() {
        return Ok(());
    }
    if watcher.goal.borrow().is_none() {
        *watcher.goal.borrow_mut() = Some(goal_in(&worker.session_key, &current));
    }
    if let Some(emit) = &input.on_engine_event {
        emit(EngineStreamEvent::Session { session_id: Some(worker.session_key.clone()) }).await?;
    }
    let state = client.get_state(None).await?;
    if watcher.settled.get() || state.bool_prop("isSettled") != Some(true) {
        return Ok(());
    }
    // Nothing runs and nothing is about to.
    if !watcher.is_active() {
        settle_watcher(worker);
    } else if !observes {
        let _ = client.goal("pause", None, None).await;
        let message = "omp RPC goal auto-continuation is disabled. Add \"rpc\" to goal.continuationModes in your omp config to run autonomous goals.";
        return Err(omp_rpc_command_error("goal", message, Some("goal_continuation_disabled"), OmpRpcErrorDetails::default()));
    }
    Ok(())
}

/// The session has settled: the goal has ended, or omp has stopped working on it by itself.
pub(super) fn settle_watcher(worker: &Worker) {
    let Some(watcher) = worker.unsettled_watcher() else { return };
    let Some(goal) = watcher.goal.borrow().clone() else { return };
    watcher.settled.set(true);
    watcher.abort_scope.abort();
    worker.touch();
    let session_id = worker.session_key.clone();
    let goal = match goal {
        Some(goal) if goal.status == GoalStatus::Active => goal,
        goal => {
            worker.release_watcher(&watcher);
            return watcher.finish(Ok(response(session_id, goal)), "not_started");
        }
    };
    // The model made no more progress, or could not answer. Nobody watches this goal from here on.
    let worker = worker.clone();
    let pausing = worker.client.goal("pause", None, None);
    tb_js::spawn(async move {
        let goal = match pausing.await {
            Ok(answer) => goal_in(&session_id, &answer),
            Err(_) => Some(paused(goal)),
        };
        worker.release_watcher(&watcher);
        let failure = watcher.failure.take();
        let result = match failure {
            Some(message) if !message.is_empty() => Err(JsError::new(message)),
            _ => Ok(response(session_id, goal)),
        };
        watcher.finish(result, "not_started");
    });
}

/// Stops the run and leaves the goal paused.
fn stop_watching(worker: &Worker, watcher: &Rc<GoalWatcher>) {
    if watcher.settled.replace(true) {
        return;
    }
    watcher.abort_scope.abort();
    // Keep ownership through both replies. An old fallback abort must
    // never be sent after another goal or message has been admitted.
    let stopped = worker.active_turn().is_none().then(|| worker.client.abort_and_restore_queue());
    let pausing = worker.client.goal("pause", None, None);
    let (worker, watcher) = (worker.clone(), watcher.clone());
    tb_js::spawn(async move {
        if let Some(stopped) = stopped
            && stopped.await.is_err()
            && worker.active_turn().is_none()
            && worker.client.alive()
        {
            let _ = worker.client.abort().await;
        }
        let result = pausing.await.map(|answer| response(worker.session_key.clone(), goal_in(&worker.session_key, &answer)));
        worker.release_watcher(&watcher);
        watcher.finish(result, "stopped");
    });
}
