//! Token budgets of native goals: kept in a small file, checked against the
//! usage the harness reports, and enforced by pausing or clearing the goal.
use std::rc::Rc;

use tb_engine_api::{GoalStatus, ThreadGoal};
use tb_js::fs::{self, Flag};
use tb_js::json::ValueExt;
use tb_js::object_order::{entries, ordered};
use tb_js::string::locale_compare;
use tb_js::{AbortSignal, Deferred, JsError, Map, Promise, Res, Value, bail, hash, json, number, obj, path, spawn, warn};

use super::Adapter;
use super::parse::{GoalProjection, some_text};
use super::state::GoalBudget;
use crate::clock::now_ms;
use crate::deepseek_app_tools::{DeepSeekBudgetPause, GoalRef};

const USAGE_UNAVAILABLE: &str = "DeepSeek native goal usage is unavailable for the current goal";
const STOP_UNCONFIRMED: &str = "未能确认目标停止，请检查主机。Goal stop could not be confirmed; check the host.";
const GOAL_CLEARED: &str =
    "已清除该目标以停止自动续轮，当前轮次可能仍在结束中。Goal cleared to stop automatic continuation; the current turn may still be finishing.";

impl Adapter {
    fn budget_of(&self, session_id: &str) -> Option<GoalBudget> {
        self.goal_budgets.borrow().get(session_id).cloned()
    }

    fn probe_goal_usage(&self, session_id: &str) {
        if !self.goal_usage_probes.borrow_mut().insert(session_id.to_owned()) {
            return;
        }
        let (this, session_id) = (self.strong(), session_id.to_owned());
        spawn(async move {
            tb_js::next_turn().await;
            let probed = async {
                if this.destroyed.get() {
                    return Ok(());
                }
                this.read_protected_goal_values(&session_id).await?;
                this.reconcile_goal_state(&session_id, true).await
            };
            if let Err(error) = probed.await {
                if let Some(watcher) = this.watcher(&session_id) {
                    this.reject_goal_watcher(&watcher, error.clone());
                }
                warn!("DeepSeek goal usage check failed {error:?}");
            }
            this.goal_usage_probes.borrow_mut().remove(&session_id);
        });
    }

    pub(super) async fn reconcile_goal_state(&self, session_id: &str, throw_on_pause_failure: bool) -> Res {
        let mut throws = throw_on_pause_failure;
        loop {
            let Some(projection) = self.goal_projection(session_id) else { return Ok(()) };
            // Goal and usage frames are independent; a newly created goal can arrive
            // before its usage projection. Only a consistent identity can spend budget.
            let is_bounded = self.budget_of(session_id).is_some_and(|budget| budget.goal_id == projection.id && budget.token_budget.is_some());
            if !is_bounded || !projection.is_active() || self.goal_tokens(session_id, &projection.id).is_some() {
                return self.apply_goal_state(session_id, projection, throws).await;
            }
            if !throws {
                self.probe_goal_usage(session_id); // Confirm a consistent snapshot, not a partial frame pair.
                return Ok(());
            }
            self.stop_goal_after_budget_failure(session_id, &projection.id, JsError::new(USAGE_UNAVAILABLE), true).await?;
            throws = true;
        }
    }

