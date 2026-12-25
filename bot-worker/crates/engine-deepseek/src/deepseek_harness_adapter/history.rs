//! Forking a conversation. `session.fork` makes an independent session from an
//! event prefix and calls no model. The event log is append-only, so there is
//! nothing to rewind and a sequence number, once given, always names the same
//! event.
use tb_engine_api::{HistoryBlocked, HistoryBoundary, HistoryChange, HistoryRejection, HistoryResult, HistoryState, HistoryStateInput};
use tb_js::json::{ValueExt, safe_integer};
use tb_js::string::trim;
use tb_js::{AbortSignal, Res, Value, abort, bail, fs, json, re};
use tb_state::logical_session::is_logical_session_id;

use super::parse::{GoalProjection, some_text, whole};
use super::{Adapter, resolved};
use crate::deepseek_harness_protocol::RPC_ERROR;

/// How many entries Harness may add to a fork after the copied prefix (one was observed on 0.2.2-rc.5).
const FORK_CLOSER_ALLOWANCE: i64 = 8;

struct Source {
    head: i64,
    blank: bool,
    blocked: Option<HistoryBlocked>,
}

enum Read {
    Source(Source),
    Missing,
    OtherWorkspace,
}

async fn same_directory(left: &str, right: &str) -> bool {
    let physical = |path: &str| {
        let path = resolved(path);
        async move { fs::realpath(&path).await.unwrap_or(path) }
    };
    let (left, right) = tokio::join!(physical(left), physical(right));
    if cfg!(windows) { left.to_lowercase() == right.to_lowercase() } else { left == right }
}

impl Adapter {
    /// What this adapter itself has running on the session. Synchronous: asked again right before the fork is sent.
    fn history_block(&self, session_id: &str) -> Option<HistoryBlocked> {
        if self.destroyed.get() {
            Some(HistoryBlocked::NotReady)
        } else if self.watcher(session_id).is_some() {
            Some(HistoryBlocked::GoalActive)
        } else {
            self.pending(session_id).map(|_| HistoryBlocked::Busy)
        }
    }

    /// What Harness itself says about a session: where it ends, which directory it
    /// belongs to, and whether anything of its own is going on in it. Only what
    /// Harness reported counts: a read that fails, or a snapshot without the parts
    /// this depends on, is an error, never "nothing is going on". Never creates
    /// the session.
    async fn read_history_source(&self, session_id: &str, workspace: &str, signal: Option<&AbortSignal>) -> Res<Read> {
        self.ensure_operational(signal).await?;
        let row = self.list_session_rows(signal).await?.into_iter().find(|row| row.session_id == session_id);
        abort::check(signal)?;
        let Some(row) = row else { return Ok(Read::Missing) };
        // A session is forked into the directory it lives in. One that belongs elsewhere is not this conversation's to fork.
        match &row.cwd {
            Some(cwd) if same_directory(cwd, workspace).await => {}
            _ => return Ok(Read::OtherWorkspace),
        }
        let page = self.gateway().history(json!({ "sessionId": session_id, "maxMessages": 1 }), signal).await?;
        let seqs = page.events.iter().filter_map(|record| whole(record.prop("event")?, "seq"));
        let as_of = page.projections.as_ref().and_then(|projections| projections.as_of_seq).map(|seq| seq as i64);
        let Some(head) = seqs.chain(as_of).max() else { bail!("DeepSeek Harness returned no events for the session") };
        let values = page.projections.map(|projections| projections.values).unwrap_or_default();
        let value = |key: &str| values.get(key).map(|value| &**value);
        let queued = |key: &str| value("inbox").and_then(|inbox| inbox.arr_prop(key));
        let (Some(next_turn), Some(next_step)) = (queued("next-turn"), queued("next-step")) else {
            bail!("DeepSeek Harness did not report the session's queued input");
        };
        // No goal is reported as null. A goal entry that is absent, or there but unreadable, is not "no goal".
        let goal = GoalProjection::of(value("goal"));
        if goal.is_none() && !value("goal").is_some_and(Value::is_null) {
            bail!("DeepSeek Harness did not report a goal state this adapter can read");
        }
        let asks = value("userQuestions").and_then(|questions| questions.arr_prop("active")).is_some_and(|active| !active.is_empty());
        // Team tasks are durable: finished and deleted ones stay listed for good, and a pending one is not being worked on.
        // Only one in progress is work going on; a status this adapter does not know is not assumed to be finished.
        let is_over = |task: &Value| matches!(task.str_prop("status"), Some("pending" | "completed" | "deleted"));
        let team_at_work = value("agentTeam").and_then(|team| team.arr_prop("tasks")).is_some_and(|tasks| !tasks.iter().all(is_over));
        let blocked = if goal.is_some_and(|goal| goal.is_active()) {
            Some(HistoryBlocked::GoalActive)
        // `running` is Harness's word for "this session's Agent is running", whoever started it.
        } else if row.running || !next_turn.is_empty() || !next_step.is_empty() || asks {
            Some(HistoryBlocked::Busy)
        } else if team_at_work || self.jobs_of(session_id).iter().any(|job| job.is_live()) || self.subagents_of(session_id).iter().any(|sub| sub.is_running()) {
            Some(HistoryBlocked::BackgroundWork)
        } else {
            None
        };
        Ok(Read::Source(Source { head, blank: row.blank, blocked }))
    }

