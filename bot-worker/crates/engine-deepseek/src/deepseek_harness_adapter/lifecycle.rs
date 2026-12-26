//! Connecting to the harness, picking up after it was gone, and letting go of
//! the Windows Desktop program while nothing uses it.
use std::rc::Rc;

use indexmap::{IndexMap, IndexSet};
use tb_engine_api::errors::{Incomplete, incomplete};
use tb_js::json::ValueExt;
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, bail, spawn, warn};

use super::Adapter;
use super::parse::Job;
use super::state::{clear, wait_for_operation_or_abort};
use crate::deepseek_harness_failure::EXITED_ERROR;
use crate::deepseek_harness_protocol::{FrameHandler, ProtocolHandlers, ReconnectReason};

/// Covers a whole operation, including the gaps between requests, callbacks and
/// file access. Passive reads of cached usage or tasks must not keep a desktop
/// process alive.
pub(super) struct HarnessUse(Rc<Adapter>);

impl Drop for HarnessUse {
    fn drop(&mut self) {
        let users = self.0.harness_users.get() - 1;
        self.0.harness_users.set(users);
        if users == 0 {
            self.0.schedule_idle_check();
        }
    }
}

impl Adapter {
    pub(super) fn use_harness(&self) -> HarnessUse {
        self.cancel_idle_check();
        self.harness_users.set(self.harness_users.get() + 1);
        HarnessUse(self.strong())
    }

    pub(super) fn cancel_idle_check(&self) {
        self.idle_epoch.set(self.idle_epoch.get() + 1);
        clear(&self.idle_timer);
    }

    fn can_check_idle(&self) -> bool {
        !self.destroyed.get()
            && !self.recovering.get()
            && self.releasing_desktop.borrow().is_none()
            && self.harness_users.get() == 0
            && self.event_chains.borrow().is_empty()
            && self.gateway().holds_desktop_installation()
    }

    /// Desktop's updater waits about ten seconds for this exact executable to
    /// exit. Leave time for the status check and process-tree shutdown.
    pub(super) fn schedule_idle_check(&self) {
        if self.idle_timer.borrow().is_some() || !self.can_check_idle() {
            return;
        }
        let timer = self.timer(4_000, |this| {
            clear(&this.idle_timer);
            let (this, epoch) = (this.clone(), this.idle_epoch.get());
            spawn(async move {
                // A failed probe is never evidence of idleness.
                let _ = this.release_idle_desktop(epoch).await;
                if epoch == this.idle_epoch.get() {
                    this.schedule_idle_check();
                }
            });
        });
        self.idle_timer.replace(Some(timer));
    }

    fn has_local_work(&self) -> bool {
        !self.pending_turns.borrow().is_empty()
            || !self.active_sessions.borrow().is_empty()
            || !self.goal_watchers.borrow().is_empty()
            || !self.background_turns.borrow().is_empty()
            || !self.goal_clears.borrow().is_empty()
            || !self.goal_usage_probes.borrow().is_empty()
            || !self.budget_pauses.borrow().is_empty()
            || !self.quota_aborts.borrow().is_empty()
            || !self.buffered_frames.borrow().is_empty()
            || self.jobs.borrow().values().flat_map(|jobs| jobs.values()).any(|job| job.is_live())
            || self.subagents.borrow().values().any(|sub| sub.is_running())
    }

    async fn release_idle_desktop(&self, epoch: u64) -> Res {
        if !self.can_check_idle() || self.has_local_work() {
            return Ok(());
        }
        // Background jobs and schedules can outlive a foreground request. Only
        // the running Harness can establish idleness, not the session list.
        if !self.gateway().desktop_is_idle().await? {
            return Ok(());
        }
        // Even a complete short request or frame during the read invalidates it.
        if epoch != self.idle_epoch.get() || !self.can_check_idle() || self.has_local_work() {
            return Ok(());
        }
        drop(self.connecting.take());
        self.detached_sessions.borrow_mut().extend(self.known_workspaces.borrow().keys().cloned());
        self.forget_session_settings();
        self.command_attachment_field.set(None);
        let closed = Deferred::new();
        self.releasing_desktop.replace(Some(closed.promise()));
        let result = self.gateway().close().await;
        drop(self.releasing_desktop.take());
        closed.settle(result.clone());
        result
    }

    fn forget_session_settings(&self) {
        self.configured_sessions.borrow_mut().clear();
        drop((self.host_default_model.take(), self.host_default_model_read.take()));
    }

    pub(super) fn assert_usable(&self) -> Res {
        if self.destroyed.get() {
            bail!("DeepSeek Harness adapter is destroyed");
        }
        Ok(())
    }

