//! Native thread goals: read, set, change, follow and clear.
use std::cell::Cell;
use std::rc::Rc;

use tb_engine_api::{
    AppPlatformTools, ClearGoal, EngineStreamEvent, GoalStatus, GoalWatchMode, IsCurrentSession, SetGoal, ThreadGoal, ThreadGoalResponse, UpdateGoal, WatchGoal,
};
use tb_engine_kit::abort_race::race_abort;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::timer::{Timer, set_interval, set_timeout};
use tb_js::{Deferred, JsError, Promise, Res, bail, json, obj};
use tb_protocol::approval_mode::ApprovalMode;
use tb_state::logical_session::is_logical_session_id;

use super::errors::{NO_CODEX_THREAD, timed_out_generation};
use super::readers::read_goal_response;
use super::rpc::RequestOptions;
use super::threads::WhenGone;
use super::turn::GoalWatcher;
use super::{CODEX_APP_SERVER_GOAL_RPC_TIMEOUT_MS, CODEX_GOAL_FINAL_TURN_TIMEOUT_MS, CodexAppServerAdapter, next_turn};

/// How often watch_goal polls the goal status as a fallback. A long multi-turn goal
/// can miss the live terminal thread/goal/updated event, which would otherwise hang the
/// watch (and the caller's active-run slot) forever — the instance then looks permanently
/// "busy" and refuses to restart. Polling guarantees the watch resolves when the goal ends.
const GOAL_WATCH_POLL_MS: u64 = 30_000;
const GOAL_POLL_TIMEOUTS_BEFORE_DESTROY: u32 = 2;
const OBSERVER_ACTIVE: &str = "A Codex goal observer is already active for this thread";

pub(super) fn goal_rpc() -> RequestOptions {
    goal_poll().destroy_on_timeout()
}

/// The background goal poll shares the child with every concurrent turn, so a
/// single slow poll must never destroy it — destroy_on_timeout there would reject
/// ALL unrelated pending turns for one thread's laggy goal read, contradicting
/// the adapter's thread-scoped-failure policy. Interactive goal RPCs keep
/// `goal_rpc` (an operator command on a wedged child must not
/// shadow-fail); the poll escalates to destroy only after
/// GOAL_POLL_TIMEOUTS_BEFORE_DESTROY consecutive timeouts, which indicates a
/// genuinely wedged child rather than momentary load.
fn goal_poll() -> RequestOptions {
    RequestOptions::within(CODEX_APP_SERVER_GOAL_RPC_TIMEOUT_MS)
}

fn origin(automatic: bool) -> &'static str {
    if automatic { "automatic" } else { "user" }
}

async fn assert_current_goal_session(session_id: &str, thread_id: &str, check: Option<&IsCurrentSession>) -> Res {
    if let Some(check) = check
        && (thread_id != session_id || !check().await?)
    {
        bail!("Codex goal session binding changed");
    }
    Ok(())
}

/// Names the thread only when it is not the one that was asked for.
fn moved(thread_id: String, session_id: &str) -> Option<String> {
    (thread_id != session_id).then_some(thread_id)
}

impl CodexAppServerAdapter {
    async fn goal_thread(&self, session_id: &str, workspace_override: Option<&str>, when_gone: WhenGone) -> Res<String> {
        let options = self.load_runtime_options(None).await?;
        self.ensure_initialized(&options, None).await?;
        let cwd = workspace_override.unwrap_or(&self.cwd);
        self.resolve_thread_for_message_with_retry(session_id, &options, cwd, None::<&AppPlatformTools>, when_gone, None).await
    }

    pub(super) async fn goal(&self, session_id: &str, workspace_override: Option<&str>) -> Res<ThreadGoalResponse> {
        // No native thread, no goal. A status query starts neither Codex nor a thread.
        if is_logical_session_id(session_id) {
            return Ok(ThreadGoalResponse::default());
        }
        let thread_id = self.goal_thread(session_id, workspace_override, WhenGone::Fail).await?;
        self.wait_for_goal_setup(&thread_id).await?;
        let seen = self.goal_watcher(&thread_id).map(|watcher| (watcher.revision.get(), watcher));
        let result = self.request("thread/goal/get", json!({ "threadId": thread_id }), goal_rpc()).await?;
        self.answer_goal(session_id, thread_id, seen, read_goal_response(&result)?)
    }

