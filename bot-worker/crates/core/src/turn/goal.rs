//! Goals around an ordinary turn: one that was saved but is no longer watched
//! is paused before it, and Claude reports its native goal during it.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_core_api::{BridgeUpdateGoal, GoalScope};
use tb_engine_api::{Engine, GoalStatus};
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{Res, Value, re};
use tb_locale::host_t;
use tb_media::message_normalizer::NormalizedBridgeMessage;

use super::engine_turn::EngineTurn;
use crate::commands::with_core_goal_command_lock;
use tb_delivery::delivery::{reply_to_message, send_core_markdown};

/// What Claude says about its native goal during one turn.
pub(super) struct NativeGoal {
    claude: bool,
    /// The message sets a new goal: this objective.
    objective: Option<String>,
    /// The message only asks for the goal or clears it.
    query: bool,
    attempt: Cell<u32>,
    attempt_open: Cell<bool>,
    observed: Cell<bool>,
    replacement_rejected: Cell<bool>,
    receipt: RefCell<Option<Value>>,
}

impl NativeGoal {
    pub(super) fn new(engine: Engine, normalized: &NormalizedBridgeMessage) -> Self {
        let claude = engine == Engine::Claude;
        Self {
            claude,
            objective: normalized.goal_objective.clone().filter(|objective| claude && !objective.is_empty()),
            query: claude && re!(r"^\/goal(?:\s+clear)?$", "i").test(trim(&normalized.text)),
            attempt: Cell::new(0),
            attempt_open: Cell::new(false),
            observed: Cell::new(false),
            replacement_rejected: Cell::new(false),
            receipt: RefCell::default(),
        }
    }

    pub(super) fn begin_attempt(&self) -> u32 {
        self.attempt.set(self.attempt.get() + 1);
        self.attempt_open.set(true);
        self.attempt.get()
    }

    pub(super) fn end_attempt(&self, attempt: u32) {
        if attempt == self.attempt.get() {
            self.attempt_open.set(false);
        }
    }

    pub(super) fn answered(&self, receipt: Option<Value>) {
        if receipt.is_some() {
            self.observed.set(true);
        }
        // A repair is another native turn. An earlier active receipt is
        // not evidence of the state after a later unverified attempt.
        self.receipt.replace(receipt);
    }

    pub(super) fn receipt(&self) -> Option<Value> {
        self.receipt.borrow().clone()
    }

    /// The native goal took part in this turn.
    pub(super) fn involved(&self) -> bool {
        self.claude && (self.objective.is_some() || self.observed.get())
    }

    /// This turn worked on the goal, instead of only asking about it.
    pub(super) fn turn_ended(&self) -> bool {
        !self.query && self.involved()
    }

    /// The objective the run card shows from now on, `""` for none.
    fn update<'a>(&self, attempt: u32, update: &'a Value) -> Option<&'a str> {
        // A native callback belongs to one engine attempt. Do not let a
        // late callback from an earlier repair/turn revive its banner.
        if !self.attempt_open.get() || attempt != self.attempt.get() {
            return None;
        }
        self.observed.set(true);
        let (state, objective) = (update.str_prop("state").unwrap_or_default(), update.str_prop("objective"));
        match state {
            "accepted" => self.replacement_rejected.set(false),
            "rejected" if self.objective.is_some() => self.replacement_rejected.set(true),
            _ => {}
        }
        let confirmed_active = state == "active"
            && match &self.objective {
                None => true,
                Some(wanted) => !self.replacement_rejected.get() && objective.is_some_and(|objective| trim(objective) == trim(wanted)),
            };
        let shown = objective.filter(|objective| !self.query && (state == "accepted" || confirmed_active) && !trim(objective).is_empty());
        shown.or_else(|| matches!(state, "rejected" | "none" | "unverified").then_some(""))
    }
}

impl EngineTurn {
    pub(super) fn on_native_goal(&self, attempt: u32, update: &Value) {
        if self.turn.signal.is_aborted() || !self.is_current_turn() {
            return;
        }
        if let (Some(objective), Some(run_card)) = (self.progress.goal.update(attempt, update), &self.run_card) {
            run_card.set_goal_objective(objective);
        }
    }

    fn goal_watched(&self) -> bool {
        self.turn.input.runtime.active_runs.get(&self.turn.normalized.conversation_key).is_some_and(|run| run.goal_watch.get())
    }

    fn goal_scope(&self) -> GoalScope {
        let normalized = &self.turn.normalized;
        GoalScope {
            chat_id: normalized.bridge_chat_id,
            user_id: Some(normalized.bridge_user_id),
            chat_type: Some(normalized.bridge_chat_type.as_str().to_owned()),
            conversation_key: Some(normalized.conversation_key.clone()),
            workspace_override: self.workspace_override.clone(),
            ..GoalScope::default()
        }
    }

    /// A saved Codex goal outlives the host observer. Retain its objective and
    /// counters; only suspend unobserved autonomous work before a normal turn.
    /// Explicit /goal resume reattaches streaming and approval ownership.
    pub(super) async fn pause_unwatched_goal(self: &Rc<Self>) -> Res {
        if self.goal_watched() {
            return Ok(());
        }
        match self.turn.cfg.engine {
            Engine::Codex | Engine::Omp => {
                let this = self.clone();
                with_core_goal_command_lock(&self.turn.input.runtime, &self.turn.normalized.conversation_key, async move { this.pause_saved_goal().await })
                    .await
            }
            Engine::Claude => Ok(()),
            _ => {
                // Preserve the legacy lifecycle for other structured adapters.
                let bridge = &self.turn.input.bridge;
                if bridge.get_thread_goal(self.goal_scope()).await.is_ok_and(|saved| saved.goal.is_some()) {
                    // best-effort for legacy adapters
                    let _ = bridge.clear_thread_goal(self.goal_scope(), false).await;
                }
                Ok(())
            }
        }
    }

    async fn pause_saved_goal(&self) -> Res {
        if self.goal_watched() {
            return Ok(());
        }
        let (bridge, normalized) = (&self.turn.input.bridge, &self.turn.normalized);
        // A failed compatibility/status read must not turn every ordinary
        // message into a goal error. The normal engine path owns recovery.
        let saved = bridge.get_thread_goal(self.goal_scope()).await.ok().and_then(|saved| saved.goal);
        let Some(goal) = saved.filter(|goal| goal.status == GoalStatus::Active && !self.goal_watched()) else { return Ok(()) };
        let paused = bridge
            .update_thread_goal(BridgeUpdateGoal {
                scope: GoalScope { session_id: Some(goal.thread_id), ..self.goal_scope() },
                status: Some(GoalStatus::Paused),
                automatic: true,
                ..BridgeUpdateGoal::default()
            })
            .await?;
        if paused.goal.is_none() {
            return Ok(());
        }
        let text = host_t!(self.turn.locale, "重新连接后，已暂停先前未受监控的目标，目标和用量仍保留；使用 /goal resume 可继续执行。");
        send_core_markdown(&self.turn.input.channel, &normalized.chat_id, &text, reply_to_message(normalized)).await
    }
}
