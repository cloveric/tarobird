//! The swarm of a session: what ACP updates and the board files say about it,
//! its hard ceiling, and how it ends.
use std::rc::Rc;

use tb_config::antigravity_acp_support::antigravity_supports_swarm;
use tb_engine_kit::engine_timeouts::timeout_minutes;
use tb_js::timer;
use tb_js::{JsError, Map, Promise, json, spawn};
use tb_protocol::swarm_member_status::SwarmMemberOutcome;
use tb_state::logical_session::is_logical_session_id;

use super::parse::extract_leading_mention;
use super::types::{Swarm, Worker};
use super::{Adapter, MAX_ENDED_SWARMS, SwarmEnd};
use crate::antigravity_swarm::{
    AcpSwarmMember, AcpSwarmState, ParsedSwarmFiles, SwarmBoard, empty_parsed_swarm_files, has_active_swarm_execution, is_swarm_member_active,
    merge_swarm_snapshots, read_swarm_board_files, read_swarm_board_files_sync,
};

fn is_stale_inactive_file_swarm(swarm: &AcpSwarmState, files: &ParsedSwarmFiles) -> bool {
    if !swarm.active || swarm.stopped_by_user || swarm.timed_out || !files.found || files.active {
        return false;
    }
    let members = files.members_file.as_ref();
    members.is_some_and(|file| file.mtime_ms < swarm.started_at)
        || (files.updated_at > 0.0 && files.updated_at < swarm.started_at)
        || (swarm.baseline_members_sig.is_some() && members == swarm.baseline_members_sig.as_ref())
}

impl Adapter {
    pub async fn check_swarm_version_supported(self: &Rc<Self>) -> bool {
        if let Some(supports) = &self.options.supports_swarm_fn {
            return supports().await.unwrap_or(false);
        }
        if self.options.spawn_fn.is_some() {
            return true;
        }
        let check = {
            let adapter = self.clone();
            let start = move || Promise::start(async move { Ok(antigravity_supports_swarm(&adapter.executable, &adapter.child_env).await) });
            self.swarm_version_supported.borrow_mut().get_or_insert_with(start).clone()
        };
        let supported = check.await.unwrap_or(false);
        if !supported {
            self.swarm_version_supported.take();
        }
        supported
    }

    /// Without a reason a new swarm was started. agy's files call the members of
    /// an ended swarm RUNNING for ever, so this is the only record of its end.
    /// `keep` false: the Bot shuts down, which only interrupts the swarm.
    pub fn note_ended_swarm(&self, session_id: &str, reason: Option<SwarmEnd>, keep: bool) {
        match reason {
            Some(reason) => self.ended_swarm_sessions.borrow_mut().insert(session_id.to_owned(), reason),
            None => self.ended_swarm_sessions.borrow_mut().remove(session_id),
        };
        let Some(store) = self.ended_swarm_store.clone().filter(|_| keep && !is_logical_session_id(session_id)) else { return };
        let mut kept = self.kept_swarm_ends.borrow_mut();
        let known = match reason {
            Some(reason) => kept.insert(session_id.to_owned(), reason),
            None => kept.shift_remove(session_id),
        };
        if known == reason {
            return;
        }
        let last = kept.iter().skip(kept.len().saturating_sub(MAX_ENDED_SWARMS));
        let record = json!({ "sessions": last.map(|(id, reason)| (id.clone(), json!(reason.as_str()))).collect::<Map<_, _>>() });
        let before = self.ended_swarms_saved.borrow().clone();
        self.ended_swarms_saved.replace(Promise::start(async move {
            let _ = before.await;
            let _ = store.write(&record).await;
            Ok(())
        }));
    }

    pub fn ended_swarm(&self, session_id: &str) -> Option<SwarmEnd> {
        self.ended_swarm_sessions.borrow().get(session_id).copied()
    }