    async fn apply_goal_state(&self, session_id: &str, projection: GoalProjection, throw_on_pause_failure: bool) -> Res {
        let goal = self.thread_goal(session_id, &projection);
        let status = goal.status;
        let watcher = self.watcher(session_id).filter(|watcher| !watcher.settled.get() && watcher.follows(&projection.id));
        if let Some(watcher) = &watcher {
            watcher.latest_goal.replace(Some(goal));
        }
        if status == GoalStatus::Complete {
            if let Some(watcher) = &watcher {
                self.settle_goal_after_final_turn(watcher);
            }
            return Ok(());
        }
        if status != GoalStatus::BudgetLimited {
            return Ok(());
        }
        // The older request may be waiting for this replacement host to finish
        // recovery. Keep its policy work alive, skip rearming, and let it resume
        // once the host publishes readiness.
        if self.recovering.get() && self.budget_pauses.borrow().contains_key(&(session_id.to_owned(), projection.id.clone())) {
            return Ok(());
        }
        let paused = if projection.is_active() { self.pause_goal_for_budget(session_id, projection).await } else { Ok(()) };
        if let Err(error) = paused {
            if let Some(watcher) = &watcher {
                self.reject_goal_watcher(watcher, error.clone());
            }
            return if throw_on_pause_failure { Err(error) } else { Ok(()) };
        }
        let Some(watcher) = watcher.filter(|watcher| !watcher.settled.get()) else { return Ok(()) };
        if self.watcher(session_id).is_some_and(|current| Rc::ptr_eq(&current, &watcher)) {
            // A stale pause reply can refresh a newer COMPLETE snapshot and consume
            // its frame watermark. Never settle using the pre-RPC budget status.
            if let Some(refreshed) = self.goal_projection(session_id).filter(|refreshed| watcher.follows(&refreshed.id)) {
                watcher.latest_goal.replace(Some(self.thread_goal(session_id, &refreshed)));
            }
            self.settle_goal_after_final_turn(&watcher);
        }
        Ok(())
    }

    pub(super) fn thread_goal(&self, session_id: &str, projection: &GoalProjection) -> ThreadGoal {
        let token_budget = self.budget_of(session_id).filter(|budget| budget.goal_id == projection.id).and_then(|budget| budget.token_budget);
        // An unbounded or already stopped goal remains usable on hosts without the
        // private projection. Zero is only the wire placeholder; scope marks it as
        // unavailable, and every status renderer must show that instead of 0 tokens.
        let usage = self.goal_tokens(session_id, &projection.id);
        let budget_limited = usage.zip(token_budget).is_some_and(|(used, budget)| used as f64 >= budget);
        let status = match projection.phase.as_str() {
            "complete" => GoalStatus::Complete,
            _ if budget_limited => GoalStatus::BudgetLimited,
            "active" => GoalStatus::Active,
            _ => GoalStatus::Paused,
        };
        ThreadGoal {
            thread_id: session_id.to_owned(),
            objective: projection.objective.clone(),
            status,
            token_budget: token_budget.map(|budget| budget as u64),
            tokens_used: usage.unwrap_or(0),
            usage_scope: Some(if usage.is_some() { "nativeGoalTurns" } else { "unavailable" }.to_owned()),
            time_used_seconds: ((projection.updated_at - projection.created_at) / 1_000.0).floor().max(0.0),
            created_at: (projection.created_at / 1_000.0).floor(),
            updated_at: (projection.updated_at / 1_000.0).floor(),
        }
    }

