//! Forking and rewinding the native history. Both work across restarts by
//! attaching persisted sessions on demand.
use tb_engine_api::{HistoryAnchor, HistoryBlocked, HistoryBoundary, HistoryChange, HistoryRejection, HistoryResult, HistoryState, HistoryStateInput};
use tb_js::json::ValueExt;
use tb_js::{JsError, Res, Value};

use super::types::{OmpWorker, Worker};
use super::wire::{Entries, filled, is_omp_state_busy, resolve_after_turn_leaf_id, to_codex_thread_goal};
use super::worker::{is_cancelled, is_same_file};
use super::*;
use crate::omp_session_store::OmpRecordPatch;

const OMP_EMPTY_HISTORY_HEAD: &str = "omp:empty";

/// What a failed command says about the request, when OMP refused it.
fn refusal(error: &JsError) -> Option<HistoryResult> {
    match error.code()? {
        "session_busy" => Some(HistoryResult::rejected(HistoryRejection::Busy)),
        "entry_not_found" => Some(HistoryResult::rejected(HistoryRejection::AnchorUnavailable)),
        _ => None,
    }
}

fn head_of(entries: &Entries) -> &str {
    entries.leaf_id().unwrap_or(OMP_EMPTY_HISTORY_HEAD)
}

fn session_patch(file: &str, cwd: &str) -> OmpRecordPatch {
    vec![("sessionFile", Some(Value::from(file))), ("cwd", Some(Value::from(cwd)))]
}

/// How far a fork got, for telling its outcome when something fails.
#[derive(Default)]
struct ForkProgress {
    acknowledged: bool,
    session_file: Option<String>,
    candidate_session_id: Option<String>,
}

impl OmpWorker {
    fn has_live_work(&self) -> bool {
        self.unsettled_turn().is_some() || self.has_pending_aside()
    }

    async fn read_state_and_entries(&self) -> Res<(Rc<Value>, Entries)> {
        let (state, entries) = (self.client.get_state(None), self.client.get_entries(None));
        let (state, entries) = tokio::try_join!(state, entries)?;
        Ok((state, Entries::read(entries)?))
    }

    fn is_busy_with(&self, state: &Value) -> bool {
        is_omp_state_busy(state) || self.has_pending_aside() || self.has_pending_ui()
    }
}

impl OmpRpcAdapter {
    pub(super) async fn read_history_state(self, session_id: String, input: HistoryStateInput) -> Res<HistoryState> {
        let blocked = |blocked| Ok(HistoryState { blocked: Some(blocked), ..HistoryState::default() });
        if self.0.destroyed.get() {
            return blocked(HistoryBlocked::NotReady);
        }
        let worker = self.existing_worker(&session_id, input.workspace_override.as_deref(), input.signal.as_ref()).await;
        let Some(worker) = worker.filter(|worker| worker.client.alive()) else { return blocked(HistoryBlocked::SourceMissing) };
        if worker.has_live_work() {
            return blocked(HistoryBlocked::Busy);
        }
        if worker.goal_watcher.borrow().is_some() {
            return blocked(HistoryBlocked::GoalActive);
        }
        let Ok((state, entries)) = worker.read_state_and_entries().await else { return blocked(HistoryBlocked::NotReady) };
        worker.set_state(state.clone());
        worker.touch();
        let goal_active = to_codex_thread_goal(&session_id, state.prop("goal"), None).is_some_and(|goal| goal.status == GoalStatus::Active);
        let has_history = !entries.is_empty_history();
        Ok(HistoryState {
            fork: Some((has_history, has_history)),
            rewind: Some(has_history),
            head: Some(head_of(&entries).to_owned()),
            blocked: match () {
                () if worker.is_busy_with(&state) => Some(HistoryBlocked::Busy),
                () if goal_active => Some(HistoryBlocked::GoalActive),
                () => None,
            },
        })
    }

    /// Non-destructive native fork using OMP's `fork` command.
    /// For `fork_boundary: after-turn`, resolves the turn's terminal leaf entry ID (including
    /// the assistant reply and tool results) before forking. Relocates the forked `.jsonl` file
    /// into the fork's own directory and persists both mappings so restarts never lose the fork
    /// or hijack the source conversation.
    pub(super) async fn fork_session(self, session_id: String, input: HistoryChange) -> Res<HistoryResult> {
        use HistoryRejection::*;
        let signal = input.signal.as_ref();
        if is_aborted(signal) {
            return Ok(HistoryResult::rejected(Cancelled));
        }
        let anchor = input.anchor.as_ref();
        if anchor.is_some_and(|anchor| !anchor.fork) {
            return Ok(HistoryResult::refused(AnchorUnavailable, "Anchor does not support fork"));
        }
        if anchor.is_some_and(|anchor| anchor.session_id != session_id) {
            return Ok(HistoryResult::refused(AnchorUnavailable, "Anchor belongs to another session"));
        }

        let worker = self.existing_worker(&session_id, input.workspace_override.as_deref(), signal).await;
        let Some(worker) = worker.filter(|worker| worker.client.alive()) else {
            return Ok(HistoryResult::refused(SourceMissing, "No omp session found to fork"));
        };
        if worker.has_live_work() {
            return Ok(HistoryResult::rejected(Busy));
        }
        let forked = self.fork_live_session(&worker, &session_id, &input).await;
        Ok(forked.unwrap_or_else(|error| refusal(&error).unwrap_or_else(|| HistoryResult::refused(NotReady, error.message()))))
    }