    /// Tells the pursuit's observer what a read or change found, unless a newer
    /// event already did.
    fn answer_goal(&self, session_id: &str, thread_id: String, seen: Option<(u64, Rc<GoalWatcher>)>, response: ThreadGoalResponse) -> Res<ThreadGoalResponse> {
        if let Some((revision, watcher)) = seen
            && self.is_watched_by(&thread_id, &watcher)
            && watcher.revision.get() == revision
        {
            self.observe_goal_state(&thread_id, &watcher, response.goal.clone());
        }
        Ok(ThreadGoalResponse { session_id: moved(thread_id, session_id), ..response })
    }

    pub(super) async fn set_goal(&self, session_id: &str, input: SetGoal) -> Res<ThreadGoalResponse> {
        let thread_id = self.goal_thread(session_id, input.workspace_override.as_deref(), WhenGone::Start).await?;
        if self.goal_watchers.borrow().contains_key(&thread_id) {
            bail!("{OBSERVER_ACTIVE}");
        }
        self.request("thread/goal/clear", json!({ "threadId": thread_id, "origin": "user" }), goal_rpc()).await?;
        self.unused_threads.borrow_mut().remove(&thread_id);
        let params = json!({
            "threadId": thread_id, "origin": "user", "status": "active", "objective": input.objective, "tokenBudget": input.token_budget.flatten(),
        });
        let result = self.request("thread/goal/set", params, goal_rpc()).await?;
        Ok(ThreadGoalResponse { session_id: moved(thread_id, session_id), ..read_goal_response(&result)? })
    }

    /// Patches the native goal; never clears its identity, status or usage implicitly.
    pub(super) async fn update_goal(&self, session_id: &str, input: UpdateGoal) -> Res<ThreadGoalResponse> {
        if is_logical_session_id(session_id) {
            bail!("{NO_CODEX_THREAD}");
        }
        let thread_id = self.goal_thread(session_id, input.workspace_override.as_deref(), WhenGone::Fail).await?;
        self.wait_for_goal_setup(&thread_id).await?;
        assert_current_goal_session(session_id, &thread_id, input.is_current_session.as_ref()).await?;
        let seen = self.goal_watcher(&thread_id).map(|watcher| (watcher.revision.get(), watcher));
        let params = obj! {
            "threadId": thread_id, "origin": origin(input.automatic), "objective" ?: input.objective.as_ref(),
            "status" ?: input.status.map(GoalStatus::as_str), "tokenBudget" ?: input.token_budget,
        };
        let result = self.request("thread/goal/set", params, goal_rpc()).await?;
        self.answer_goal(session_id, thread_id, seen, read_goal_response(&result)?)
    }

    async fn wait_for_goal_setup(&self, thread_id: &str) -> Res {
        let mut watcher = self.goal_watcher(thread_id);
        while let Some(waiting) = watcher {
            waiting.setup_done.clone().await?;
            if self.is_watched_by(thread_id, &waiting) {
                return Ok(());
            }
            watcher = self.goal_watcher(thread_id);
        }
        Ok(())
    }