    /// Replaces the session's goal and returns the id of the new one.
    pub(super) async fn create_fresh_goal(&self, session_id: &str, objective: &str, token_budget: Option<u64>, signal: Option<&AbortSignal>) -> Res<String> {
        let existing = loop {
            self.read_protected_goal_values(session_id).await?;
            let existing = self.goal_projection(session_id);
            let unmetered = existing.as_ref().filter(|goal| {
                let owned = self.budget_of(session_id).is_some_and(|budget| budget.goal_id == goal.id && budget.token_budget.is_some());
                owned && goal.is_active() && self.goal_tokens(session_id, &goal.id).is_none()
            });
            let Some(unmetered) = unmetered else { break existing };
            self.stop_goal_after_budget_failure(session_id, &unmetered.id, JsError::new(USAGE_UNAVAILABLE), true).await?;
        };
        if token_budget.is_some() && !self.reports_goal_usage(session_id) {
            bail!("DeepSeek native goal usage is unavailable; goal was not changed");
        }
        if token_budget.is_some() && !self.gateway().pauses_goals_for_budget() {
            bail!("DeepSeek isolated goal budget pause is unavailable; goal was not changed");
        }
        if let Some(existing) = existing {
            let request = json!({ "sessionId": session_id, "ref": existing.reference().to_value() });
            let cleared = self.gateway().request("goal.clear", request, signal).await?;
            if cleared.bool_prop("cleared") != Some(true) {
                bail!("DeepSeek Harness refused to clear existing goal {}", existing.id);
            }
        }
        self.delete_goal_budget(session_id).await?;

        let request = json!({ "sessionId": session_id, "objective": objective });
        let response = self.gateway().request("goal.create", request, signal).await?;
        let reference = response.prop("ref");
        let Some(goal_id) = reference.and_then(|reference| some_text(reference, "id")) else {
            bail!("DeepSeek Harness goal.create returned no goal id");
        };
        let budget = GoalBudget { goal_id: goal_id.clone(), token_budget: token_budget.map(|budget| budget as f64) };
        if let Err(error) = self.set_goal_budget(session_id, budget).await {
            let revision = reference.and_then(|reference| reference.i64_prop("revision")).unwrap_or(1);
            let created = GoalRef { id: goal_id, revision };
            let _ = self.gateway().request("goal.clear", json!({ "sessionId": session_id, "ref": created.to_value() }), signal).await;
            return Err(error);
        }
        Ok(goal_id)
    }

    /// Public goal.clear is CAS-scoped and only disarms continuation: unlike
    /// public pause, the native driver never cancels an unrelated current turn.
    /// Use it only as a reported emergency stop after budget protection fails.
    ///
    /// `Ok` means that the goal is no longer running, or that its usage can be
    /// read again and `allow_usage_recovery` accepts that.
    pub(super) async fn stop_goal_after_budget_failure(&self, session_id: &str, goal_id: &str, cause: JsError, allow_usage_recovery: bool) -> Res {
        if self.destroyed.get() {
            return Err(JsError::new("DeepSeek adapter closed during goal budget protection").with_cause(cause));
        }
        let watcher = || self.watcher(session_id).filter(|watcher| watcher.follows(goal_id));
        let fail = |message: &str| {
            let error = JsError::new(format!("{}; {message}", cause.message())).with_cause(cause.clone());
            if let Some(watcher) = watcher() {
                self.reject_goal_watcher(&watcher, error.clone());
            }
            Err(error)
        };
        for is_last_attempt in [false, true] {
            let verified = self.read_projection_values(session_id).await.is_ok();
            let latest = self.goal_projection(session_id);
            let Some(running) = latest.as_ref().filter(|latest| latest.id == goal_id && latest.is_active()) else {
                if !verified {
                    return fail(STOP_UNCONFIRMED);
                }
                // A complete native goal wins even when the pause failed. Clear/replaced
                // goals also release their old watcher instead of polling forever.
                if latest.is_none_or(|latest| latest.id != goal_id)
                    && let Some(watcher) = watcher()
                {
                    self.resolve_goal_watcher(&watcher, None);
                }
                return Ok(());
            };
            if allow_usage_recovery && verified && self.goal_tokens(session_id, goal_id).is_some() {
                return Ok(());
            }
            let request = json!({ "sessionId": session_id, "ref": running.reference().to_value() });
            let cleared = self.gateway().request("goal.clear", request, None).await;
            if !cleared.is_ok_and(|answer| answer.bool_prop("cleared") == Some(true)) {
                if is_last_attempt {
                    return fail(STOP_UNCONFIRMED);
                }
                continue;
            }
            if self.goal_projection(session_id).is_some_and(|current| current.id == goal_id) {
                self.replace_value(session_id, "goal", Value::Null);
            }
            if self.budget_of(session_id).is_some_and(|budget| budget.goal_id == goal_id) {
                // Clearing native continuation is already confirmed. A local persistence
                // error must not change that receipt or erase a replacement's budget.
                if let Err(error) = self.delete_goal_budget(session_id).await {
                    warn!("DeepSeek cleared goal budget persistence failed {error:?}");
                }
            }
            return fail(GOAL_CLEARED);
        }
        Ok(())
    }