    async fn fork_live_session(&self, worker: &Worker, session_id: &str, input: &HistoryChange) -> Res<HistoryResult> {
        use HistoryRejection::*;
        let (state, entries) = worker.read_state_and_entries().await?;
        if worker.is_busy_with(&state) {
            return Ok(HistoryResult::rejected(Busy));
        }
        if is_other_head(input, &entries) {
            return Ok(HistoryResult::rejected(SourceChanged));
        }
        if entries.is_empty_history() {
            return Ok(HistoryResult::refused(NotReady, "Session has no history yet"));
        }
        let (fork_entry_id, boundary) = match &input.anchor {
            None => (None, HistoryBoundary::Whole),
            Some(anchor) => match fork_point(anchor, &entries) {
                Ok(point) => point,
                Err(detail) => return Ok(HistoryResult::refused(AnchorUnavailable, detail)),
            },
        };
        if is_aborted(input.signal.as_ref()) {
            return Ok(HistoryResult::rejected(Cancelled));
        }
        let Some(original_file) = filled(&state, "sessionFile") else {
            return Ok(HistoryResult::refused(SourceMissing, "omp did not identify the source session file"));
        };

        let mut progress = ForkProgress::default();
        let error = match self.fork_and_return(worker, session_id, original_file, fork_entry_id.as_deref(), &mut progress).await {
            Ok(Some((new_session_id, head))) => {
                return Ok(HistoryResult::Applied { session_id: new_session_id, head, boundary, excluded_input_ids: None });
            }
            Ok(None) => return Ok(HistoryResult::refused(Cancelled, "omp cancelled the fork")),
            Err(error) => error,
        };
        if !progress.acknowledged && refusal(&error).is_some() {
            return Err(error);
        }
        // The fork may have switched files even if its response was lost.
        let store = &self.0.store;
        let _ = store.set_record(session_id, session_patch(original_file, &worker.cwd)).await;
        self.close_worker(worker, None, false).await?;
        if let Some((forked_file, candidate)) = progress.session_file.zip(progress.candidate_session_id.as_ref()) {
            let relocated = store.relocate_forked_file(&forked_file, &worker.session_dir, candidate).await.unwrap_or(forked_file);
            let _ = store.set_record(candidate, session_patch(&relocated, &worker.cwd)).await;
        }
        Ok(HistoryResult::unknown(error.message(), progress.candidate_session_id))
    }

    /// The new session's id and head, or `None` when OMP cancelled the fork.
    async fn fork_and_return(
        &self,
        worker: &Worker,
        session_id: &str,
        original_file: &str,
        fork_entry_id: Option<&str>,
        progress: &mut ForkProgress,
    ) -> Res<Option<(String, Option<String>)>> {
        let (client, store) = (&worker.client, &self.0.store);
        if is_cancelled(&*client.fork(fork_entry_id).await?) {
            return Ok(None);
        }
        progress.acknowledged = true;

        let forked_state = client.get_state(None).await?;
        let Some(forked_file) = filled(&forked_state, "sessionFile").filter(|file| !is_same_file(file, original_file)) else {
            return Err(JsError::new("omp did not confirm a distinct fork session file"));
        };
        progress.session_file = Some(forked_file.to_owned());
        let new_session_id = format!("omp_{}", uuid());
        progress.candidate_session_id = Some(new_session_id.clone());
        let forked_entries = Entries::read(client.get_entries(None).await?)?;

        // Restore the source worker before relocating the fork file.
        if is_cancelled(&*client.switch_session(original_file).await?) {
            return Err(JsError::new("omp cancelled switching back to the source session after fork"));
        }
        let restored_state = client.get_state(None).await?;
        if !filled(&restored_state, "sessionFile").is_some_and(|file| is_same_file(file, original_file)) {
            return Err(JsError::new("omp remained on the forked session instead of restoring the source session"));
        }
        worker.set_state(restored_state);
        store.set_record(session_id, session_patch(original_file, &worker.cwd)).await?;

        let relocated = store.relocate_forked_file(forked_file, &worker.session_dir, &new_session_id).await?;
        store.set_record(&new_session_id, session_patch(&relocated, &worker.cwd)).await?;
        worker.touch();
        Ok(Some((new_session_id, forked_entries.leaf_id().map(str::to_owned))))
    }

