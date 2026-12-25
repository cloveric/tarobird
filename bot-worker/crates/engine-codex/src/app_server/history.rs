//! Native history: fork and rewind.
//!
//! Observed on codex-cli 0.170.0: a persistent `thread/fork` keeps the source's
//! turn ids, and `thread/revert` does not refuse a running turn, it interrupts
//! it. Whether the source is idle is therefore decided here, next to the
//! request, and never left to the app-server.
use std::collections::HashSet;
use std::rc::Rc;

use tb_engine_api::errors::CODEX_THREAD_MISSING;
use tb_engine_api::{HistoryBlocked, HistoryBoundary, HistoryChange, HistoryRejection, HistoryResult, HistoryState, HistoryStateInput};
use tb_js::json::ValueExt;
use tb_js::{AbortSignal, JsError, Map, Res, Value, bail, json, obj, re};
use tb_state::logical_session::is_logical_session_id;

use super::errors::{history_refusal_reason, is_reply, reply_code, says_method_missing};
use super::goals::goal_rpc;
use super::readers::read_goal_response;
use super::rpc::RequestOptions;
use super::threads::WhenGone;
use super::{CodexAppServerAdapter, readers};

const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 500;
/// The head of a thread without any turn.
const EMPTY_HISTORY_HEAD: &str = "empty";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    Fork,
    Rewind,
}

struct HistoryTurn {
    id: String,
    in_progress: bool,
}

fn head_of(turns: &[HistoryTurn]) -> String {
    turns.last().map_or(EMPTY_HISTORY_HEAD, |turn| &turn.id).to_owned()
}

fn blocked_state(blocked: HistoryBlocked) -> HistoryState {
    HistoryState { blocked: Some(blocked), ..HistoryState::default() }
}

/// A failure before anything was changed: the thread is gone, the app-server is too old, or it could not be read.
fn history_unreadable(error: &JsError) -> HistoryRejection {
    use HistoryRejection::{NotReady, SourceMissing, Unsupported};
    if error.is(CODEX_THREAD_MISSING) {
        return SourceMissing;
    }
    let reason = if is_reply(error) { history_refusal_reason(error.message()) } else { NotReady };
    if matches!(reason, SourceMissing | Unsupported) { reason } else { NotReady }
}

/// What a failed fork or revert request means. Only an answer from the app-server is a refusal.
fn history_request_failure(error: &JsError) -> HistoryResult {
    let detail = error.message();
    if is_reply(error) {
        return HistoryResult::Rejected { reason: history_refusal_reason(detail), detail: Some(detail.to_owned()) };
    }
    // request() refuses with this before it writes anything.
    if detail == "codex app-server is not running" {
        return HistoryResult::Rejected { reason: HistoryRejection::NotReady, detail: Some(detail.to_owned()) };
    }
    HistoryResult::unknown(detail, None)
}

impl CodexAppServerAdapter {
    /// What this process itself has running on the thread. Synchronous: call it right before writing a request.
    pub(super) fn history_block(&self, thread_id: &str) -> Option<HistoryBlocked> {
        if self.goal_watchers.borrow().contains_key(thread_id) {
            return Some(HistoryBlocked::GoalActive);
        }
        let is_busy = self.pending_turns.borrow().contains_key(thread_id)
            || self.active_turn_entries.borrow().contains(thread_id)
            || self.artifact_wakes.borrow().contains_key(thread_id)
            || self.unresolved_turn_starts.borrow().get(thread_id).is_some_and(|starts| !starts.is_empty());
        is_busy.then_some(HistoryBlocked::Busy)
    }

    /// Passive checks must not launch the child, resume a thread, or enumerate
    /// turns. The native head, remote goals and turn status are required when an
    /// action is selected and again under the mutation guard.
    pub(super) fn history_preview(&self, session_id: &str) -> HistoryState {
        if session_id.is_empty() || is_logical_session_id(session_id) {
            return blocked_state(HistoryBlocked::NotReady);
        }
        HistoryState { fork: Some((true, true)), rewind: Some(true), head: None, blocked: self.history_block(session_id) }
    }