    /// Register before the native mutation so autonomous events cannot outrun the
    /// observer. Resume/observe preserve native identity, objective and accounting.
    pub(super) async fn watch_goal(&self, session_id: &str, input: WatchGoal) -> Res<ThreadGoalResponse> {
        let signal = input.abort_signal.as_ref();
        tb_js::abort::check(signal)?;
        // Only setting a new goal is setup and may start the thread it will live on.
        let existing_goal = matches!(input.mode, Some(GoalWatchMode::Resume | GoalWatchMode::Observe));
        if existing_goal && is_logical_session_id(session_id) {
            bail!("{NO_CODEX_THREAD}");
        }
        let options = self.load_runtime_options(None).await?;
        self.ensure_initialized(&options, None).await?;
        tb_js::abort::check(signal)?;
        let cwd = input.workspace_override.as_deref().unwrap_or(&self.cwd);
        let when_gone = if existing_goal { WhenGone::Fail } else { WhenGone::Start };
        let thread_id = self.resolve_thread_for_message_with_retry(session_id, &options, cwd, None, when_gone, None).await?;
        assert_current_goal_session(session_id, &thread_id, input.is_current_session.as_ref()).await?;
        tb_js::abort::check(signal)?;
        if self.goal_watchers.borrow().contains_key(&thread_id) {
            bail!("{OBSERVER_ACTIVE}");
        }

        let setup = Deferred::new();
        let on_approval_request = input.on_approval_request.clone().filter(|_| self.current_approval_mode.get() == ApprovalMode::Normal);
        let watcher = Rc::new(GoalWatcher::new(
            input.source_message_id.clone(),
            input.on_engine_event.clone(),
            on_approval_request,
            input.on_approval_request.clone(),
            setup.promise(),
        ));
        self.goal_watchers.borrow_mut().insert(thread_id.clone(), watcher.clone());
        let listener = signal.map(|signal| {
            let stopped = watcher.clone();
            let end = move || {
                let latest = stopped.latest_goal.borrow().clone();
                stopped.resolve(latest);
            };
            if signal.is_aborted() {
                end();
            }
            signal.on_abort(move |_| end())
        });

        let goal_set_started = Cell::new(false);
        let mut outcome = self.pursue_goal(session_id, &thread_id, &watcher, &setup, &input, &goal_set_started).await;
        if let Err(error) = &outcome {
            setup.reject(error.clone());
        }
        setup.resolve(());
        watcher.interactions.abort();
        watcher.clear_final_turn_timer();
        // Stop only this observer's exact autonomous turn. Automatic teardown is
        // not a new user goal mutation and must not manufacture user provenance.
        if goal_set_started.get() && tb_engine_api::is_aborted(signal) && self.is_watched_by(&thread_id, &watcher) {
            // Setup may have failed after the native mutation. Cleanup already
            // owns this exact thread and must not await its rejected setup barrier
            // or resolve the old session into a different fallback thread.
            if let Err(error) = self.clear_resolved_thread_goal(&thread_id, "automatic").await {
                outcome = Err(error);
            }
        }
        if let Some(turn_id) = watcher.active_turn_id.borrow().as_deref() {
            self.remember_retired_turn(&thread_id, turn_id);
        }
        if self.is_watched_by(&thread_id, &watcher) {
            self.goal_watchers.borrow_mut().shift_remove(&thread_id);
        }
        drop(listener);
        self.notify_idle_waiters_if_idle();
        // The answers to its open questions go out before the end is known.
        next_turn().await;
        outcome
    }

    async fn pursue_goal(
        &self,
        session_id: &str,
        thread_id: &str,
        watcher: &Rc<GoalWatcher>,
        setup: &Deferred<()>,
        input: &WatchGoal,
        goal_set_started: &Cell<bool>,
    ) -> Res<ThreadGoalResponse> {
        let signal = input.abort_signal.as_ref();
        let stopped = || Ok(ThreadGoalResponse { goal: None, session_id: Some(thread_id.to_owned()) });
        let announce = || match &input.on_engine_event {
            Some(sink) => sink(EngineStreamEvent::Session { session_id: Some(thread_id.to_owned()) }),
            None => Promise::resolved(()),
        };
        match signal {
            Some(signal) => race_abort(announce, signal, || ()).await?,
            None => announce().await?,
        }
        if tb_engine_api::is_aborted(signal) {
            return stopped();
        }
        assert_current_goal_session(session_id, thread_id, input.is_current_session.as_ref()).await?;
        tb_js::abort::check(signal)?;
        let mode = input.mode.unwrap_or(GoalWatchMode::Replace);
        if mode == GoalWatchMode::Replace {
            // This clear belongs to setup, not to the new pursuit. Its notification
            // must not resolve the observer before the replacement is even set.
            self.request("thread/goal/clear", json!({ "threadId": thread_id, "origin": "user" }), goal_rpc()).await?;
            self.unused_threads.borrow_mut().remove(thread_id);
            if tb_engine_api::is_aborted(signal) {
                return stopped();
            }
        }
        assert_current_goal_session(session_id, thread_id, input.is_current_session.as_ref()).await?;
        tb_js::abort::check(signal)?;
        watcher.accept_goal_events.set(true);
        let revision = watcher.revision.get();
        goal_set_started.set(mode != GoalWatchMode::Observe);
        let initial = match mode {
            GoalWatchMode::Observe => self.request("thread/goal/get", json!({ "threadId": thread_id }), goal_rpc()),
            GoalWatchMode::Resume => {
                let params = obj! { "threadId": thread_id, "origin": "user", "status": "active", "tokenBudget" ?: input.token_budget };
                self.request("thread/goal/set", params, goal_rpc())
            }
            GoalWatchMode::Replace => {
                let params = json!({
                    "threadId": thread_id, "origin": "user", "objective": input.objective, "tokenBudget": input.token_budget.flatten(), "status": "active",
                });
                self.request("thread/goal/set", params, goal_rpc())
            }
        };
        let initial_goal = read_goal_response(&initial.await?)?.goal;
        if watcher.revision.get() == revision {
            self.observe_goal_state(thread_id, watcher, initial_goal);
        }
        setup.resolve(());

        let _poll = self.poll_goal(thread_id, watcher);
        let goal = watcher.terminal.promise().await?;
        Ok(ThreadGoalResponse { goal, session_id: moved(thread_id.to_owned(), session_id) })
    }

