//! The state the harness reports per session, and reading it from the history.
use std::collections::HashMap;
use std::rc::Rc;

use tb_engine_api::ContextUsage;
use tb_js::json::ValueExt;
use tb_js::{Res, Value, bail, obj, warn};

use super::Adapter;
use super::parse::{GoalProjection, whole};
use crate::deepseek_goal_usage::deepseek_goal_usage_schema;
use crate::deepseek_harness_protocol::{HistoryProjections, Values};

const GOAL_USAGE: &str = "tarocubGoalUsage";
const MAX_HISTORY_PAGES: usize = 100;

#[derive(Default)]
pub(super) struct SessionValues {
    values: Values,
    /// The event up to which each value is known.
    watermarks: HashMap<String, f64>,
}

impl SessionValues {
    fn merge(&mut self, snapshot: &Values, watermark: f64) {
        let known: Vec<String> = self.values.keys().filter(|key| !snapshot.contains_key(*key)).cloned().collect();
        for key in known.iter().chain(snapshot.keys()) {
            let incoming = snapshot.get(key);
            if let Some(previous) = self.watermarks.get(key)
                && (watermark < *previous || watermark == *previous && incoming.is_some() && self.values.contains_key(key))
            {
                continue;
            }
            match incoming {
                Some(value) => drop(self.values.insert(key.clone(), value.clone())),
                None => drop(self.values.shift_remove(key)),
            }
            self.watermarks.insert(key.clone(), watermark);
        }
    }
}

impl Adapter {
    pub(super) async fn handle_projection(&self, session_id: &str, key: &str, value: &Rc<Value>, seq: f64) -> Res {
        if session_id.is_empty() || key.is_empty() {
            return Ok(());
        }
        let is_news = {
            let mut sessions = self.values.borrow_mut();
            let session = sessions.entry(session_id.to_owned()).or_default();
            // A snapshot may have consumed this frame's usage first. It must still
            // drive policy, especially for goals without a watcher.
            let is_news = seq > session.watermarks.get(key).copied().unwrap_or(-1.0);
            if is_news {
                session.watermarks.insert(key.to_owned(), seq);
                session.values.insert(key.to_owned(), value.clone());
            }
            is_news
        };
        if let Some(pending) = self.pending(session_id).filter(|_| is_news) {
            self.note_turn_activity(&pending);
        }
        self.ensure_goal_state_loaded().await?;
        self.observe_goal_state(session_id);
        Ok(())
    }

    /// What the harness last reported under this name.
    pub(super) fn value(&self, session_id: &str, key: &str) -> Option<Rc<Value>> {
        self.values.borrow().get(session_id)?.values.get(key).cloned()
    }

    pub(super) fn replace_value(&self, session_id: &str, key: &str, value: Value) {
        self.values.borrow_mut().entry(session_id.to_owned()).or_default().values.insert(key.to_owned(), Rc::new(value));
    }

    pub(super) fn goal_projection(&self, session_id: &str) -> Option<GoalProjection> {
        GoalProjection::of(self.value(session_id, "goal").as_deref())
    }

    /// Tokens the goal has used, when the report is sound and about this goal.
    pub(super) fn goal_tokens(&self, session_id: &str, goal_id: &str) -> Option<u64> {
        let usage = self.value(session_id, GOAL_USAGE)?;
        let usage = deepseek_goal_usage_schema().ok(&usage)?;
        let sound = usage.prop("error").is_none() && usage.str_prop("goalId") == Some(goal_id);
        usage.f64_prop("tokensUsed").filter(|_| sound).map(|tokens| tokens as u64)
    }

    /// Whether this harness reports goal usage at all.
    pub(super) fn reports_goal_usage(&self, session_id: &str) -> bool {
        self.value(session_id, GOAL_USAGE).is_some_and(|usage| deepseek_goal_usage_schema().accepts(&usage))
    }

    fn forget_goal_usage(&self, session_id: &str) {
        if let Some(session) = self.values.borrow_mut().get_mut(session_id) {
            session.values.shift_remove(GOAL_USAGE);
        }
    }

    fn merge_projection_snapshot(&self, session_id: &str, snapshot: &HistoryProjections) -> Res {
        let Some(as_of_seq) = snapshot.as_of_seq else {
            bail!("DeepSeek Harness projection snapshot for {session_id} is missing asOfSeq");
        };
        self.values.borrow_mut().entry(session_id.to_owned()).or_default().merge(&snapshot.values, as_of_seq);
        Ok(())
    }

