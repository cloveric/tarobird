//! Claude's own `/goal`, from what it says on the stream.
use std::rc::Rc;

use tb_engine_api::UserMessageInput;
use tb_js::Value;
use tb_js::json::ValueExt;

use super::ClaudeStreamAdapter;
use super::turn::SendTurn;
use super::types::*;
use crate::native_goal::{
    CLAUDE_GOAL_BLOCK_CAP_NOTIFICATION, ClaudeGoalCommand, ClaudeGoalStdout, ClaudeNativeGoalReceipt, ClaudeNativeGoalUpdate, claude_goal_frame_content,
    claude_local_command_stdout, parse_claude_goal_feedback, parse_claude_goal_stdout,
};

fn message_content(frame: &Value) -> &[Value] {
    frame.prop("message").and_then(|message| message.arr_prop("content")).map(Vec::as_slice).unwrap_or_default()
}

fn block_text(item: &Value) -> Option<&str> {
    (item.str_prop("type") == Some("text")).then(|| item.str_prop("text")).flatten()
}

impl ClaudeStreamAdapter {
    /// Records what Claude itself says about `/goal` on the main thread: the
    /// reply to a goal command, each "not met" verdict of the known goal and the
    /// consecutive-block cap. Claude reports nothing on this stream when the
    /// evaluator ends a goal (settle_goal_turn asks whether one is still set).
    pub(super) fn observe_native_goal(&self, worker: &WorkerRef, frame: &Value) {
        let kind = frame.str_prop("type");
        if !matches!(kind, Some("system" | "assistant" | "user")) || frame.prop("parent_tool_use_id").is_some_and(ValueExt::truthy) {
            return;
        }
        let goal = &worker.goal;
        let turn = goal.turn.read();
        match kind {
            Some("system") => {
                let subtype = frame.str_prop("subtype");
                if subtype == Some("init")
                    && frame.arr_prop("slash_commands").is_some_and(|commands| commands.iter().any(|command| command.as_str() == Some("goal")))
                {
                    self.native_goal_command_seen.set(true);
                }
                // Any blocking Stop hook can reach the cap; it is this goal's only while one is set.
                if subtype == Some("notification")
                    && frame.str_prop("key") == Some(CLAUDE_GOAL_BLOCK_CAP_NOTIFICATION)
                    && goal.armed.get()
                    && !turn.capped.get()
                {
                    turn.capped.set(true);
                    turn.tell(&ClaudeNativeGoalUpdate {
                        state: "active",
                        objective: goal.condition.read().filter(|condition| !condition.is_empty()),
                        message: turn.last_reason.read().filter(|reason| !reason.is_empty()),
                        evaluations: Some(f64::from(turn.verdicts.get())),
                        capped: true,
                    });
                }
            }
            Some("assistant") if frame.prop("local_command_run").and_then(|run| run.str_prop("command")) == Some("goal") => {
                self.native_goal_command_seen.set(true);
                let reply = match claude_local_command_stdout(frame.prop("local_command_source")) {
                    Some(text) => parse_claude_goal_stdout(text),
                    None => parse_claude_goal_stdout(&message_content(frame).iter().filter_map(block_text).collect::<String>()),
                };
                turn.saw_goal.set(true);
                let own = turn.command.is_some() && turn.reply.borrow().is_none();
                if own {
                    *turn.reply.borrow_mut() = Some(reply.clone());
                }
                match reply {
                    ClaudeGoalStdout::Set { condition } => {
                        goal.armed.set(true);
                        *goal.condition.borrow_mut() = Some(condition.clone());
                        turn.verdicts.set(0);
                        turn.last_reason.take();
                        turn.capped.set(false);
                        turn.tell(&ClaudeNativeGoalUpdate { state: "accepted", objective: Some(condition), ..ClaudeNativeGoalUpdate::default() });
                    }
                    ClaudeGoalStdout::Active { condition, .. } => {
                        goal.armed.set(true);
                        *goal.condition.borrow_mut() = Some(condition);
                    }
                    ClaudeGoalStdout::Cleared { condition } => {
                        goal.armed.set(false);
                        *goal.condition.borrow_mut() = Some(condition);
                    }
                    ClaudeGoalStdout::None => goal.armed.set(false),
                    ClaudeGoalStdout::Rejected { message, .. } if own && turn.command == Some("set") => {
                        turn.tell(&ClaudeNativeGoalUpdate { state: "rejected", message: Some(message), ..ClaudeNativeGoalUpdate::default() });
                    }
                    _ => {}
                }
            }
            Some("user") if frame.bool_prop("isSynthetic") == Some(true) => {
                let text = message_content(frame).iter().find_map(block_text);
                let Some(text) = text.filter(|text| text.starts_with("Stop hook feedback:")) else { return };
                let condition = goal.condition.read().filter(|_| goal.armed.get());
                if let Some((condition, reason)) = condition.and_then(|condition| parse_claude_goal_feedback(text, Some(&condition))) {
                    turn.saw_goal.set(true);
                    turn.verdicts.set(turn.verdicts.get() + 1);
                    *turn.last_reason.borrow_mut() = Some(reason.clone());
                    turn.tell(&ClaudeNativeGoalUpdate {
                        state: "active",
                        objective: Some(condition),
                        message: Some(reason),
                        evaluations: Some(f64::from(turn.verdicts.get())),
                        capped: false,
                    });
                } else if !goal.armed.get() {
                    turn.unattributed_feedback.set(true);
                }
            }
            _ => {}
        }
    }