    // Merely displaying a conversation must not reopen the Windows Desktop
    // executable or postpone its idle release. Prepare checks the actual
    // session, workspace, background work and head before any fork can run.
    pub(super) fn history_preview(&self, session_id: &str) -> HistoryState {
        if self.destroyed.get() || trim(session_id).is_empty() || is_logical_session_id(session_id) {
            return HistoryState { blocked: Some(HistoryBlocked::NotReady), ..HistoryState::default() };
        }
        let active = || self.active_sessions.borrow().contains(session_id).then_some(HistoryBlocked::Busy);
        HistoryState { fork: Some((true, true)), blocked: self.history_block(session_id).or_else(active), ..HistoryState::default() }
    }

    pub(super) async fn history_state(&self, session_id: &str, input: HistoryStateInput) -> HistoryState {
        let _operation = self.use_harness();
        let blocked = |reason| HistoryState { blocked: Some(reason), ..HistoryState::default() };
        if self.destroyed.get() {
            return blocked(HistoryBlocked::NotReady);
        }
        let workspace = input.workspace_override.as_deref().unwrap_or(&self.options.workspace_path);
        match self.read_history_source(session_id, workspace, input.signal.as_ref()).await {
            Ok(Read::Missing) => blocked(HistoryBlocked::SourceMissing),
            Ok(Read::Source(read)) => HistoryState {
                fork: Some((!read.blank, true)),
                rewind: None,
                head: Some(read.head.to_string()),
                blocked: self.history_block(session_id).or(read.blocked),
            },
            // Not this conversation's session: nothing is offered for it.
            Ok(Read::OtherWorkspace) | Err(_) => blocked(HistoryBlocked::NotReady),
        }
    }