    pub fn mark_swarm_ended(&self, worker: &Worker, reason: SwarmEnd, keep: bool) {
        let now = self.now();
        if let Some(swarm) = &mut *worker.swarm.borrow_mut() {
            let state = &mut swarm.state;
            state.active = false;
            match reason {
                SwarmEnd::Stopped => state.stopped_by_user = true,
                SwarmEnd::Timeout => state.timed_out = true,
            }
            state.updated_at = now;
            for member in state.members.values_mut() {
                if matches!(member.state, SwarmMemberOutcome::Working | SwarmMemberOutcome::Waiting | SwarmMemberOutcome::Paused) {
                    member.state = SwarmMemberOutcome::Killed;
                    member.updated_at = Some(now);
                }
            }
        }
        if let Some(session_id) = worker.session_id.get() {
            self.note_ended_swarm(&session_id, Some(reason), keep);
        }
    }

    fn is_swarm_within_hard_cap(&self, worker: &Worker, now: f64) -> bool {
        worker.swarm.borrow().as_ref().is_some_and(|swarm| swarm.is_running() && now - swarm.state.started_at < self.swarm_max_duration_ms as f64)
    }

    /// The start of a running swarm that is past its ceiling.
    pub fn expired_swarm(&self, worker: &Worker, now: f64) -> Option<f64> {
        let swarm = worker.swarm.borrow();
        let state = &swarm.as_ref().filter(|swarm| swarm.is_running())?.state;
        (now - state.started_at >= self.swarm_max_duration_ms as f64).then_some(state.started_at)
    }

    pub fn clear_swarm_ceiling_timer(&self, worker: &Worker) {
        drop(worker.swarm_timer.take());
    }

    pub fn sync_swarm_ceiling_timer(&self, worker: &Rc<Worker>) {
        let started_at = worker.swarm.borrow().as_ref().filter(|swarm| swarm.is_running()).map(|swarm| swarm.state.started_at);
        let Some(started_at) = started_at.filter(|_| !worker.removed.get() && !worker.closing.is_some()) else {
            return self.clear_swarm_ceiling_timer(worker);
        };
        let deadline = started_at + self.swarm_max_duration_ms as f64;
        if worker.swarm_timer.borrow().as_ref().is_some_and(|(known, _)| *known == deadline) {
            return;
        }
        let (adapter, late) = (self.this.clone(), Rc::downgrade(worker));
        let remaining = (deadline - self.now()).max(0.0) as u64;
        let timer = timer::set_timeout(remaining, move || {
            if let (Some(adapter), Some(worker)) = (adapter.upgrade(), late.upgrade()) {
                spawn(async move { adapter.on_swarm_hard_timeout(&worker, started_at).await });
            }
        });
        drop(worker.swarm_timer.replace(Some((deadline, timer))));
    }

    pub async fn on_swarm_hard_timeout(self: &Rc<Self>, worker: &Rc<Worker>, expected_started_at: f64) {
        self.clear_swarm_ceiling_timer(worker);
        let is_same = |ended_too: bool| {
            let swarm = worker.swarm.borrow();
            !worker.removed.get()
                && !worker.closing.is_some()
                && swarm.as_ref().is_some_and(|swarm| swarm.state.started_at == expected_started_at && (ended_too || !swarm.has_ended()))
        };
        if !is_same(false) || !self.is_swarm_active(worker).await || !is_same(true) {
            return;
        }
        // Respect explicit /timeout off only while that turn is in flight; once it settles, sync_swarm_ceiling_timer re-evaluates.
        if worker.turn.get().is_some_and(|turn| !turn.done.get() && turn.timeouts_disabled) {
            return;
        }
        self.mark_swarm_ended(worker, SwarmEnd::Timeout, true);
        worker.clear_wake();
        self.cancel_session(worker);
        let limit = timeout_minutes(self.swarm_max_duration_ms);
        let _ = self.close_worker(worker, Some(JsError::new(format!("Antigravity ACP swarm timed out after {limit} minutes"))), None).await;
    }