    async fn list_history_turns(&self, thread_id: &str, signal: Option<&AbortSignal>) -> Res<Vec<HistoryTurn>> {
        let invalid = || JsError::new("Invalid Codex thread/turns/list response");
        let mut turns = Vec::new();
        let mut cursor: Option<String> = None;
        let generation = self.child_generation.get();
        for _ in 0..MAX_PAGES {
            let read = |items_view: Option<&str>| {
                let params = obj! {
                    "threadId": thread_id, "sortDirection": "asc", "limit": PAGE_SIZE, "cursor" ?: cursor.as_ref(), "itemsView" ?: items_view,
                };
                self.request("thread/turns/list", params, RequestOptions::within(self.thread_read_timeout_ms).signal(signal.cloned()))
            };
            let result = if self.history_legacy_items_generation.get() == Some(generation) {
                read(None).await?
            } else {
                match read(Some("notLoaded")).await {
                    Ok(result) => result,
                    Err(error) => {
                        // Only a native invalid-parameter reply can opt a legacy child out.
                        let is_legacy =
                            is_reply(&error) && (reply_code(&error) == Some(-32602.0) || re!("unknown field.*itemsView", "i").test(error.message()));
                        if self.child_generation.get() != generation || tb_engine_api::is_aborted(signal) || !is_legacy {
                            return Err(error);
                        }
                        let result = read(None).await?;
                        if self.child_generation.get() == generation {
                            self.history_legacy_items_generation.set(Some(generation));
                        }
                        result
                    }
                }
            };
            for turn in result.arr_prop("data").ok_or_else(invalid)? {
                let (Some(id), Some(status)) = (readers::text(Some(turn), "id"), turn.str_prop("status")) else { return Err(invalid()) };
                turns.push(HistoryTurn { id: id.to_owned(), in_progress: status == "inProgress" });
            }
            match readers::text(Some(&result), "nextCursor") {
                Some(next) => cursor = Some(next.to_owned()),
                None => return Ok(turns),
            }
        }
        bail!("Codex thread history is longer than can be listed")
    }

