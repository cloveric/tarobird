//! Native goals: setting one, following one to its end, clearing one.
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, GoalStatus, ResultEvent, SetGoal, ThreadGoal, ThreadGoalResponse, WatchGoal};
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{JsError, Promise, Res, json, spawn, warn};

use super::parse::GoalProjection;
use super::state::{GoalWatcher, Owner, clear, deliver};
use super::{Adapter, Cleared, DEEPSEEK_GOAL_FINAL_TURN_TIMEOUT_MS, resolved};
use crate::clock::now_ms;

const POLL_MS: u64 = 250;

fn is_final(goal: &ThreadGoal) -> bool {
    matches!(goal.status, GoalStatus::Complete | GoalStatus::BudgetLimited)
}

/// A goal the harness has accepted but not reported yet.
fn just_created(session_id: &str, objective: &str, token_budget: Option<u64>) -> ThreadGoal {
    let now = now_ms().div_euclid(1_000) as f64;
    ThreadGoal {
        thread_id: session_id.to_owned(),
        objective: objective.to_owned(),
        status: GoalStatus::Active,
        token_budget,
        tokens_used: 0,
        usage_scope: Some("unavailable".to_owned()),
        time_used_seconds: 0.0,
        created_at: now,
        updated_at: now,
    }
}

impl Adapter {
    pub(super) async fn get_thread_goal(&self, session_id: &str) -> Res<ThreadGoalResponse> {
        let _operation = self.use_harness();
        self.ensure_operational(None).await?;
        self.ensure_goal_state_loaded().await?;
        self.read_protected_goal_values(session_id).await?;
        let projection = self.goal_projection(session_id);
        if let Some(projection) = &projection {
            self.ensure_observed_goal_budget(session_id, &projection.id).await?;
            self.reconcile_goal_state(session_id, true).await?;
        }
        Ok(self.goal_response(session_id, projection.as_ref()))
    }

    fn goal_response(&self, session_id: &str, projection: Option<&GoalProjection>) -> ThreadGoalResponse {
        ThreadGoalResponse { goal: projection.map(|projection| self.thread_goal(session_id, projection)), session_id: Some(session_id.to_owned()) }
    }

    pub(super) async fn set_thread_goal(&self, session_id: &str, input: SetGoal) -> Res<ThreadGoalResponse> {
        let _operation = self.use_harness();
        self.ensure_operational(None).await?;
        self.ensure_goal_state_loaded().await?;
        let workspace = resolved(input.workspace_override.as_deref().unwrap_or(&self.options.workspace_path));
        self.create_or_attach_session(session_id, &workspace, None).await?;
        self.configure_session(session_id, None, None).await?;
        let token_budget = input.token_budget.flatten();
        let goal_id = self.create_fresh_goal(session_id, &input.objective, token_budget, None).await?;
        self.read_protected_goal_values(session_id).await?;
        if let Some(projection) = self.goal_projection(session_id).filter(|projection| projection.id == goal_id) {
            self.reconcile_goal_state(session_id, true).await?;
            return Ok(self.goal_response(session_id, Some(&projection)));
        }
        Ok(ThreadGoalResponse { goal: Some(just_created(session_id, &input.objective, token_budget)), session_id: Some(session_id.to_owned()) })
    }

    pub(super) async fn watch_thread_goal(&self, session_id: &str, input: WatchGoal) -> Res<ThreadGoalResponse> {
        let _operation = self.use_harness();
        let signal = input.abort_signal.as_ref();
        self.ensure_operational(signal).await?;
        self.ensure_goal_state_loaded().await?;
        let workspace = resolved(input.workspace_override.as_deref().unwrap_or(&self.options.workspace_path));
        self.create_or_attach_session(session_id, &workspace, None).await?;
        self.configure_session(session_id, signal, None).await?;

        if let Some(previous) = self.watcher(session_id) {
            self.stop_goal_watcher(&previous);
        }
        let mut watcher = GoalWatcher::new(Owner::Goal, session_id, workspace, input.on_engine_event.clone(), input.on_approval_request.clone());
        watcher.source_message_id = input.source_message_id.clone();
        let watcher = Rc::new(watcher);
        self.goal_watchers.borrow_mut().insert(session_id.to_owned(), watcher.clone());
        if tb_engine_api::is_aborted(signal) {
            self.stop_goal_watcher(&watcher);
        } else if let Some(signal) = signal {
            let (this, stopped) = (self.this.clone(), Rc::downgrade(&watcher));
            let listener = signal.on_abort(move |_| {
                if let (Some(this), Some(stopped)) = (this.upgrade(), stopped.upgrade()) {
                    this.stop_goal_watcher(&stopped);
                }
            });
            watcher.abort_listener.replace(Some(listener));
        }

        if let Err(error) = self.start_watched_goal(&watcher, &input).await {
            self.reject_goal_watcher(&watcher, error);
        }
        let outcome = watcher.result.promise().await;
        let current = self.watcher(session_id).is_some_and(|current| Rc::ptr_eq(&current, &watcher));
        let abandoned = tb_engine_api::is_aborted(signal) && watcher.goal_id.borrow().is_some() && current;
        let cleared = if abandoned { self.clear_thread_goal(session_id).await.map(drop) } else { Ok(()) };
        self.cleanup_goal_watcher(&watcher);
        cleared?;
        outcome
    }