    /// `void session/cancel`, when there is still somebody to tell.
    pub fn cancel_session(&self, worker: &Worker) {
        if let Some(session_id) = worker.session_id.get().filter(|_| !worker.exited.get()) {
            worker.connection.notify("session/cancel", json!({ "sessionId": session_id }));
        }
    }

    pub fn sync_swarm_from_file_result(&self, worker: &Rc<Worker>, files: Rc<ParsedSwarmFiles>) -> Rc<ParsedSwarmFiles> {
        if worker.swarm.borrow().as_ref().is_some_and(|swarm| is_stale_inactive_file_swarm(&swarm.state, &files)) {
            return Rc::new(empty_parsed_swarm_files(None));
        }
        if !files.found {
            return files;
        }
        enum Ceiling {
            Keep,
            Sync,
            Clear,
        }
        let mut ceiling = Ceiling::Keep;
        {
            let mut current = worker.swarm.borrow_mut();
            if let Some(swarm) = &mut *current {
                if swarm.has_ended() {
                } else if files.active {
                    swarm.state.active = true;
                    if swarm.state.title.as_deref().is_none_or(str::is_empty)
                        && let Some(title) = files.title.as_ref().filter(|title| !title.is_empty())
                    {
                        swarm.state.title = Some(title.clone());
                    }
                    ceiling = Ceiling::Sync;
                } else if !files.members.is_empty() || files.explicitly_stopped {
                    let merged = merge_swarm_snapshots(Some(&swarm.state), &files);
                    if let Some(merged) = merged.filter(|merged| !merged.active) {
                        swarm.state.active = false;
                        ceiling = Ceiling::Clear;
                        for member in &merged.members {
                            if let Some(existing) = swarm.state.members.get_mut(&member.name.to_lowercase())
                                && member.state != SwarmMemberOutcome::Unknown
                            {
                                existing.state = member.state;
                                existing.inferred_state = Some(false);
                                existing.updated_at = member.updated_at;
                            }
                        }
                    }
                }
            } else if files.active && worker.session_id.get().is_some_and(|session_id| self.ended_swarm(&session_id).is_none()) {
                let now = self.now();
                let started_at = if files.updated_at == 0.0 { now } else { files.updated_at };
                // Ignore already-expired on-disk swarm files from earlier processes instead of killing a freshly resumed session.
                if now - started_at < self.swarm_max_duration_ms as f64 {
                    let members = files.members.iter().map(|member: &AcpSwarmMember| (member.name.to_lowercase(), member.clone()));
                    let state = AcpSwarmState {
                        active: true,
                        title: files.title.clone().filter(|title| !title.is_empty()),
                        started_at,
                        updated_at: started_at,
                        members: members.collect(),
                        posts: files.posts.clone(),
                        ..AcpSwarmState::default()
                    };
                    *current = Some(Swarm { state, owner_turn: None });
                    ceiling = Ceiling::Sync;
                }
            }
        }
        match ceiling {
            Ceiling::Keep => {}
            Ceiling::Sync => self.sync_swarm_ceiling_timer(worker),
            Ceiling::Clear => self.clear_swarm_ceiling_timer(worker),
        }
        files
    }

    pub fn sync_swarm_from_files_sync(&self, worker: &Rc<Worker>) -> Rc<ParsedSwarmFiles> {
        let Some(session_id) = worker.session_id.get() else { return Rc::new(empty_parsed_swarm_files(None)) };
        let known = worker.swarm_file_cache.take();
        let (cache, parsed) = read_swarm_board_files_sync(&self.brain_dir, &session_id, worker.started_at, known.as_ref());
        worker.swarm_file_cache.replace(cache);
        self.sync_swarm_from_file_result(worker, parsed)
    }