    /// Whether the host's own `/goal` query could be written and answered now,
    /// without waiting behind Claude's work.
    pub(super) fn goal_query_ready(&self, worker: &WorkerRef) -> bool {
        if worker.retired.get() || self.is_destroyed() || !self.native_goal_command_seen.get() {
            return false;
        }
        self.advance_task_notification_queue(worker);
        worker.pending_turn.borrow().is_none()
            && worker.continuation_turn.borrow().is_none()
            && worker.discussion_answer.borrow().is_none()
            && worker.stop_fence.borrow().is_none()
            && !self.task_notification_turn_busy(worker)
            && worker.pending_task_notification.borrow().is_none()
            && worker.queued_task_notifications.borrow().is_empty()
    }

    /// Writes the host's own bare `/goal` and returns Claude's reply, or nothing
    /// when Claude is busy: the query never waits (see send_turn). A local
    /// command: no model request, nothing published, no user turn, and the
    /// observer of the real turn stays in place.
    async fn query_goal(&self, worker: &WorkerRef) -> Option<ClaudeGoalStdout> {
        if !self.goal_query_ready(worker) {
            return None;
        }
        let own = GoalTurnEvidence::new(false, Some("status"), None);
        let content = claude_goal_frame_content(&ClaudeGoalCommand::Status, "");
        let input = UserMessageInput { text: content.first().cloned().unwrap_or_default(), ..UserMessageInput::default() };
        let options = SendTurn { internal: true, goal_evidence: Some(own.clone()), on_prompt_commit: None };
        self.send_turn(worker, content, Rc::new(input), options).await.ok()?;
        own.reply.read()
    }

    /// The worker's current evidence goes back to an unobserved one when its
    /// turn settles; a newer turn's evidence is never replaced.
    pub(super) fn release_goal_evidence(&self, worker: &Worker, pending: &Turn) {
        let current = worker.goal.turn.read();
        if pending.goal_evidence.as_ref().is_some_and(|evidence| Rc::ptr_eq(evidence, &current)) {
            *worker.goal.turn.borrow_mut() = GoalTurnEvidence::new(worker.goal.armed.get(), None, None);
        }
    }

    /// The truthful end of a turn that involved a native goal. A finished turn
    /// proves nothing by itself: the evaluator may have ended the goal (as met,
    /// or as impossible; Claude does not say which), or the turn ended with the
    /// goal still set (the block cap, an evaluator error, background work, a
    /// restored goal). So Claude is asked once, with its own free `/goal`, when
    /// it can answer at once. The receipt says only what Claude stated: a goal is
    /// set, none is set, or it could not be asked. It never claims achievement.
    /// Turns without any goal evidence return nothing and write nothing.
    pub(super) async fn settle_goal_turn(
        &self,
        worker: &WorkerRef,
        goal_command: Option<&ClaudeGoalCommand>,
        turn: &GoalTurnEvidence,
    ) -> Option<ClaudeNativeGoalReceipt> {
        let receipt = self.goal_turn_receipt(worker, goal_command, turn).await?;
        let present = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
        turn.tell(&ClaudeNativeGoalUpdate {
            state: receipt.state,
            objective: present(&receipt.objective),
            message: present(&receipt.last_reason),
            evaluations: receipt.evaluations,
            capped: receipt.capped,
        });
        Some(receipt)
    }

