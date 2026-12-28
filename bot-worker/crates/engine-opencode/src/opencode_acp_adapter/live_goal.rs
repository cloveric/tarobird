//! OpenCode acknowledges /goal before autonomous rounds start. Keep the
//! original turn until the parent session reports a terminal goal state.
use std::cell::OnceCell;
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::{LiveGoalAction, LiveGoalObserver};
use tb_js::json::ValueExt;
use tb_js::{Deferred, JsError, Promise, Value, json, spawn};
use tokio::time::timeout;

use super::goal_text::{format_goal_ack, format_goal_refusal, format_goal_status};
use super::parse::as_acp_error;
use super::types::{GoalAction, GoalState, Turn, Worker};
use super::{OpenCodeAcpAdapter, with_timeout};

#[derive(Default)]
pub(super) struct LiveGoal {
    observer: Option<LiveGoalObserver>,
    identity: OnceCell<GoalState>,
    started: Deferred<()>,
    ended: Deferred<Option<GoalState>>,
}

fn unquote(objective: &str) -> &str {
    let text = objective.trim();
    for (open, close) in [('"', '"'), ('\'', '\''), ('“', '”'), ('‘', '’')] {
        if let Some(inner) = text.strip_prefix(open).and_then(|s| s.strip_suffix(close)) {
            return inner.trim();
        }
    }
    text
}

fn same_objective(wanted: &str, actual: &str) -> bool {
    unquote(wanted).split_whitespace().eq(unquote(actual).split_whitespace())
}

impl LiveGoal {
    pub fn new(observer: Option<LiveGoalObserver>) -> Self {
        Self { observer, ..Self::default() }
    }

    pub fn enabled(&self) -> bool {
        self.observer.is_some()
    }

    pub fn observed(&self) -> bool {
        self.identity.get().is_some()
    }

    fn running(&self) -> bool {
        self.observed() && !self.ended.is_settled()
    }

    pub fn dispose(&self) {
        self.started.resolve(());
        if !self.ended.is_settled() && self.observed() {
            self.ended.reject(JsError::new("OpenCode goal session closed"));
        }
    }

    async fn wait_start(&self) {
        // The first goal event may arrive before OR after the prompt ACK.
        // Only bound the handshake for older command-only servers.
        let _ = timeout(Duration::from_secs(3), self.started.promise()).await;
    }

    pub async fn follow(&self) {
        self.wait_start().await;
        if self.running() {
            let _ = self.ended.promise().await;
        }
    }

    fn accepts(&self, raw: &Value, turn: &Turn, previous: Option<&GoalState>) -> bool {
        if !self.enabled() || self.ended.is_settled() {
            return true;
        }
        if raw.is_null() {
            return self.observed();
        }
        let Some(objective) = raw.str_prop("objective") else { return false };
        if let Some(own) = self.identity.get() {
            return match own.id.as_deref() {
                Some(id) => raw.str_prop("id") == Some(id),
                None => own.objective == objective,
            };
        }
        // A replay of the prior paused state is not a resume acknowledgement.
        if raw.str_prop("status").is_some_and(|status| status != "active") {
            return false;
        }
        // OpenCode normalizes whitespace and quotes in slash arguments.
        // Prefer the native ID for subsequent events and for a known resume.
        if let Some(id) = previous.and_then(|goal| goal.id.as_deref())
            && turn.goal_action == Some(GoalAction::Resume)
        {
            return raw.str_prop("id") == Some(id);
        }
        turn.goal_objective.as_deref().is_none_or(|wanted| same_objective(wanted, objective))
    }
}

impl Worker {
    pub(super) fn goal_complete(&self) -> bool {
        self.goal.borrow().as_ref().is_some_and(|g| matches!(g.status.as_str(), "complete" | "achieved" | "completed"))
    }

    pub(super) fn accept_goal(&self, raw: &Value) -> bool {
        self.active_turn().is_none_or(|turn| turn.live_goal.accepts(raw, &turn, self.goal.borrow().as_ref()))
    }