    /// The board of this worker with what its files say; a running swarm takes over whether it is still active.
    fn merge_swarm(&self, worker: &Rc<Worker>, files: &ParsedSwarmFiles) -> Option<SwarmBoard> {
        let (merged, follows) = {
            let mut swarm = worker.swarm.borrow_mut();
            let merged = merge_swarm_snapshots(swarm.as_ref().map(|swarm| &swarm.state), files);
            let follows = match (swarm.as_mut().filter(|swarm| !swarm.has_ended()), &merged) {
                (Some(swarm), Some(merged)) => {
                    swarm.state.active = merged.active;
                    true
                }
                _ => false,
            };
            (merged, follows)
        };
        if follows {
            self.sync_swarm_ceiling_timer(worker);
        }
        merged
    }

    pub async fn read_merged_swarm(&self, worker: &Rc<Worker>) -> Option<SwarmBoard> {
        if worker.swarm_has_ended() {
            return None;
        }
        let files = match worker.session_id.get() {
            Some(session_id) => read_swarm_board_files(&self.brain_dir, &session_id, worker.started_at).await,
            None => empty_parsed_swarm_files(None),
        };
        let files = self.sync_swarm_from_file_result(worker, Rc::new(files));
        self.merge_swarm(worker, &files)
    }

    pub async fn should_unwrap_swarm_mention(&self, worker: &Rc<Worker>, text: &str) -> bool {
        let Some(target) = extract_leading_mention(text) else { return false };
        let Some(merged) = self.read_merged_swarm(worker).await.filter(|merged| merged.active) else { return false };
        merged.members.is_empty()
            || merged
                .members
                .iter()
                .any(|member| member.name.to_lowercase() == target && (is_swarm_member_active(member.state) || member.state == SwarmMemberOutcome::Unknown))
    }

    pub async fn is_swarm_active(&self, worker: &Rc<Worker>) -> bool {
        self.read_merged_swarm(worker).await.is_some_and(|merged| merged.active)
    }

    pub async fn has_genuinely_active_swarm_within_cap(&self, worker: &Rc<Worker>) -> bool {
        let merged = self.read_merged_swarm(worker).await;
        has_active_swarm_execution(merged.as_ref()) && self.is_swarm_within_hard_cap(worker, self.now())
    }

    /// The same without waiting for the files, for the check before a restart or an update.
    pub fn has_executing_swarm(&self, worker: &Rc<Worker>, now: f64) -> bool {
        let files = self.sync_swarm_from_files_sync(worker);
        self.is_swarm_within_hard_cap(worker, now) && {
            let swarm = worker.swarm.borrow();
            has_active_swarm_execution(merge_swarm_snapshots(swarm.as_ref().map(|swarm| &swarm.state), &files).as_ref())
        }
    }

    /// The board for the task list, also of a session whose worker is gone.
    pub async fn read_board(&self, worker: Option<&Rc<Worker>>, session_id: &str, asked_as: &str) -> (Option<SwarmBoard>, Rc<ParsedSwarmFiles>) {
        let live_since = worker.map_or(f64::INFINITY, |worker| worker.started_at);
        let files = Rc::new(read_swarm_board_files(&self.brain_dir, session_id, live_since).await);
        let files = match worker {
            Some(worker) => self.sync_swarm_from_file_result(worker, files),
            None => files,
        };
        if let Some(worker) = worker.filter(|worker| worker.swarm.borrow().is_some()) {
            return (self.merge_swarm(worker, &files), files);
        }
        let ended = self.ended_swarm(session_id).or_else(|| self.ended_swarm(asked_as)).map(|reason| AcpSwarmState {
            stopped_by_user: reason == SwarmEnd::Stopped,
            timed_out: reason == SwarmEnd::Timeout,
            started_at: files.updated_at,
            updated_at: self.now(),
            ..AcpSwarmState::default()
        });
        (merge_swarm_snapshots(ended.as_ref(), &files), files)
    }
}
