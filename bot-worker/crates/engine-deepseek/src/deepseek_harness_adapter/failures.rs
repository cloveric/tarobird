//! Failures the harness reports outside of a turn's own events.
use tb_engine_api::TaskStatus;
use tb_js::json::ValueExt;
use tb_js::{JsError, Res, Value};

use super::Adapter;
use super::jobs::BackgroundEnd;
use super::parse::{NOTHING, some_text};
use super::state::clear;
use crate::clock::now_ms;
use crate::deepseek_harness_failure::{FailureEvidence, FailureOrigin, run_failure};
use crate::deepseek_harness_protocol::rpc_error;

const AGENT_ERROR_GRACE_MS: u64 = 1_000;

impl Adapter {
    pub(super) fn handle_stream_error(&self, payload: &Value) {
        let error = payload.prop("error").unwrap_or(NOTHING);
        let failure = rpc_error(
            error.str_prop("code").unwrap_or("stream-error"),
            error.str_prop("message").unwrap_or("DeepSeek Harness event stream failed"),
            error.prop("details").cloned(),
            None,
        );
        for pending in self.all_pending() {
            self.settle_failure(&pending, failure.clone());
        }
        for watcher in self.all_watchers() {
            self.reject_goal_watcher(&watcher, failure.clone());
        }
    }

    pub(super) fn handle_host_agent_error(&self, payload: &Value) {
        let (Some(session_id), Some(message)) = (some_text(payload, "sessionId"), some_text(payload, "message")) else { return };
        let detail = format!("DeepSeek Harness agent failed: {message}");
        let from_agent = payload.str_prop("source") != Some("reply-stream");
        let failure = if from_agent {
            run_failure(&detail, FailureOrigin::AgentError, "unconfirmed", FailureEvidence::default())
        } else {
            let status = if payload.str_prop("status") == Some("ended") { "ended" } else { "error" };
            run_failure(&detail, FailureOrigin::ReplyStream, status, FailureEvidence { code: payload.prop("code"), ..Default::default() })
        };
        if let Some(pending) = self.pending(&session_id) {
            // A session-level notice cannot overwrite a durable end already observed for this turn.
            let completed_turn = pending.settle_timer.borrow().is_some() && !pending.has_active_turns();
            if !pending.settling.get() && !(completed_turn && from_agent) {
                if from_agent && pending.input_seen.get() && pending.has_active_turns() {
                    // rc.5 broadcasts the agent error before appending the durable turn end.
                    // Let the already admitted turn supply its actual code before falling back.
                    if pending.agent_error_timer.borrow().is_none() {
                        let (failed, failure) = (pending.clone(), failure.clone());
                        let timer = self.timer(AGENT_ERROR_GRACE_MS, move |this| {
                            // Delivery callbacks can stall the session frame chain. If a
                            // durable end was not processed by the deadline, keep it unconfirmed.
                            if failed.cancellation.borrow().is_none() && !failed.settling.get() {
                                this.settle_failure(&failed, failure);
                            }
                        });
                        pending.agent_error_timer.replace(Some(timer));
                    }
                } else {
                    self.settle_failure(&pending, failure.clone());
                }
            }
        }
        if let Some(watcher) = self.watcher(&session_id) {
            self.reject_goal_watcher(&watcher, failure);
        }
    }

    pub(super) async fn handle_host_session_removed(&self, payload: &Value) -> Res {
        let Some(session_id) = payload.str_prop("sessionId").filter(|id| !id.is_empty()) else { return Ok(()) };
        if let Some(sub) = self.subagent(session_id) {
            self.values.borrow_mut().remove(session_id);
            self.expect_settlement_of_removed_subagent(&sub);
            return Ok(());
        }
        // Terminalize live owned jobs BEFORE wiping the ledgers: a start without a
        // finished event left the timeline pairing open, and the restart busy-guard
        // then refused to restart the instance for six hours.
        self.finish_background_turn(session_id, BackgroundEnd::Lost).await;
        self.model_goals.borrow_mut().remove(session_id);
        for job in self.jobs_of(session_id) {
            let Some(owner) = self.job_owner(session_id, &job.id).filter(|_| job.is_live() && job.call_id.is_none()) else { continue };
            let mut ended = (*job).clone();
            ended.status = "failed".to_owned();
            ended.detail = Some(format!("DeepSeek Harness session {session_id} was removed before the background job reported completion"));
            ended.finished_at = Some(now_ms() as f64);
            // The pending turn / watcher is failed below with the removal error.
            let _ = self.emit_background_job_finished(session_id, &owner, &ended).await;
        }
        self.detached_sessions.borrow_mut().remove(session_id);
        self.known_workspaces.borrow_mut().remove(session_id);
        self.configured_sessions.borrow_mut().remove(session_id);
        self.event_seqs.borrow_mut().remove(session_id);
        let routing = self.routing.borrow_mut().remove(session_id);
        let jobs = self.jobs.borrow_mut().shift_remove(session_id);
        let owners = self.job_owners.borrow_mut().remove(session_id);
        drop((routing, jobs, owners));
        for sub in self.subagents_of(session_id) {
            clear(&sub.removal_timer);
            if sub.is_running() {
                // The pending turn / watcher is failed below with the removal error.
                let _ = self.finish_subagent(&sub, TaskStatus::Error, None, true).await;
            }
            self.subagents.borrow_mut().shift_remove(&sub.child_id);
            self.forget_child_session(&sub.child_id);
        }
        let subagents = self.subagents_by_root.borrow_mut().shift_remove(session_id);
        drop(subagents);
        self.task_tokens.borrow_mut().remove(session_id);
        self.pending_subagent_calls.borrow_mut().remove(session_id);
        self.approval_grants.borrow_mut().remove(session_id);
        self.values.borrow_mut().remove(session_id);
        self.ensure_goal_state_loaded().await?;
        self.delete_goal_budget(session_id).await?;
        self.fail_session(session_id, &JsError::new(format!("DeepSeek Harness session {session_id} was removed")));
        Ok(())
    }
}