    /// Native in-place rewind via OMP's `navigate_tree` (aligned with Codex rewind).
    pub(super) async fn rewind_session(self, session_id: String, input: HistoryChange) -> Res<HistoryResult> {
        use HistoryRejection::*;
        let signal = input.signal.as_ref();
        if is_aborted(signal) {
            return Ok(HistoryResult::rejected(Cancelled));
        }
        let Some(anchor) = input.anchor.as_ref().filter(|anchor| anchor.rewind && anchor.session_id == session_id) else {
            return Ok(HistoryResult::rejected(AnchorUnavailable));
        };
        let worker = self.existing_worker(&session_id, input.workspace_override.as_deref(), signal).await;
        let Some(worker) = worker.filter(|worker| worker.client.alive()) else {
            return Ok(HistoryResult::refused(SourceMissing, "No omp session found to rewind"));
        };
        if worker.has_live_work() {
            return Ok(HistoryResult::rejected(Busy));
        }
        let mut requested = false;
        let rewound = rewind_live_session(&worker, &session_id, anchor, &input, &mut requested).await;
        Ok(rewound.unwrap_or_else(|error| {
            refusal(&error)
                .unwrap_or_else(|| if requested { HistoryResult::unknown(error.message(), None) } else { HistoryResult::refused(NotReady, error.message()) })
        }))
    }
}

async fn rewind_live_session(worker: &Worker, session_id: &str, anchor: &HistoryAnchor, input: &HistoryChange, requested: &mut bool) -> Res<HistoryResult> {
    use HistoryRejection::*;
    let (state, before) = worker.read_state_and_entries().await?;
    if worker.is_busy_with(&state) {
        return Ok(HistoryResult::rejected(Busy));
    }
    if is_other_head(input, &before) {
        return Ok(HistoryResult::rejected(SourceChanged));
    }
    let branch = before.active_branch();
    let Some(anchor_index) = branch.iter().position(|entry| entry.id == anchor.input_id && entry.is_user_message()) else {
        return Ok(HistoryResult::refused(AnchorUnavailable, "Anchor is not on the active branch"));
    };
    if is_aborted(input.signal.as_ref()) {
        return Ok(HistoryResult::rejected(Cancelled));
    }

    *requested = true;
    let navigated = worker.client.navigate_tree(&anchor.input_id, None).await?;
    if is_cancelled(&navigated) || navigated.prop("aborted").is_some_and(ValueExt::truthy) {
        return Ok(HistoryResult::refused(Cancelled, "omp cancelled navigate_tree"));
    }

    let after = worker.client.get_entries(None).await.and_then(Entries::read).ok();
    let expected = branch[anchor_index].parent_id();
    let Some(after) = after.filter(|after| after.leaf_id() == expected && (expected.is_some() || after.is_empty_history())) else {
        return Ok(HistoryResult::unknown("omp did not confirm the history position after rewind", None));
    };
    worker.touch();
    let excluded = branch[anchor_index..].iter().filter(|entry| entry.is_user_message()).map(|entry| entry.id.clone());
    Ok(HistoryResult::Applied {
        session_id: session_id.to_owned(),
        head: after.leaf_id().map(str::to_owned),
        boundary: HistoryBoundary::BeforeInput,
        excluded_input_ids: Some(excluded.collect()),
    })
}

/// Whether the history moved on since the caller looked at it.
fn is_other_head(input: &HistoryChange, entries: &Entries) -> bool {
    input.expected_head.as_ref().is_some_and(|expected| expected.as_deref() != Some(head_of(entries)))
}

/// The entry to fork at, or why the anchor cannot be used.
fn fork_point(anchor: &HistoryAnchor, entries: &Entries) -> Result<(Option<String>, HistoryBoundary), &'static str> {
    let branch = entries.active_branch();
    let Some(anchor_index) = branch.iter().position(|entry| entry.id == anchor.input_id && entry.is_user_message()) else {
        return Err("Anchor is not on the active branch");
    };
    let boundary = anchor.fork_boundary.unwrap_or(HistoryBoundary::AfterTurn);
    if boundary != HistoryBoundary::AfterTurn {
        return Ok((Some(anchor.input_id.clone()), boundary));
    }
    let end = match anchor.data.as_ref().and_then(|data| data.get("forkLeafId")).and_then(Value::as_str) {
        Some(end) if !branch[anchor_index + 1..].iter().any(|entry| entry.id == end) => {
            return Err("Anchor's turn end is not on the active branch");
        }
        Some(end) => end,
        None => resolve_after_turn_leaf_id(&branch, anchor_index),
    };
    Ok((Some(end.to_owned()), boundary))
}