    async fn goal_turn_receipt(
        &self,
        worker: &WorkerRef,
        goal_command: Option<&ClaudeGoalCommand>,
        turn: &GoalTurnEvidence,
    ) -> Option<ClaudeNativeGoalReceipt> {
        let goal = &worker.goal;
        let reply = turn.reply.read();
        let acknowledged = reply.as_ref().is_some_and(|reply| !matches!(reply, ClaudeGoalStdout::Unknown { .. }));
        let present = |text: Option<String>| text.filter(|text| !text.is_empty());
        let mut base = ClaudeNativeGoalReceipt { command: goal_command.map(ClaudeGoalCommand::kind), acknowledged, state: "unverified", ..Default::default() };
        if acknowledged {
            base.verified_by.push("command");
        }
        if goal_command.is_some_and(|command| !matches!(command, ClaudeGoalCommand::Set(_))) {
            // A status or clear command: Claude's own reply is the state.
            return Some(match reply {
                Some(ClaudeGoalStdout::Active { condition, evaluations, last_reason }) => ClaudeNativeGoalReceipt {
                    state: "active",
                    objective: Some(condition),
                    evaluations: Some(evaluations),
                    last_reason: present(last_reason),
                    ..base
                },
                Some(ClaudeGoalStdout::None) => ClaudeNativeGoalReceipt { state: "none", ..base },
                Some(ClaudeGoalStdout::Cleared { condition }) => ClaudeNativeGoalReceipt { state: "none", objective: Some(condition), cleared: true, ..base },
                _ => base,
            });
        }
        if turn.verdicts.get() > 0 || turn.capped.get() {
            base.verified_by.push("stream");
        }
        let rejected = matches!(reply, Some(ClaudeGoalStdout::Rejected { .. }));
        base.rejection = match reply {
            Some(ClaudeGoalStdout::Rejected { reason, message }) => Some((reason, message)),
            Some(ClaudeGoalStdout::Unknown { text }) => Some(("unknown", text)),
            _ => None,
        };
        let (armed, armed_at_start) = (goal.armed.get(), turn.armed_at_start.get());
        let known = armed_at_start || armed || turn.saw_goal.get();
        if goal_command.is_some() {
            // Refused, and no earlier goal is left to speak of.
            if rejected && !armed && !armed_at_start {
                return Some(ClaudeNativeGoalReceipt { state: "none", ..base });
            }
            // Not answered as a command at all: this CLI may not have `/goal`.
            if !acknowledged && !armed && !armed_at_start {
                return Some(base);
            }
        } else if !known && !turn.unattributed_feedback.get() {
            return None;
        }
        let named = present(goal.condition.read());
        let queried = self.query_goal(worker).await;
        let capped = turn.capped.get();
        if let Some(ClaudeGoalStdout::Active { condition, evaluations, last_reason }) = queried {
            base.verified_by.push("query");
            let last_reason = present(last_reason.or_else(|| turn.last_reason.read()));
            return Some(ClaudeNativeGoalReceipt { state: "active", objective: Some(condition), evaluations: Some(evaluations), last_reason, capped, ..base });
        }
        // Some other Stop hook blocked and no goal is known: not a goal turn.
        if goal_command.is_none() && !known {
            return None;
        }
        if queried == Some(ClaudeGoalStdout::None) {
            base.verified_by.push("query");
            return Some(ClaudeNativeGoalReceipt { state: "none", objective: named, ..base });
        }
        Some(ClaudeNativeGoalReceipt { objective: named, last_reason: present(turn.last_reason.read()), capped, ..base })
    }
}
