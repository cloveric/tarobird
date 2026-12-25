//! Native OMP Goal Mode (aligned with Codex thread goals, works across restarts).
use std::cell::{Cell, RefCell};

use tb_engine_api::{ClearGoal, EngineStreamEvent, GoalStatus, GoalWatchMode, SetGoal, ThreadGoal, ThreadGoalResponse, UpdateGoal, WatchGoal};
use tb_js::json::ValueExt;
use tb_js::{Deferred, JsError, Res, Value};

use super::types::{GoalWatcher, Worker};
use super::wire::{to_codex_thread_goal, unwrap_omp_goal};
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

impl OmpRpcAdapter {
    pub(super) async fn read_goal(self, session_id: String, workspace: Option<String>) -> Res<ThreadGoalResponse> {
        let worker = self.existing_worker(&session_id, workspace.as_deref(), None).await;
        let Some(worker) = worker.filter(|worker| worker.client.alive()) else { return Ok(ThreadGoalResponse::default()) };
        let answer = worker.client.goal("get", None, None).await?;
        worker.touch();
        let goal = goal_in(&session_id, &answer);
        Ok(response(session_id, goal))
    }

    pub(super) async fn create_goal(self, session_id: String, input: SetGoal) -> Res<ThreadGoalResponse> {
        let worker = self.get_or_start_worker(&session_id, input.workspace_override.as_deref(), None, None, None).await?;
        let answer = worker.client.goal("create", Some(&input.objective), budget(input.token_budget)).await?;
        worker.touch();
        let goal = goal_in(&session_id, &answer);
        Ok(response(session_id, goal))
    }

    pub(super) async fn change_goal(self, session_id: String, input: UpdateGoal) -> Res<ThreadGoalResponse> {
        let worker = self.get_or_start_worker(&session_id, input.workspace_override.as_deref(), None, None, None).await?;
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

    pub(super) async fn watch_goal(self, session_id: String, input: WatchGoal) -> Res<ThreadGoalResponse> {
        self.assert_not_destroyed()?;
        let signal = input.abort_signal.clone();
        let signal = signal.as_ref();
        throw_if_aborted_with(signal, GOAL_WATCH_ABORTED)?;
        let worker = self.get_or_start_worker(&session_id, input.workspace_override.as_deref(), signal, None, None).await?;
        self.assert_open(&worker)?;
        throw_if_aborted_with(signal, GOAL_WATCH_ABORTED)?;
        let runtime = self.load_runtime_config(None).await?;
        self.assert_open(&worker)?;
        self.sync_config_to_worker(&worker, &runtime).await?;
        self.assert_open(&worker)?;
        self.apply_gate(&worker, runtime.gate, Vec::new()).await?;
        self.assert_open(&worker)?;
        throw_if_aborted_with(signal, GOAL_WATCH_ABORTED)?;

        let client = &worker.client;
        match input.mode {
            None | Some(GoalWatchMode::Replace) => {
                let _ = client.goal("drop", None, None).await;
                client.goal("create", Some(&input.objective), budget(input.token_budget)).await?;
            }
            Some(GoalWatchMode::Resume) => drop(client.goal("resume", None, None).await?),
            Some(GoalWatchMode::Observe) => {}
        }
        throw_if_aborted_with(signal, GOAL_WATCH_ABORTED)?;

        let current = client.goal("get", None, None).await?;
        let goal = goal_in(&session_id, &current);
        if let Some(emit) = &input.on_engine_event {
            emit(EngineStreamEvent::Session { session_id: Some(session_id.clone()) }).await?;
        }
        let goal = match goal {
            Some(goal) if goal.status == GoalStatus::Active => goal,
            other => return Ok(response(session_id, other)),
        };
        // Upstream omp only auto-continues RPC goals when goal.continuationModes includes "rpc".
        // Surface disabled RPC continuation explicitly instead of hanging forever.
        let unwrapped = unwrap_omp_goal(current.prop("goal"), current.prop("state"));
        if unwrapped.enabled == Some(false) && input.mode != Some(GoalWatchMode::Observe) {
            let detail = unwrapped.reason.map(|reason| format!(" ({reason})")).unwrap_or_default();
            let message = format!(
                "omp RPC goal auto-continuation is disabled{detail}. Add \"rpc\" to goal.continuationModes in your omp config to run autonomous goals."
            );
            return Err(omp_rpc_command_error("goal", message, Some("goal_continuation_disabled"), OmpRpcErrorDetails::default()));
        }
        if is_aborted(signal) {
            let goal = match client.goal("pause", None, None).await {
                Ok(answer) => goal_in(&session_id, &answer),
                Err(_) => Some(paused(goal)),
            };
            return Ok(response(session_id, goal));
        }

        let watcher = Rc::new(GoalWatcher {
            abort_signal: input.abort_signal,
            on_engine_event: input.on_engine_event,
            on_approval_request: input.on_approval_request,
            done: Deferred::new(),
            settled: Cell::new(false),
            abort_listener: RefCell::default(),
        });
        *worker.goal_watcher.borrow_mut() = Some(watcher.clone());
        if let Some(signal) = signal {
            let (worker, watcher_ref) = (worker.clone(), watcher.clone());
            let listener = signal.on_abort(move |_| stop_watching(&worker, &watcher_ref, goal));
            *watcher.abort_listener.borrow_mut() = Some(listener);
        }
        watcher.done.promise().await
    }

    pub(super) async fn drop_goal(self, session_id: String, input: ClearGoal) -> Res<(bool, Option<String>)> {
        let worker = self.existing_worker(&session_id, input.workspace_override.as_deref(), None).await;
        let Some(worker) = worker.filter(|worker| worker.client.alive()) else { return Ok((false, Some(session_id))) };
        if let Some(is_current) = &input.is_current_session
            && !is_current().await?
        {
            return Ok((false, Some(session_id)));
        }
        worker.client.goal("drop", None, None).await?;
        worker.touch();
        if let Some(watcher) = worker.unsettled_watcher() {
            watcher.settled.set(true);
            worker.goal_watcher.take();
            watcher.finish(Ok(response(session_id.clone(), None)));
        }
        Ok((true, Some(session_id)))
    }

    /// `frame` is an `OmpGoalUpdatedFrame`.
    pub(super) fn handle_goal_updated(&self, worker: &Worker, frame: &Value) {
        let Some(watcher) = worker.unsettled_watcher() else { return };
        let goal = goal_in(&worker.session_key, frame);
        if goal.as_ref().is_none_or(|goal| goal.status != GoalStatus::Active) {
            watcher.settled.set(true);
            worker.goal_watcher.take();
            watcher.finish(Ok(response(worker.session_key.clone(), goal)));
        }
    }
}

/// Stops the run and leaves the goal paused.
fn stop_watching(worker: &Worker, watcher: &Rc<GoalWatcher>, goal: ThreadGoal) {
    if watcher.settled.replace(true) {
        return;
    }
    let is_current = worker.goal_watcher.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, watcher));
    if is_current {
        worker.goal_watcher.take();
    }
    let client = worker.client.clone();
    let (stopped, pausing) = (client.abort_and_restore_queue(), client.goal("pause", None, None));
    tb_js::spawn(async move {
        if stopped.await.is_err() {
            let _ = client.abort().await;
        }
    });
    let (watcher, session_id) = (watcher.clone(), worker.session_key.clone());
    tb_js::spawn(async move {
        let goal = match pausing.await {
            Ok(answer) => goal_in(&session_id, &answer),
            Err(_) => Some(paused(goal)),
        };
        watcher.finish(Ok(response(session_id, goal)));
    });
}