    pub(super) async fn ensure_operational(&self, signal: Option<&AbortSignal>) -> Res {
        self.assert_usable()?;
        let releasing = self.releasing_desktop.borrow().clone();
        if let Some(releasing) = releasing {
            releasing.await?;
            self.assert_usable()?;
            tb_js::abort::check(signal)?;
        }
        let within = |work: Promise<()>| async move {
            match signal {
                Some(signal) => wait_for_operation_or_abort(work, signal).await,
                None => work.await,
            }
        };
        within(self.ensure_connected()).await?;
        let recovery = self.recovery.borrow().as_ref().map(Deferred::promise);
        if let Some(recovery) = recovery {
            within(recovery).await?;
        }
        self.assert_usable()
    }

    /// Requests wait on the returned barrier until the sessions are caught up.
    fn begin_transport_recovery(&self) -> Deferred<()> {
        self.recovering.set(true);
        self.quota_host_generation.set(self.quota_host_generation.get() + 1);
        drop(self.cached_quota.take());
        self.forget_session_settings();
        self.recovery.borrow_mut().get_or_insert_with(Deferred::new).clone()
    }

    fn ensure_connected(&self) -> Promise<()> {
        if let Some(connecting) = self.connecting.borrow().clone() {
            return connecting;
        }
        let this = self.strong();
        let connecting = Promise::start(async move {
            let connected = this.gateway().connect(this.handlers()).await;
            match &connected {
                // A caller can abort while the shared startup continues.
                Ok(()) => this.schedule_idle_check(),
                Err(_) => drop(this.connecting.take()),
            }
            connected
        });
        if !matches!(connecting.peek(), Some(Err(_))) {
            self.connecting.replace(Some(connecting.clone()));
        }
        connecting
    }

    /// The handlers do not keep the adapter alive: the gateway holds them.
    fn handlers(&self) -> ProtocolHandlers {
        let framed = self.this.clone();
        let on_frame: FrameHandler = Rc::new(move |frame| framed.upgrade().map_or_else(|| Promise::resolved(()), |this| this.enqueue_frame(frame)));
        let (disconnected, reconnected) = (self.this.clone(), self.this.clone());
        ProtocolHandlers {
            on_mux_frame: on_frame.clone(),
            on_host_frame: on_frame,
            on_disconnect: Some(Rc::new(move |error| {
                if let Some(this) = disconnected.upgrade() {
                    this.cancel_idle_check();
                    this.begin_transport_recovery();
                    if error.is(EXITED_ERROR) {
                        spawn(async move { this.lose_running_work().await });
                    }
                }
                Promise::resolved(())
            })),
            on_reconnect: Some(Rc::new(move |reason| {
                let Some(this) = reconnected.upgrade() else { return Promise::resolved(()) };
                Promise::start(async move {
                    let recovered = this.recover_transport(reason).await;
                    this.schedule_idle_check();
                    recovered
                })
            })),
        }
    }

    async fn close_process_local_work(&self) {
        // Capture loss before either cleanup drains the sets or yields to a settle timer.
        for pending in self.all_pending() {
            if pending.has_live_background() || pending.needs_background_review.get() {
                pending.background_lost.set(true);
            }
        }
        tokio::join!(self.close_process_local_jobs_after_host_restart(), self.close_process_local_subagents_after_host_restart());
    }

    /// The engine died with all that ran in it. The next engine can take long to start, so this is told at once.
    /// What the engine had sent is read first, because it may hold the end of a turn.
    async fn lose_running_work(&self) {
        let (turns, recovery) = (self.all_pending(), self.recovery.borrow().clone());
        let chains: Vec<_> = self.event_chains.borrow().values().cloned().collect();
        for chain in chains {
            let _ = chain.await;
        }
        if recovery.is_none_or(|recovery| recovery.is_settled()) {
            return;
        }
        self.close_process_local_work().await;
        for pending in turns {
            if pending.settled.get() || pending.settling.get() {
                continue;
            }
            if pending.ended_a_turn.get() && !pending.has_active_turns() && !pending.background_lost.get() {
                self.maybe_settle_completed(&pending);
                continue;
            }
            self.lost_sessions.borrow_mut().insert(pending.session_id.clone());
            self.settle_failure(&pending, incomplete("DeepSeek Harness exited before the turn finished", Incomplete::INTERRUPTED));
        }
    }

