//! Background jobs of a session and the runs that started them.
use std::rc::Rc;

use indexmap::IndexMap;
use tb_engine_api::EngineStreamEvent;
use tb_js::json::ValueExt;
use tb_js::{Res, Value};

use super::Adapter;
use super::parse::Job;
use super::state::{Claim, Owner, Target, deliver};
use crate::clock::now_ms;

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
        let previous = self.jobs.borrow_mut().insert(session_id.to_owned(), current.clone()).unwrap_or_default();
        let active_owner = self.active_claim_for_session(session_id);
        for job in current.values() {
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

    pub(super) async fn close_process_local_jobs_after_host_restart(&self) {
        let sessions: Vec<_> = self.jobs.borrow().iter().map(|(id, jobs)| (id.clone(), jobs.values().cloned().collect::<Vec<_>>())).collect();
        for (session_id, jobs) in sessions {
            for job in jobs {
                let Some(owner) = self.job_owner(&session_id, &job.id).filter(|_| job.is_live()) else { continue };
                let lost = Job {
                    status: "failed".to_owned(),
                    detail: Some("DeepSeek Harness restarted before the background job reported completion".to_owned()),
                    finished_at: Some(now_ms() as f64),
                    ..(*job).clone()
                };
                if let Err(error) = self.emit_background_job_finished(&session_id, &owner, &lost).await {
                    match owner.owner {
                        Owner::Foreground => {
                            if let Some(pending) = self.pending_for_claim(&session_id, &owner) {
                                self.settle_failure(&pending, error);
                            }
                        }
                        Owner::Goal => {
                            if let Some(watcher) = self.watcher_for_claim(&session_id, &owner) {
                                self.reject_goal_watcher(&watcher, error);
                            }
                        }
                    }
                }
            }
        }
        drop((self.jobs.take(), self.job_owners.take()));
    }
}