    fn stop_goal_watcher(&self, watcher: &GoalWatcher) {
        watcher.abort.abort();
        let latest = watcher.latest_goal.borrow().clone();
        self.resolve_goal_watcher(watcher, latest);
    }

    async fn start_watched_goal(&self, watcher: &Rc<GoalWatcher>, input: &WatchGoal) -> Res {
        if watcher.settled.get() {
            return Ok(());
        }
        let session_id = &watcher.session_id;
        if let Some(delivery) = deliver(input.on_engine_event.as_ref(), EngineStreamEvent::Session { session_id: Some(session_id.clone()) }) {
            delivery.await?;
        }
        let token_budget = input.token_budget.flatten();
        let goal_id = self.create_fresh_goal(session_id, &input.objective, token_budget, Some(&watcher.abort.signal())).await?;
        watcher.goal_id.replace(Some(goal_id));
        watcher.latest_goal.replace(Some(just_created(session_id, &input.objective, token_budget)));
        self.reconcile_goal_state(session_id, false).await?;
        self.schedule_goal_poll(watcher, 0);
        Ok(())
    }

    pub(super) async fn clear_thread_goal(&self, session_id: &str) -> Res<Cleared> {
        let _operation = self.use_harness();
        let previous = self.goal_clears.borrow().get(session_id).cloned();
        let (this, session) = (self.strong(), session_id.to_owned());
        let done = tb_js::Deferred::new();
        let own = done.promise();
        self.goal_clears.borrow_mut().insert(session.clone(), own.clone());
        spawn(async move {
            let cleared = this.clear_goal_after(previous, &session).await;
            // Removed before anyone goes on: a waiting message looks here again.
            let last = this.goal_clears.borrow().get(&session).is_some_and(|last| last.same(&done.promise()));
            if last {
                this.goal_clears.borrow_mut().remove(&session);
            }
            done.settle(cleared);
        });
        own.await
    }

    async fn clear_goal_after(&self, previous: Option<Promise<Cleared>>, session_id: &str) -> Res<Cleared> {
        if let Some(previous) = previous {
            let _ = previous.await;
        }
        // Never issue a session-wide cancel when any foreground request has been
        // admitted: the native API has no expected-turn field, and it may already
        // have advanced from the goal round to that user's queued message.
        let cancel_owned_goal = self.watcher(session_id).is_some() && self.pending(session_id).is_none();
        let cleared = self.clear_native_goal(session_id).await;
        if cancel_owned_goal {
            self.gateway().request("session.cancel", json!({ "sessionId": session_id }), None).await?;
            self.interrupt_session_subagents(session_id, None).await;
        }
        cleared
    }

    async fn clear_native_goal(&self, session_id: &str) -> Res<Cleared> {
        self.ensure_operational(None).await?;
        self.ensure_goal_state_loaded().await?;
        self.read_projection_values(session_id).await?;
        let session = Some(session_id.to_owned());
        let Some(projection) = self.goal_projection(session_id) else {
            self.delete_goal_budget(session_id).await?;
            return Ok((false, session));
        };
        let request = json!({ "sessionId": session_id, "ref": projection.reference().to_value() });
        let response = self.gateway().request("goal.clear", request, None).await?;
        let cleared = response.bool_prop("cleared") == Some(true);
        if cleared {
            self.delete_goal_budget(session_id).await?;
        }
        if let Some(watcher) = self.watcher(session_id) {
            self.stop_goal_watcher(&watcher);
        }
        Ok((cleared, session))
    }