    /// A goal Codex would keep pursuing by itself. Only an app-server without a
    /// goal interface at all is known to have none. Any other failed read proves
    /// nothing about the goal, and the caller must not go on to change history.
    async fn has_active_native_goal(&self, thread_id: &str, signal: Option<&AbortSignal>) -> Res<bool> {
        let answer = self.request("thread/goal/get", json!({ "threadId": thread_id }), goal_rpc().signal(signal.cloned())).await;
        match answer.and_then(|answer| read_goal_response(&answer)) {
            Ok(response) => Ok(response.goal.is_some_and(|goal| goal.status == tb_engine_api::GoalStatus::Active)),
            Err(error) if is_reply(&error) && says_method_missing(error.message()) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// The caller's `signal` gives up this read only: the two read requests stop
    /// waiting and nothing further is asked. The app-server is shared with turns
    /// and other reads, so it is never stopped for it, and a thread that is being
    /// loaded finishes loading.
    pub(super) async fn history_state(&self, session_id: &str, input: HistoryStateInput) -> HistoryState {
        let signal = input.signal.as_ref();
        if is_logical_session_id(session_id) || tb_engine_api::is_aborted(signal) {
            return blocked_state(HistoryBlocked::NotReady);
        }
        match self.read_history_state(session_id, &input).await {
            Ok(state) => state,
            // What the read found is not reported to a caller that gave it up, whatever the abort reason was.
            Err(_) if tb_engine_api::is_aborted(signal) => blocked_state(HistoryBlocked::NotReady),
            Err(error) => match history_unreadable(&error) {
                // An app-server without `thread/turns/list` offers nothing; that is not a fault to report.
                HistoryRejection::Unsupported => HistoryState::default(),
                HistoryRejection::SourceMissing => blocked_state(HistoryBlocked::SourceMissing),
                _ => blocked_state(HistoryBlocked::NotReady),
            },
        }
    }

    async fn read_history_state(&self, session_id: &str, input: &HistoryStateInput) -> Res<HistoryState> {
        let signal = input.signal.as_ref();
        let options = self.load_runtime_options(None).await?;
        tb_js::abort::check(signal)?;
        self.ensure_initialized(&options, None).await?;
        tb_js::abort::check(signal)?;
        let cwd = input.workspace_override.as_deref().unwrap_or(&self.cwd);
        let thread_id = self.resolve_thread_for_message_with_retry(session_id, &options, cwd, None, WhenGone::Fail, None).await?;
        tb_js::abort::check(signal)?;
        let turns = self.list_history_turns(&thread_id, signal).await?;
        let blocked = if let Some(blocked) = self.history_block(&thread_id) {
            Some(blocked)
        } else if turns.iter().any(|turn| turn.in_progress) {
            Some(HistoryBlocked::Busy)
        } else {
            self.has_active_native_goal(&thread_id, signal).await?.then_some(HistoryBlocked::GoalActive)
        };
        Ok(HistoryState { fork: Some((!turns.is_empty(), true)), rewind: Some(true), head: Some(head_of(&turns)), blocked })
    }

    pub(super) async fn change_history(&self, kind: Change, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        use HistoryRejection::{AnchorUnavailable, Busy, Cancelled, GoalActive, NotReady, SourceChanged};
        let refused = HistoryResult::rejected;
        let is_cancelled = || tb_engine_api::is_aborted(input.signal.as_ref());
        let anchor = input.anchor.as_ref();
        if is_cancelled() {
            return Ok(refused(Cancelled));
        }
        if is_logical_session_id(session_id) {
            return Ok(refused(NotReady));
        }
        let is_allowed = match kind {
            Change::Rewind => anchor.is_some_and(|anchor| anchor.rewind),
            Change::Fork => anchor.is_none_or(|anchor| anchor.fork && anchor.fork_boundary == Some(HistoryBoundary::AfterTurn)),
        };
        if !is_allowed {
            return Ok(HistoryResult::refused(AnchorUnavailable, "The anchor does not allow this operation"));
        }
        if anchor.is_some_and(|anchor| anchor.session_id != session_id) {
            return Ok(HistoryResult::refused(AnchorUnavailable, "The anchor belongs to another session"));
        }

        let cwd = input.workspace_override.as_deref().unwrap_or(&self.cwd);
        let prepare = async {
            let options = self.load_runtime_options(None).await?;
            self.ensure_initialized(&options, None).await?;
            // Loads the thread and never replaces a missing one.
            let thread_id = self.resolve_thread_for_message_with_retry(session_id, &options, cwd, None, WhenGone::Fail, None).await?;
            if thread_id != session_id {
                return Ok(Err(HistoryResult::refused(SourceChanged, format!("Codex resumed {thread_id} instead of {session_id}"))));
            }
            let turns = self.list_history_turns(session_id, None).await?;
            if self.has_active_native_goal(session_id, None).await? {
                return Ok(Err(refused(GoalActive)));
            }
            let search_config = if kind == Change::Fork { self.managed_search_config(cwd).await? } else { Rc::default() };
            Res::Ok(Ok((turns, search_config)))
        };
        let (turns, search_config) = match prepare.await {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(refusal)) => return Ok(refusal),
            Err(error) => return Ok(HistoryResult::refused(history_unreadable(&error), error.message())),
        };
        let head = head_of(&turns);
        if input.expected_head.as_ref().is_some_and(|expected| expected.as_ref() != Some(&head)) {
            return Ok(refused(SourceChanged));
        }
        // The anchor must still be on the thread's own history: a revert or another client may have removed it.
        let index = anchor.and_then(|anchor| turns.iter().position(|turn| turn.id == anchor.input_id));
        if anchor.is_some() && index.is_none() {
            return Ok(HistoryResult::refused(AnchorUnavailable, "The anchor is no longer in this thread's history"));
        }
        if anchor.is_none() && turns.is_empty() {
            return Ok(HistoryResult::refused(NotReady, "There is no history to fork yet"));
        }
        if turns.iter().any(|turn| turn.in_progress) {
            return Ok(refused(Busy));
        }
        if is_cancelled() {
            return Ok(refused(Cancelled));
        }
        // Nothing is awaited between this check and request(), which writes at once.
        if let Some(blocked) = self.history_block(session_id) {
            return Ok(refused(if blocked == HistoryBlocked::GoalActive { GoalActive } else { Busy }));
        }
        let anchor_id = anchor.map(|anchor| anchor.input_id.as_str());
        Ok(match (kind, index) {
            (Change::Rewind, Some(index)) => self.rewind(session_id, &turns, index).await,
            _ => self.fork(session_id, cwd, anchor_id, &head, &search_config).await,
        })
    }

    async fn fork(&self, session_id: &str, cwd: &str, anchor_id: Option<&str>, head: &str, search_config: &Map<String, Value>) -> HistoryResult {
        let params = obj! {
            "threadId": session_id,
            "lastTurnId" ?: anchor_id,
            "excludeTurns": true,
            "cwd": cwd,
            "sandbox" ?: self.sandbox_mode(),
            "config" ?: Some(search_config).filter(|config| !config.is_empty()),
            "approvalPolicy": "never",
        };
        // Never repeated and never cancelled once written: a fork that was asked for may exist.
        let result = match self.request("thread/fork", params, RequestOptions::named("thread/fork", self.thread_read_timeout_ms)).await {
            Ok(result) => result,
            Err(error) => return history_request_failure(&error),
        };
        let thread = result.prop("thread");
        let fork_id = readers::text(thread, "id").filter(|fork_id| *fork_id != session_id);
        let Some(fork_id) = fork_id.map(str::to_owned) else {
            return HistoryResult::unknown("Codex did not return a distinct thread id for the fork", None);
        };
        if thread.and_then(|thread| thread.bool_prop("ephemeral")) != Some(false) {
            return HistoryResult::unknown("Codex did not confirm that the fork is persistent", Some(fork_id));
        }
        let expected = anchor_id.unwrap_or(head);
        // When this fails the fork itself is confirmed; only where it ends could not be read back.
        let fork_head = self.list_history_turns(&fork_id, None).await.ok().map(|turns| head_of(&turns));
        if let Some(fork_head) = fork_head.as_ref().filter(|fork_head| *fork_head != expected) {
            return HistoryResult::unknown(format!("The fork ends at {fork_head}, not at {expected}"), Some(fork_id));
        }
        // thread/fork returns the new thread loaded, with the settings a resume would apply.
        self.loaded_threads.borrow_mut().insert(fork_id.clone());
        HistoryResult::Applied {
            session_id: fork_id,
            head: fork_head,
            boundary: if anchor_id.is_some() { HistoryBoundary::AfterTurn } else { HistoryBoundary::Whole },
            excluded_input_ids: None,
        }
    }

    async fn rewind(&self, session_id: &str, turns: &[HistoryTurn], index: usize) -> HistoryResult {
        let cut = &turns[index].id;
        let options = RequestOptions::named("thread/revert", self.thread_read_timeout_ms);
        let refusal = match self.request("thread/revert", json!({ "threadId": session_id, "beforeTurnId": cut }), options).await {
            Ok(_) => None,
            Err(error) if is_reply(&error) => Some(error),
            Err(error) => return history_request_failure(&error),
        };
        // The app-server answered. Report what the history is now, not what the answer implies.
        let applied = |head: String, excluded: Vec<String>| {
            self.thread_context_usage.borrow_mut().remove(session_id);
            HistoryResult::Applied {
                session_id: session_id.to_owned(),
                head: Some(head),
                boundary: HistoryBoundary::BeforeInput,
                excluded_input_ids: Some(excluded),
            }
        };
        let after = match (self.list_history_turns(session_id, None).await, &refusal) {
            (Ok(after), _) => after,
            (Err(_), Some(refusal)) => return history_request_failure(refusal),
            (Err(_), None) => return applied(head_of(&turns[..index]), turns[index..].iter().map(|turn| turn.id.clone()).collect()),
        };
        let remaining: HashSet<&str> = after.iter().map(|turn| turn.id.as_str()).collect();
        if remaining.contains(cut.as_str()) {
            return match &refusal {
                Some(refusal) => history_request_failure(refusal),
                None => HistoryResult::unknown("Codex acknowledged the rewind, but the turn is still in the thread's history", None),
            };
        }
        let excluded = turns.iter().filter(|turn| !remaining.contains(turn.id.as_str())).map(|turn| turn.id.clone()).collect();
        applied(head_of(&after), excluded)
    }
}