    pub(super) async fn fork_history(&self, session_id: &str, input: HistoryChange) -> HistoryResult {
        let _operation = self.use_harness();
        let is_cancelled = || tb_engine_api::is_aborted(input.signal.as_ref());
        let workspace = input.workspace_override.as_deref().unwrap_or(&self.options.workspace_path);
        if is_cancelled() {
            return HistoryResult::rejected(HistoryRejection::Cancelled);
        }
        let mut turn_end = None;
        if let Some(anchor) = &input.anchor {
            turn_end = anchor.data.as_ref().and_then(|data| data.get("turnEndSeq")).and_then(safe_integer).filter(|seq| *seq >= 0);
            if !(anchor.fork && anchor.fork_boundary == Some(HistoryBoundary::AfterTurn) && turn_end.is_some()) {
                return HistoryResult::refused(HistoryRejection::AnchorUnavailable, "The anchor does not allow this operation");
            }
            if anchor.session_id != session_id {
                return HistoryResult::refused(HistoryRejection::AnchorUnavailable, "The anchor belongs to another session");
            }
        }
        if let Some(blocked) = self.history_block(session_id) {
            return HistoryResult::rejected(blocked.into());
        }
        let head = match self.read_history_source(session_id, workspace, input.signal.as_ref()).await {
            Ok(Read::Missing) => return HistoryResult::rejected(HistoryRejection::SourceMissing),
            Ok(Read::OtherWorkspace) => return HistoryResult::refused(HistoryRejection::SourceChanged, "The session belongs to another workspace"),
            Ok(Read::Source(Source { blocked: Some(blocked), .. })) => return HistoryResult::rejected(blocked.into()),
            Ok(Read::Source(read)) if input.anchor.is_none() && read.blank => {
                return HistoryResult::refused(HistoryRejection::NotReady, "There is no history to fork yet");
            }
            Ok(Read::Source(read)) => read.head,
            Err(error) => {
                return HistoryResult::refused(if is_cancelled() { HistoryRejection::Cancelled } else { HistoryRejection::NotReady }, error.message());
            }
        };
        if input.expected_head.as_ref().is_some_and(|expected| expected.as_ref() != Some(&head.to_string())) {
            return HistoryResult::rejected(HistoryRejection::SourceChanged);
        }
        // The log only grows: an event that existed still exists, and one beyond the head never did in this session.
        if turn_end.is_some_and(|turn_end| turn_end > head) {
            return HistoryResult::refused(HistoryRejection::AnchorUnavailable, "The anchor is not in this session's history");
        }
        if is_cancelled() {
            return HistoryResult::rejected(HistoryRejection::Cancelled);
        }
        if let Some(blocked) = self.history_block(session_id) {
            return HistoryResult::rejected(blocked.into());
        }

        // A whole fork is tied to the head that was just read. Left open, Harness would take whatever another client
        // had appended in the meantime, and the fork would hold more than was looked at.
        let cut = turn_end.unwrap_or(head);
        // Sent once. A refusal is an answer from Harness; anything else that fails leaves the outcome unknown.
        let forked = match self.gateway().request("session.fork", json!({ "sessionId": session_id, "atSeq": cut }), None).await {
            Ok(answer) => some_text(&answer, "sessionId").filter(|forked| forked != session_id),
            Err(error) if !error.is(RPC_ERROR) => return HistoryResult::unknown(error.message(), None),
            Err(error) => {
                let message = error.message();
                let reason = if re!("not found", "i").test(message) {
                    HistoryRejection::SourceMissing
                } else if re!("does not exist in session", "i").test(message) {
                    HistoryRejection::AnchorUnavailable
                } else {
                    HistoryRejection::NotReady
                };
                return HistoryResult::refused(reason, message);
            }
        };
        let Some(forked) = forked else { return HistoryResult::unknown("DeepSeek Harness did not return a distinct session for the fork", None) };
        // The fork exists. It is read back from Harness; a failure from here on never means "nothing happened".
        match self.read_history_source(&forked, workspace, None).await {
            Ok(Read::Missing) => HistoryResult::unknown("DeepSeek Harness does not list the forked session", Some(forked.clone())),
            Ok(Read::OtherWorkspace) => HistoryResult::unknown("The forked session is not in this workspace", Some(forked.clone())),
            // Harness appends its own closing entries after the copied prefix. The fork must end just past the cut, not somewhere else.
            Ok(Read::Source(copy)) if copy.head <= cut || copy.head > cut + FORK_CLOSER_ALLOWANCE => {
                HistoryResult::unknown(format!("The fork ends at event {}, not just after {cut}", copy.head), Some(forked.clone()))
            }
            Ok(Read::Source(copy)) => HistoryResult::Applied {
                session_id: forked,
                head: Some(copy.head.to_string()),
                boundary: if input.anchor.is_some() { HistoryBoundary::AfterTurn } else { HistoryBoundary::Whole },
                excluded_input_ids: None,
            },
            Err(error) => HistoryResult::unknown(error.message(), Some(forked.clone())),
        }
    }
}