    /// Brings the known values of a session up to date.
    pub(super) async fn read_projection_values(&self, session_id: &str) -> Res {
        let page = self.gateway().history(obj! { "sessionId": session_id, "maxMessages": 1 }, None).await?;
        let Some(projections) = &page.projections else {
            self.forget_goal_usage(session_id);
            bail!("DeepSeek Harness projection snapshot is unavailable");
        };
        self.merge_projection_snapshot(session_id, projections)
    }

    /// The same, but a goal with a token budget is stopped when its usage can
    /// no longer be read.
    pub(super) async fn read_protected_goal_values(&self, session_id: &str) -> Res {
        let Err(error) = self.read_projection_values(session_id).await else { return Ok(()) };
        let budget = self.goal_budgets.borrow().get(session_id).filter(|budget| budget.token_budget.is_some()).cloned();
        match budget {
            Some(budget) => self.stop_goal_after_budget_failure(session_id, &budget.goal_id, error, true).await,
            None => Err(error),
        }
    }

    pub(super) async fn get_context_usage(&self, session_id: &str, passive: bool) -> Res<Option<ContextUsage>> {
        // A reading for display uses only the values this adapter already holds for the session: the harness
        // is not started or asked, and no goal is reconciled (that can pause or stop one).
        if !passive {
            let _operation = self.use_harness();
            self.ensure_operational(None).await?;
            self.ensure_goal_state_loaded().await?;
            self.read_protected_goal_values(session_id).await?;
            self.reconcile_goal_state(session_id, true).await?;
        }
        let Some(pressure) = self.value(session_id, "contextPressure").filter(|pressure| pressure.is_object()) else { return Ok(None) };
        let tokens = |key| pressure.f64_prop(key).map(|tokens| tokens as u64);
        let usage = ContextUsage {
            pressure_tokens: tokens("pressureTokens"),
            projected_tokens: tokens("projectedTokens"),
            context_window: tokens("contextWindow"),
            auto_compact_tokens: None,
        };
        Ok(Some(usage).filter(|usage| *usage != ContextUsage::default()))
    }

    fn observe_goal_state(&self, session_id: &str) {
        // Budget RPC recovery can itself wait for native restart. Do not hold the
        // session frame chain while waiting, or recovery's frame drain deadlocks.
        let (this, session_id) = (self.strong(), session_id.to_owned());
        tb_js::spawn(async move {
            if let Err(error) = this.reconcile_goal_state(&session_id, false).await {
                if let Some(watcher) = this.watcher(&session_id) {
                    this.reject_goal_watcher(&watcher, error.clone());
                }
                warn!("DeepSeek goal observation failed {error:?}");
            }
        });
    }

    /// Every event record after `last_seq`, in order, and possibly some before.
    pub(super) async fn read_history_since(&self, session_id: &str, last_seq: i64) -> Res<Vec<Rc<Value>>> {
        let seq_of = |record: &Rc<Value>| record.prop("event").and_then(|event| whole(event, "seq"));
        let mut pages = Vec::new();
        let mut before_seq: Option<i64> = None;
        let mut complete = false;
        for _ in 0..MAX_HISTORY_PAGES {
            let request = obj! { "sessionId": session_id, "maxMessages": 50, "beforeSeq" ?: before_seq };
            let page = self.gateway().history(request, None).await?;
            match &page.projections {
                Some(projections) => self.merge_projection_snapshot(session_id, projections)?,
                None => self.forget_goal_usage(session_id),
            }
            let oldest = page.events.iter().filter_map(seq_of).min();
            pages.push(page.events);
            if !page.has_more {
                complete = true;
                break;
            }
            let Some(oldest) = oldest else {
                bail!("DeepSeek Harness history pagination for {session_id} has more pages but no sequence cursor");
            };
            if oldest <= last_seq {
                complete = true;
                break;
            }
            if before_seq.is_some_and(|before| oldest >= before) {
                bail!("DeepSeek Harness history pagination for {session_id} did not advance");
            }
            before_seq = Some(oldest);
        }
        if !complete {
            bail!("DeepSeek Harness history pagination limit reached for {session_id}");
        }
        let mut events: Vec<_> = pages.into_iter().rev().flatten().collect();
        events.sort_by_key(|record| seq_of(record).unwrap_or(i64::MAX));
        Ok(events)
    }
}