    pub(super) fn observe_goal(self: &Rc<Self>) {
        let Some(turn) = self.active_turn() else { return };
        let live = &turn.live_goal;
        let Some(observer) = &live.observer else { return };
        let goal = self.goal.borrow().clone();
        if let Some(goal) = &goal
            && !live.ended.is_settled()
            && live.identity.set(goal.clone()).is_ok()
        {
            live.started.resolve(());
            if goal.status == "active" && !turn.stop_requested.get() {
                let (worker, own) = (Rc::downgrade(self), Rc::downgrade(&turn));
                observer(&goal.objective, Rc::new(move |action| worker.upgrade()?.control_goal(&own.upgrade()?, action)));
            }
        }
        if live.observed() && goal.as_ref().is_none_or(|goal| goal.status != "active") {
            live.ended.resolve(goal);
        }
    }

    fn control_goal(&self, turn: &Rc<Turn>, action: LiveGoalAction) -> Option<Promise<String>> {
        if !self.is_current_turn(turn) || turn.stop_requested.get() || !turn.live_goal.running() {
            return None;
        }
        let locale = turn.locale;
        let command = match action {
            LiveGoalAction::Status => return Some(Promise::resolved(format_goal_status(self.goal.borrow().as_ref(), locale))),
            LiveGoalAction::Pause => GoalAction::Pause,
            LiveGoalAction::Clear => GoalAction::Clear,
        };
        let request = self.goal_command(command);
        let ended = turn.live_goal.ended.promise();
        Some(Promise::start(async move {
            if let Err(error) = with_timeout(request, 10_000, "OpenCode goal control timed out").await {
                let error = as_acp_error(&error);
                return format_goal_refusal(error.message(), locale).ok_or(error);
            }
            let goal = with_timeout(ended, 10_000, "OpenCode goal state not confirmed").await?;
            Ok(match (command, goal.as_ref()) {
                (GoalAction::Clear, None) => format_goal_ack(command, None, None, locale),
                (GoalAction::Pause, Some(g)) if g.status == "paused" => format_goal_ack(command, Some(g), None, locale),
                _ => format_goal_status(goal.as_ref(), locale),
            })
        }))
    }

    fn goal_command(&self, action: GoalAction) -> Promise<Value> {
        let text = match action {
            GoalAction::Pause => "/goal pause",
            GoalAction::Clear => "/goal clear",
            _ => unreachable!(),
        };
        self.connection().request(
            "session/prompt",
            json!({
                "sessionId": self.session(), "prompt": [{ "type": "text", "text": text }]
            }),
        )
    }
}

impl OpenCodeAcpAdapter {
    // Once the prompt was acknowledged session/cancel no longer stops its
    // autonomous round. Pause future rounds first, then close this session.
    pub(super) fn stop_goal(&self, worker: &Rc<Worker>, turn: &Rc<Turn>, reason: JsError, grace_ms: u64) {
        let (adapter, worker, turn) = (self.clone(), worker.clone(), turn.clone());
        spawn(async move {
            let pause = async {
                turn.live_goal.wait_start().await;
                if worker.is_current_turn(&turn) && turn.live_goal.running() {
                    let _ = worker.goal_command(GoalAction::Pause).await;
                }
            };
            let _ = timeout(Duration::from_millis(adapter.0.cancel_grace_ms), pause).await;
            if worker.is_current_turn(&turn) {
                let _ = adapter.close_worker(&worker, Some(reason), Some(grace_ms)).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::same_objective;

    #[test]
    fn opencode_matches_quoted_goal_arguments_but_not_a_different_goal() {
        assert!(same_objective("“修好登录页”", "修好登录页"));
        assert!(same_objective("‘  ship\nit  ’", "ship it"));
        assert!(same_objective("\" ship   it \"", "ship it"));
        assert!(!same_objective("ship it", "skip it"));
        assert!(!same_objective("‘unfinished", "unfinished"));
    }
}