    async fn recover_transport(&self, reason: ReconnectReason) -> Res {
        let barrier = self.begin_transport_recovery();
        let restarted = reason == ReconnectReason::HostRestart;
        // Turns that were in flight when the host process died. Replay settles the
        // ones DSH wrote a terminal event for; the rest are dead — nothing will ever
        // stream their turn/end, and while they hold outstanding tool calls the
        // inactivity watchdog stays disarmed, so the user waited out the 6h hard
        // cap with the session's writer slot held.
        let in_flight = if restarted { self.all_pending() } else { Vec::new() };
        let recovered = async {
            if restarted {
                self.close_process_local_work().await;
            }
            self.recover_active_sessions(restarted).await;
            for pending in in_flight {
                let current = self.pending(&pending.session_id).is_some_and(|current| Rc::ptr_eq(&current, &pending));
                if current && !pending.settled.get() {
                    let lost = "DeepSeek Harness restarted while this turn was running; the turn was lost. Please send the message again.";
                    self.settle_failure(&pending, JsError::new(lost));
                }
            }
        };
        recovered.await;
        // Keep admission buffered until every recovery batch is drained. A live
        // frame can arrive while a callback for an older buffered frame awaits;
        // releasing the flag before the drain would let that newer sequence jump
        // ahead and make the remaining buffered frame look stale.
        loop {
            let buffered = self.buffered_frames.take();
            if buffered.is_empty() {
                break;
            }
            for frame in buffered {
                let _ = self.enqueue_frame_now(frame).await;
            }
        }
        self.recovering.set(false);
        let current = self.recovery.borrow().as_ref().is_some_and(|current| current.promise().same(&barrier.promise()));
        if current {
            drop(self.recovery.take());
            barrier.resolve(());
        }
        Ok(())
    }

    async fn recover_active_sessions(&self, rearm_goals: bool) {
        let mut session_ids: IndexSet<String> = self.pending_turns.borrow().keys().cloned().collect();
        let has_live_job = |jobs: &IndexMap<String, Rc<Job>>| jobs.values().any(|job| job.logged && job.is_live());
        session_ids.extend(self.goal_watchers.borrow().keys().cloned());
        session_ids.extend(self.background_turns.borrow().keys().cloned());
        session_ids.extend(self.lost_sessions.take());
        session_ids.extend(self.jobs.borrow().iter().filter(|(_, jobs)| has_live_job(jobs)).map(|(id, _)| id.clone()));
        for session_id in session_ids {
            if let Err(error) = self.recover_session(&session_id, rearm_goals).await {
                self.fail_session(&session_id, &error);
            }
        }
    }

    async fn recover_session(&self, session_id: &str, rearm_goals: bool) -> Res {
        let last_seq = self.event_seqs.borrow().get(session_id).copied().unwrap_or(-1);
        for record in self.read_history_since(session_id, last_seq).await? {
            if let Some(event) = record.prop("event").filter(|event| event.is_object()) {
                self.handle_session_event(session_id, event).await?;
            }
        }
        if let Err(error) = self.reconcile_goal_state(session_id, true).await {
            if let Some(watcher) = self.watcher(session_id) {
                self.reject_goal_watcher(&watcher, error.clone());
            }
            warn!("DeepSeek goal protection failed during recovery {error:?}");
            return Ok(()); // Never rearm an unmetered budgeted goal or fail unrelated ordinary work.
        }
        if rearm_goals { self.rearm_goal_after_host_restart(session_id).await } else { Ok(()) }
    }

    /// Ends whatever runs in a session with this error.
    pub(super) fn fail_session(&self, session_id: &str, error: &JsError) {
        if let Some(pending) = self.pending(session_id) {
            self.settle_failure(&pending, error.clone());
        }
        if let Some(watcher) = self.watcher(session_id) {
            self.reject_goal_watcher(&watcher, error.clone());
        }
    }

    pub(super) async fn destroy(&self) -> Res {
        drop(self.cached_quota.take());
        if self.destroyed.replace(true) {
            return Ok(());
        }
        self.retiring.abort();
        self.cancel_idle_check();
        for abort in self.quota_aborts.take() {
            abort.abort();
        }
        let destroyed = || JsError::new("DeepSeek Harness adapter was destroyed");
        if let Some(recovery) = self.recovery.take() {
            recovery.reject(destroyed());
        }
        for pending in self.all_pending() {
            self.settle_failure(&pending, destroyed());
        }
        for watcher in self.all_watchers() {
            self.reject_goal_watcher(&watcher, destroyed());
            self.cleanup_goal_watcher(&watcher);
        }
        for background in self.background_turns.take().into_values() {
            self.reject_goal_watcher(&background.watcher, destroyed());
        }
        drop(self.model_goals.take());
        for sub in self.subagents.take().into_values() {
            clear(&sub.removal_timer);
            drop((sub.owner.take(), sub.final_text.take()));
            sub.transcript.clear();
        }
        drop((self.subagents_by_root.take(), self.task_tokens.take(), self.pending_subagent_calls.take()));
        drop((self.jobs.take(), self.job_owners.take(), self.values.take()));
        drop((self.event_seqs.take(), self.approval_grants.take()));
        let releasing = self.releasing_desktop.borrow().clone();
        match releasing {
            Some(releasing) => releasing.await,
            None => self.gateway().close().await,
        }
    }
}