    pub(super) fn resolve_goal_watcher(&self, watcher: &GoalWatcher, goal: Option<ThreadGoal>) {
        if watcher.settled.replace(true) {
            return;
        }
        clear(&watcher.poll_timer);
        let text = watcher.final_text.borrow().clone().filter(|text| !trim(text).is_empty());
        if let Some(text) = text.filter(|_| goal.as_ref().is_some_and(is_final)) {
            // Presentation failure must not keep a native goal busy.
            let result = ResultEvent { text, session_id: Some(watcher.session_id.clone()), foreground_task_ids: None };
            drop(deliver(watcher.claim.on_engine_event.as_ref(), EngineStreamEvent::Result(result)));
        }
        watcher.result.resolve(ThreadGoalResponse { goal, session_id: Some(watcher.session_id.clone()) });
    }

    pub(super) fn reject_goal_watcher(&self, watcher: &GoalWatcher, error: JsError) {
        if watcher.settled.replace(true) {
            return;
        }
        watcher.abort.abort();
        clear(&watcher.poll_timer);
        watcher.result.reject(error);
    }

    pub(super) fn cleanup_goal_watcher(&self, watcher: &GoalWatcher) {
        clear(&watcher.final_turn_timer);
        clear(&watcher.poll_timer);
        drop(watcher.abort_listener.take());
        watcher.abort.abort();
        let mut watchers = self.goal_watchers.borrow_mut();
        let current = watchers.get(&watcher.session_id).is_some_and(|current| std::ptr::eq(&raw const **current, watcher));
        let removed = if current { watchers.shift_remove(&watcher.session_id) } else { None };
        drop(watchers);
        drop(removed);
    }

    pub(super) fn settle_goal_after_final_turn(&self, watcher: &Rc<GoalWatcher>) {
        let Some(goal) = watcher.latest_goal.borrow().clone().filter(is_final) else { return };
        if watcher.settled.get() {
            return;
        }
        // A turn ending is not proof that the budget pause actually succeeded.
        if goal.status == GoalStatus::BudgetLimited {
            let goal_id = watcher.goal_id.borrow().clone().unwrap_or_default();
            if self.budget_pauses.borrow().contains_key(&(watcher.session_id.clone(), goal_id)) {
                return;
            }
        }
        if watcher.active_turns.borrow().is_empty() {
            self.resolve_goal_watcher(watcher, Some(goal));
        } else if watcher.final_turn_timer.borrow().is_none() {
            let late = watcher.clone();
            let timer = self.timer(DEEPSEEK_GOAL_FINAL_TURN_TIMEOUT_MS, move |this| {
                this.reject_goal_watcher(&late, JsError::new("DeepSeek goal ended but its final native turn did not finish in time"));
            });
            watcher.final_turn_timer.replace(Some(timer));
        }
    }

    fn schedule_goal_poll(&self, watcher: &Rc<GoalWatcher>, delay_ms: u64) {
        if watcher.settled.get() {
            return;
        }
        let polled = watcher.clone();
        let timer = self.timer(delay_ms, move |this| {
            clear(&polled.poll_timer);
            if this.recovering.get() {
                return this.schedule_goal_poll(&polled, POLL_MS);
            }
            let this = this.clone();
            spawn(async move {
                match this.poll_goal(&polled).await {
                    Ok(delay_ms) => this.schedule_goal_poll(&polled, delay_ms),
                    Err(error) => this.reject_goal_watcher(&polled, error),
                }
            });
        });
        watcher.poll_timer.replace(Some(timer));
    }

    /// How long to wait before the next look.
    async fn poll_goal(&self, watcher: &GoalWatcher) -> Res<u64> {
        let session_id = &watcher.session_id;
        // A bounded goal's failed read already ran its budget stop policy inside
        // read_protected_goal_values. Decide before reading: that policy may delete
        // the budget state while it clears the goal.
        let budget_protected = self.goal_budgets.borrow().get(session_id).is_some_and(|budget| budget.token_budget.is_some());
        match self.read_protected_goal_values(session_id).await {
            Ok(()) => {
                watcher.poll_failures.set(0);
                self.reconcile_goal_state(session_id, true).await?;
                Ok(POLL_MS)
            }
            Err(error) if budget_protected => Err(error),
            Err(error) => {
                // This poll is only a fallback beside live projection frames. A failed
                // read (reconnect race, dropped follow, slow host) proves nothing about
                // an unbounded goal, which keeps running natively. Keep owning and
                // observing it; never fail the watch or touch the user's goal.
                let failures = watcher.poll_failures.get() + 1;
                watcher.poll_failures.set(failures);
                if failures == 1 {
                    warn!("DeepSeek goal observation read failed; retrying {error:?}");
                }
                Ok((POLL_MS << failures.min(5)).min(5_000))
            }
        }
    }
}