    fn poll_goal(&self, thread_id: &str, watcher: &Rc<GoalWatcher>) -> Timer {
        let (this, watcher, thread_id) = (self.clone(), watcher.clone(), thread_id.to_owned());
        let (polling, timeouts) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(0_u32)));
        set_interval(GOAL_WATCH_POLL_MS, move || {
            let (this, watcher, thread_id, polling, timeouts) = (this.clone(), watcher.clone(), thread_id.clone(), polling.clone(), timeouts.clone());
            tb_js::spawn(async move {
                if polling.get() {
                    // Its time may run out in this very moment.
                    next_turn().await;
                }
                if polling.get() || !this.still_pursues(&thread_id, &watcher) {
                    return;
                }
                polling.set(true);
                let revision = watcher.revision.get();
                let answer = this.request("thread/goal/get", json!({ "threadId": thread_id }), goal_poll()).await;
                polling.set(false);
                if !this.still_pursues(&thread_id, &watcher) {
                    return;
                }
                let read = answer.and_then(|answer| {
                    timeouts.set(0);
                    read_goal_response(&answer)
                });
                match read {
                    // A response to an older read cannot replace a newer live event.
                    Ok(response) if watcher.revision.get() == revision => this.observe_goal_state(&thread_id, &watcher, response.goal),
                    Ok(_) => {}
                    Err(error) => match timed_out_generation(&error) {
                        None => watcher.reject(error),
                        Some(generation) => {
                            timeouts.set(timeouts.get() + 1);
                            if timeouts.get() >= GOAL_POLL_TIMEOUTS_BEFORE_DESTROY {
                                drop(this.shut_down(Some(generation), None));
                            }
                        }
                    },
                }
            });
        })
    }

    fn still_pursues(&self, thread_id: &str, watcher: &Rc<GoalWatcher>) -> bool {
        self.is_watched_by(thread_id, watcher) && !watcher.terminal_delivered.get()
    }

    pub(super) fn observe_goal_state(&self, thread_id: &str, watcher: &Rc<GoalWatcher>, goal: Option<ThreadGoal>) {
        if watcher.terminal_delivered.get() {
            return;
        }
        *watcher.latest_goal.borrow_mut() = goal;
        watcher.has_goal_state.set(true);
        watcher.revision.set(watcher.revision.get() + 1);
        self.settle_goal_after_final_turn(thread_id, watcher);
    }

    pub(super) fn refresh_goal_state(&self, thread_id: &str, watcher: &Rc<GoalWatcher>) {
        // Mutation replies precede ordered notifications. A prior pause/complete/
        // clear can arrive after a replacement or resume, and even a turn ID does
        // not identify the current goal revision. Confirm transitions against the
        // native state. Coalesce bursts, and read again only for an intervening event.
        watcher.revision.set(watcher.revision.get() + 1);
        watcher.refresh_pending.set(true);
        if watcher.refresh_in_flight.replace(true) {
            return;
        }
        let (this, watcher, thread_id) = (self.clone(), watcher.clone(), thread_id.to_owned());
        tb_js::spawn(async move {
            if let Err(error) = this.confirm_goal_state(&thread_id, &watcher).await
                && this.still_pursues(&thread_id, &watcher)
            {
                watcher.reject(error);
            }
            watcher.refresh_in_flight.set(false);
        });
    }

    async fn confirm_goal_state(&self, thread_id: &str, watcher: &Rc<GoalWatcher>) -> Res {
        watcher.setup_done.clone().await?;
        // The end of its last turn, arriving together with the notification, makes the read needless.
        next_turn().await;
        while watcher.refresh_pending.get() && self.still_pursues(thread_id, watcher) {
            watcher.refresh_pending.set(false);
            let revision = watcher.revision.get();
            let result = self.request("thread/goal/get", json!({ "threadId": thread_id }), goal_poll()).await?;
            if !self.still_pursues(thread_id, watcher) {
                return Ok(());
            }
            if watcher.revision.get() == revision {
                self.observe_goal_state(thread_id, watcher, read_goal_response(&result)?.goal);
            }
        }
        Ok(())
    }

    pub(super) fn settle_goal_after_final_turn(&self, thread_id: &str, watcher: &Rc<GoalWatcher>) {
        let status = watcher.latest_goal.borrow().as_ref().map(|goal| goal.status);
        let final_answer_expected = matches!(status, Some(GoalStatus::Complete | GoalStatus::BudgetLimited));
        if !final_answer_expected {
            watcher.clear_final_turn_timer();
        }
        // An inactive goal is retained natively, but no longer pursues another turn.
        if !watcher.has_goal_state.get() || status == Some(GoalStatus::Active) {
            watcher.clear_final_turn_timer();
            return;
        }
        if watcher.active_turn_id.borrow().is_none() {
            if watcher.terminal_delivered.replace(true) {
                return;
            }
            let final_text = watcher.final_text.borrow().clone();
            if let Some(text) = final_text.filter(|text| !trim(text).is_empty()) {
                self.emit_goal_result(thread_id, text);
            }
            let latest = watcher.latest_goal.borrow().clone();
            watcher.resolve(latest);
        } else if final_answer_expected && watcher.final_turn_timer.borrow().is_none() {
            // Pause/clear stop future pursuit but let an existing native turn drain,
            // matching native CLI semantics; they do not impose a new turn deadline.
            // Native update_goal(complete) can precede the assistant's final answer.
            // Keep streaming until that owned turn ends, with a bounded failure path
            // if its completion notification never arrives.
            let (this, waiting, thread_id) = (self.clone(), watcher.clone(), thread_id.to_owned());
            let timer = set_timeout(CODEX_GOAL_FINAL_TURN_TIMEOUT_MS, move || {
                let turn_id = waiting.active_turn_id.borrow().clone();
                this.interrupt_turn(&thread_id, turn_id.as_deref());
                waiting.reject(JsError::new("Codex goal ended but its final native turn did not finish in time"));
            });
            *watcher.final_turn_timer.borrow_mut() = Some(timer);
        }
    }

    pub(super) async fn clear_goal(&self, session_id: &str, input: ClearGoal) -> Res<(bool, Option<String>)> {
        if is_logical_session_id(session_id) {
            return Ok((false, None));
        }
        let thread_id = self.goal_thread(session_id, input.workspace_override.as_deref(), WhenGone::Fail).await?;
        self.wait_for_goal_setup(&thread_id).await?;
        assert_current_goal_session(session_id, &thread_id, input.is_current_session.as_ref()).await?;
        let cleared = self.clear_resolved_thread_goal(&thread_id, origin(input.automatic)).await?;
        Ok((cleared, moved(thread_id, session_id)))
    }

    /// Caller has established ownership and setup ordering for this exact thread.
    async fn clear_resolved_thread_goal(&self, thread_id: &str, origin: &str) -> Res<bool> {
        let watcher = self.goal_watcher(thread_id);
        if let Some(watcher) = &watcher {
            watcher.stopping.set(true);
            watcher.interactions.abort();
        }
        let result = self.request("thread/goal/clear", json!({ "threadId": thread_id, "origin": origin }), goal_rpc()).await;
        // Send even if clear fails: a stop request must still reach its owned
        // native turn. Completed turns remove their ID before this continuation.
        if let Some(watcher) = &watcher {
            let turn_id = watcher.active_turn_id.borrow().clone();
            self.interrupt_turn(thread_id, turn_id.as_deref());
        }
        let result = result?;
        // The clear RPC confirms absence even when the notification was missed.
        // Never return the previous active goal from a successful clear.
        if let Some(watcher) = watcher {
            watcher.latest_goal.borrow_mut().take();
            watcher.has_goal_state.set(true);
            watcher.resolve(None);
        }
        Ok(result.bool_prop("cleared") == Some(true))
    }
}