    /// Many frames can ask for the same pause; they share one operation.
    async fn pause_goal_for_budget(&self, session_id: &str, initial: GoalProjection) -> Res {
        let key = (session_id.to_owned(), initial.id.clone());
        let existing = self.budget_pauses.borrow().get(&key).cloned();
        if let Some(existing) = existing {
            return existing.await;
        }
        let done = Deferred::new();
        let operation: Promise<()> = done.promise();
        self.budget_pauses.borrow_mut().insert(key.clone(), operation.clone());
        let this = self.strong();
        spawn(async move {
            let (session_id, goal_id) = &key;
            let mut result = this.try_pause_goal(session_id, initial).await;
            if let Err(error) = result {
                result = this.stop_goal_after_budget_failure(session_id, goal_id, error, false).await;
            }
            if let Err(error) = &result {
                // Many frames can share one pending protection operation; log it once.
                warn!("Failed to pause DeepSeek goal {goal_id} at its token budget: {}", error.message());
            }
            this.budget_pauses.borrow_mut().remove(&key);
            done.settle(result);
        });
        operation.await
    }

    async fn try_pause_goal(&self, session_id: &str, initial: GoalProjection) -> Res {
        let goal_id = initial.id;
        let still_running = || self.goal_projection(session_id).filter(|latest| latest.id == goal_id && latest.is_active());
        for is_last_attempt in [false, true] {
            let Some(projection) = still_running() else { return Ok(()) };
            if self.thread_goal(session_id, &projection).status != GoalStatus::BudgetLimited {
                return Ok(());
            }
            let error = match self.gateway().pause_goal_for_budget(session_id, &projection.reference()).await {
                Ok(DeepSeekBudgetPause::Paused(paused)) => {
                    if let Some(current) = still_running().filter(|current| current.revision == projection.revision) {
                        self.replace_value(session_id, "goal", current.paused(paused.revision, now_ms()));
                    }
                    return Ok(());
                }
                Ok(DeepSeekBudgetPause::Stale) => JsError::new("DeepSeek isolated goal budget pause stale"),
                Ok(DeepSeekBudgetPause::Unsupported) => JsError::new("DeepSeek isolated goal budget pause unsupported"),
                Err(error) => error,
            };
            self.read_projection_values(session_id).await?;
            let Some(refreshed) = still_running() else { return Ok(()) };
            if is_last_attempt || refreshed.revision == projection.revision {
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) async fn rearm_goal_after_host_restart(&self, session_id: &str) -> Res {
        let Some(watcher) = self.watcher(session_id).filter(|watcher| !watcher.settled.get()) else { return Ok(()) };
        let projection = self.goal_projection(session_id).filter(|projection| {
            watcher.follows(&projection.id) && projection.is_active() && self.thread_goal(session_id, projection).status == GoalStatus::Active
        });
        let Some(projection) = projection else { return Ok(()) };
        let request = json!({ "sessionId": session_id, "ref": projection.reference().to_value() });
        match self.gateway().request("goal.resume", request, Some(&watcher.abort.signal())).await {
            Err(error) if !super::parse::is_already_armed_goal_error(&error) => Err(error),
            _ => Ok(()),
        }
    }

    pub(super) async fn ensure_goal_state_loaded(&self) -> Res {
        let loading = self.goal_state_load.borrow().clone();
        if let Some(loading) = loading {
            return loading.await;
        }
        let this = self.strong();
        let loading = Promise::start(async move {
            let loaded = this.load_goal_state().await;
            if loaded.is_err() {
                // Never cache a rejected load: every later projection frame re-threw it
                // until process restart, even after the operator repaired the file.
                drop(this.goal_state_load.take());
            }
            loaded
        });
        if !loading.is_settled() || matches!(loading.peek(), Some(Ok(()))) {
            self.goal_state_load.replace(Some(loading.clone()));
        }
        loading.await
    }

    async fn load_goal_state(&self) -> Res {
        let Some(file) = &self.options.goal_state_path else { return Ok(()) };
        let Some(raw) = fs::optional(fs::read_text(file).await)? else { return Ok(()) };
        let root = tb_js::json::parse(&raw).map_err(|error| JsError::new(format!("Invalid DeepSeek goal state JSON at {file}")).with_cause(error))?;
        let version = root.f64_prop("version");
        let Some(sessions) = root.obj_prop("sessions").filter(|_| version == Some(1.0) || version == Some(2.0)) else {
            bail!("Unsupported DeepSeek goal state format at {file}");
        };
        for (session_id, state) in entries(sessions) {
            let invalid = || JsError::new(format!("Invalid DeepSeek goal state for session {session_id}"));
            let token_budget = match state.prop("tokenBudget") {
                Some(Value::Null) => None,
                budget => Some(budget.and_then(Value::as_f64).filter(|budget| *budget >= 0.0).ok_or_else(invalid)?),
            };
            // v1's session baseline is deliberately discarded: the native log
            // now reconstructs goal-owned usage, including usage before this process.
            let goal_id = some_text(state, "goalId").ok_or_else(invalid)?;
            self.goal_budgets.borrow_mut().insert(session_id.to_owned(), GoalBudget { goal_id, token_budget });
        }
        Ok(())
    }

    async fn persist_goal_state(&self) -> Res {
        let Some(file) = self.options.goal_state_path.clone() else { return Ok(()) };
        let mut states: Vec<(String, GoalBudget)> = self.goal_budgets.borrow().iter().map(|(id, state)| (id.clone(), state.clone())).collect();
        states.sort_by(|(a, _), (b, _)| locale_compare(a, b));
        let sessions: Map<String, Value> = states
            .into_iter()
            .map(|(session_id, state)| (session_id, obj! { "goalId": state.goal_id, "tokenBudget": state.token_budget.map(number::to_value) }))
            .collect();
        let state = json!({ "version": 2, "sessions": ordered(Value::Object(sessions)) });
        let serialized = format!("{}\n", tb_js::json::stringify_pretty(&state));
        let written = self.goal_state_writes.push(async move {
            fs::mkdir_all(path::dirname(&file), None).await?;
            let temporary = format!("{file}.{}.{}.tmp", std::process::id(), hash::uuid());
            let written = async {
                fs::write(&temporary, serialized, Some(0o600), Flag::Replace).await?;
                fs::rename(&temporary, &file).await
            };
            let written = written.await;
            fs::optional(fs::unlink(&temporary).await)?;
            written
        });
        written.await
    }

    async fn set_goal_budget(&self, session_id: &str, budget: GoalBudget) -> Res {
        self.goal_budgets.borrow_mut().insert(session_id.to_owned(), budget.clone());
        let persisted = self.persist_goal_state().await;
        if persisted.is_err() {
            let mut budgets = self.goal_budgets.borrow_mut();
            if budgets.get(session_id) == Some(&budget) {
                budgets.remove(session_id);
            }
        }
        persisted
    }

    pub(super) async fn delete_goal_budget(&self, session_id: &str) -> Res {
        let previous = self.goal_budgets.borrow_mut().remove(session_id);
        let Some(previous) = previous else { return Ok(()) };
        let persisted = self.persist_goal_state().await;
        if persisted.is_err() {
            self.goal_budgets.borrow_mut().entry(session_id.to_owned()).or_insert(previous);
        }
        persisted
    }

    pub(super) async fn ensure_observed_goal_budget(&self, session_id: &str, goal_id: &str) -> Res {
        if self.budget_of(session_id).is_some_and(|budget| budget.goal_id == goal_id) {
            return Ok(());
        }
        self.set_goal_budget(session_id, GoalBudget { goal_id: goal_id.to_owned(), token_budget: None }).await
    }
}
