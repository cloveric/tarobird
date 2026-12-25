//! `file-workflow.json`: files people sent, and archives waiting for `/continue`.
use std::cmp::Ordering;
use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use tb_js::promise::Chain;
use tb_js::string::locale_compare;
use tb_js::time::{self, now_iso, now_ms};
use tb_js::{JsError, Promise, Res};

use crate::file_mutex::{FileMutexOptions, with_file_mutex};
use crate::file_workflow_schema::file_workflow_state_schema;
use crate::files::join;
use crate::json_store::{JsonStore, validated};

pub const FILE_WORKFLOW_STATE_UNREADABLE_WARNING: &str = "file workflow state unreadable";
pub const FILE_WORKFLOW_TERMINAL_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
pub const FILE_WORKFLOW_MAX_TERMINAL_RECORDS: usize = 500;
/// The summary of a workflow that a service restart cut off.
pub const FILE_WORKFLOW_RESTART_SUMMARY: &str = "Workflow failed after service restart.";
const INVALID: &str = "invalid file workflow state";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileWorkflowKind {
    Image,
    Document,
    Archive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileWorkflowStatus {
    Preparing,
    Processing,
    AwaitingContinue,
    Completed,
    Failed,
}

impl FileWorkflowStatus {
    fn is_active(self) -> bool {
        matches!(self, Self::Preparing | Self::Processing | Self::AwaitingContinue)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileWorkflowOutcome {
    NotStarted,
    Failed,
    Delivered,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileWorkflowRecord {
    pub upload_id: String,
    pub chat_id: i64,
    pub user_id: i64,
    pub kind: FileWorkflowKind,
    pub status: FileWorkflowStatus,
    pub source_files: Vec<String>,
    pub derived_files: Vec<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_message_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extracted_path: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl FileWorkflowRecord {
    fn is_archive(&self, chat_id: i64) -> bool {
        self.chat_id == chat_id && self.kind == FileWorkflowKind::Archive
    }
    fn is_awaiting_archive(&self, chat_id: i64) -> bool {
        self.is_archive(chat_id) && self.status == FileWorkflowStatus::AwaitingContinue
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileWorkflowState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<i64>,
    pub records: Vec<FileWorkflowRecord>,
}

impl FileWorkflowState {
    /// Old finished workflows go; true when any did.
    fn prune_terminal(&mut self) -> bool {
        let cutoff = now_ms() - FILE_WORKFLOW_TERMINAL_RETENTION_MS;
        let mut finished: Vec<&FileWorkflowRecord> = self
            .records
            .iter()
            .filter(|record| !record.status.is_active() && time::parse(&record.updated_at).is_some_and(|updated| updated >= cutoff))
            .collect();
        finished.sort_by(|a, b| locale_compare(&b.updated_at, &a.updated_at));
        let retained: HashSet<String> = finished.into_iter().take(FILE_WORKFLOW_MAX_TERMINAL_RECORDS).map(|record| record.upload_id.clone()).collect();
        let before = self.records.len();
        self.records.retain(|record| record.status.is_active() || retained.contains(&record.upload_id));
        self.records.len() != before
    }
}

#[derive(Clone, Debug, Default)]
pub struct FileWorkflowListFilter {
    pub chat_id: Option<i64>,
    pub status: Option<FileWorkflowStatus>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileWorkflowInspection {
    pub state: FileWorkflowState,
    pub warning: Option<&'static str>,
}

/// Which archive to continue: by upload, by the message that holds its summary,
/// or, with neither, the latest one waiting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveTarget {
    pub chat_id: i64,
    pub upload_id: Option<String>,
    pub summary_message_id: Option<i64>,
}

fn select_latest<'a>(records: impl Iterator<Item = (usize, &'a FileWorkflowRecord)>) -> Option<usize> {
    let mut latest: Option<(usize, &FileWorkflowRecord)> = None;
    for (index, record) in records {
        if latest.is_none_or(|(_, latest)| locale_compare(&record.updated_at, &latest.updated_at) == Ordering::Greater) {
            latest = Some((index, record));
        }
    }
    latest.map(|(index, _)| index)
}

pub fn resolve_file_workflow_state_path(state_dir: &str) -> String {
    join(state_dir, "file-workflow.json")
}

pub fn is_repairable_file_workflow_state_error(error: &JsError) -> bool {
    error.is("SyntaxError") || error.message() == INVALID
}

/// Cheap to clone; clones share one write queue.
#[derive(Clone)]
pub struct FileWorkflowStore {
    store: JsonStore<FileWorkflowState>,
    pending_write: Chain,
}

impl FileWorkflowStore {
    pub fn new(state_dir: &str) -> Self {
        Self { store: JsonStore::new(resolve_file_workflow_state_path(state_dir), validated(file_workflow_state_schema, INVALID)), pending_write: Chain::new() }
    }

    pub async fn load(&self) -> Res<FileWorkflowState> {
        self.store
            .read(FileWorkflowState::default())
            .await
            .map_err(|error| if error.is("SyntaxError") { JsError::new(INVALID).with_cause(error) } else { error })
    }

    /// Reports an unreadable file as a warning with an empty state.
    pub async fn inspect(&self) -> Res<FileWorkflowInspection> {
        match self.load().await {
            Ok(state) => Ok(FileWorkflowInspection { state, warning: None }),
            Err(error) if is_repairable_file_workflow_state_error(&error) || matches!(error.code(), Some("EACCES" | "EPERM")) => {
                Ok(FileWorkflowInspection { state: FileWorkflowState::default(), warning: Some(FILE_WORKFLOW_STATE_UNREADABLE_WARNING) })
            }
            Err(error) => Err(error),
        }
    }

    fn enqueue_write<T: Clone + 'static, Fut: Future<Output = Res<T>> + 'static>(&self, task: impl FnOnce(Self) -> Fut + 'static) -> Promise<T> {
        let store = self.clone();
        self.pending_write.push(async move {
            let path = store.store.file_path().to_owned();
            with_file_mutex(&path, move || task(store), FileMutexOptions::default()).await
        })
    }

    pub fn append(&self, record: FileWorkflowRecord) -> Promise<()> {
        self.enqueue_write(|store| async move {
            let mut state = store.load().await?;
            state.records.push(record);
            store.store.write(&state).await
        })
    }

    /// False when the chat already has that many unfinished workflows.
    pub fn append_if_chat_below_active_limit(&self, record: FileWorkflowRecord, max_active_per_chat: usize) -> Promise<bool> {
        self.enqueue_write(move |store| async move {
            let mut state = store.load().await?;
            let active = state.records.iter().filter(|entry| entry.chat_id == record.chat_id && entry.status.is_active()).count();
            if active >= max_active_per_chat {
                return Ok(false);
            }
            state.records.push(record);
            store.store.write(&state).await?;
            Ok(true)
        })
    }

    /// Newest first.
    pub async fn list(&self, filter: FileWorkflowListFilter) -> Res<Vec<FileWorkflowRecord>> {
        let mut records = self.load().await?.records;
        records.retain(|record| filter.chat_id.is_none_or(|chat| record.chat_id == chat) && filter.status.is_none_or(|status| record.status == status));
        records.sort_by(|a, b| locale_compare(&b.updated_at, &a.updated_at));
        Ok(records)
    }

    pub async fn find(&self, upload_id: &str) -> Res<Option<FileWorkflowRecord>> {
        Ok(self.load().await?.records.into_iter().find(|record| record.upload_id == upload_id))
    }

    /// The record, and a warning when the file cannot be read.
    pub async fn find_safe(&self, upload_id: &str) -> Res<(Option<FileWorkflowRecord>, Option<&'static str>)> {
        let FileWorkflowInspection { state, warning } = self.inspect().await?;
        Ok((state.records.into_iter().find(|entry| entry.upload_id == upload_id), warning))
    }

    pub fn remove(&self, upload_id: &str) -> Promise<bool> {
        let upload_id = upload_id.to_owned();
        self.enqueue_write(|store| async move { store.remove_unlocked(&upload_id).await })
    }

    async fn remove_unlocked(&self, upload_id: &str) -> Res<bool> {
        let mut state = self.load().await?;
        let before = state.records.len();
        state.records.retain(|record| record.upload_id != upload_id);
        if state.records.len() == before {
            return Ok(false);
        }
        self.store.write(&state).await?;
        Ok(true)
    }

    /// Whether the record was removed, and whether a damaged file was reset.
    pub fn remove_recovering(&self, upload_id: &str) -> Promise<(bool, bool)> {
        let upload_id = upload_id.to_owned();
        self.enqueue_write(|store| async move {
            match store.remove_unlocked(&upload_id).await {
                Ok(removed) => Ok((removed, false)),
                Err(error) if is_repairable_file_workflow_state_error(&error) => {
                    store.store.quarantine_current_file("corrupt").await?;
                    store.store.write(&FileWorkflowState::default()).await?;
                    Ok((false, true))
                }
                Err(error) => Err(error),
            }
        })
    }

    pub fn update(&self, upload_id: &str, mutate: impl FnOnce(&mut FileWorkflowRecord) + 'static) -> Promise<Option<FileWorkflowRecord>> {
        let upload_id = upload_id.to_owned();
        self.enqueue_write(|store| async move {
            let mut state = store.load().await?;
            let Some(record) = state.records.iter_mut().find(|entry| entry.upload_id == upload_id) else { return Ok(None) };
            mutate(record);
            record.updated_at = now_iso();
            let updated = record.clone();
            state.prune_terminal();
            store.store.write(&state).await?;
            Ok(Some(updated))
        })
    }

    /// Settle only an unfinished claim; never reopen a completed delivery.
    pub async fn settle_processing(&self, upload_id: &str, outcome: FileWorkflowOutcome) -> Res {
        self.update(upload_id, move |record| {
            if !matches!(record.status, FileWorkflowStatus::Processing | FileWorkflowStatus::Preparing) {
                return;
            }
            record.status = match outcome {
                FileWorkflowOutcome::Delivered => FileWorkflowStatus::Completed,
                FileWorkflowOutcome::NotStarted if record.kind == FileWorkflowKind::Archive => FileWorkflowStatus::AwaitingContinue,
                _ => FileWorkflowStatus::Failed,
            };
            if outcome == FileWorkflowOutcome::Failed {
                record
                    .summary
                    .push_str("\nExecution or delivery was not confirmed. Check the existing result before explicitly retrying; no automatic replay.");
            }
        })
        .await
        .map(|_| ())
    }

    /// Fails every unfinished workflow last touched before `cutoff`, or all of
    /// them. Returns how many.
    fn fail_processing_records(&self, cutoff: Option<String>, summary: &str) -> Promise<usize> {
        let (now, summary) = (now_iso(), summary.to_owned());
        self.enqueue_write(|store| async move {
            let mut state = store.load().await?;
            let mut failed = 0;
            for record in &mut state.records {
                let unfinished = matches!(record.status, FileWorkflowStatus::Preparing | FileWorkflowStatus::Processing);
                if unfinished && cutoff.as_ref().is_none_or(|cutoff| record.updated_at < *cutoff) {
                    record.status = FileWorkflowStatus::Failed;
                    record.updated_at.clone_from(&now);
                    record.summary = if record.summary.is_empty() { summary.clone() } else { format!("{}\n\n{summary}", record.summary) };
                    failed += 1;
                }
            }
            if state.prune_terminal() || failed > 0 {
                store.store.write(&state).await?;
            }
            Ok(failed)
        })
    }

    pub fn fail_stale_processing(&self, cutoff_ms: i64, summary: &str) -> Promise<usize> {
        self.fail_processing_records(Some(time::iso(cutoff_ms)), summary)
    }

    pub fn fail_interrupted_processing(&self, summary: &str) -> Promise<usize> {
        self.fail_processing_records(None, summary)
    }

    pub async fn get_latest_awaiting_archive(&self, chat_id: i64) -> Res<Option<FileWorkflowRecord>> {
        let mut records = self.load().await?.records;
        let latest = select_latest(records.iter().enumerate().filter(|(_, record)| record.is_awaiting_archive(chat_id)));
        Ok(latest.map(|index| records.swap_remove(index)))
    }

    pub async fn get_awaiting_archive(&self, chat_id: i64, upload_id: &str) -> Res<Option<FileWorkflowRecord>> {
        Ok(self.load().await?.records.into_iter().find(|record| record.is_awaiting_archive(chat_id) && record.upload_id == upload_id))
    }

    pub async fn get_awaiting_archive_by_summary_message_id(&self, chat_id: i64, summary_message_id: i64) -> Res<Option<FileWorkflowRecord>> {
        Ok(self.load().await?.records.into_iter().find(|record| record.is_awaiting_archive(chat_id) && record.summary_message_id == Some(summary_message_id)))
    }

    /// The archive a target names, in whatever state it is.
    pub async fn get_archive_continuation_target(&self, target: &ArchiveTarget) -> Res<Option<FileWorkflowRecord>> {
        if target.upload_id.is_none() && target.summary_message_id.is_none() {
            return Ok(None);
        }
        let named = |record: &FileWorkflowRecord| {
            target.upload_id.as_ref() == Some(&record.upload_id)
                || (target.summary_message_id.is_some() && record.summary_message_id == target.summary_message_id)
        };
        Ok(self.load().await?.records.into_iter().find(|record| record.is_archive(target.chat_id) && named(record)))
    }

    /// Claims an archive for processing. A failed one only when it is named.
    pub fn begin_archive_continuation(&self, target: ArchiveTarget) -> Promise<Option<FileWorkflowRecord>> {
        self.enqueue_write(move |store| async move {
            let mut state = store.load().await?;
            let explicit = target.upload_id.is_some() || target.summary_message_id.is_some();
            let mut matching = state.records.iter().enumerate().filter(|(_, record)| {
                record.is_awaiting_archive(target.chat_id) || (explicit && record.is_archive(target.chat_id) && record.status == FileWorkflowStatus::Failed)
            });
            let index = if let Some(upload_id) = target.upload_id.as_ref().filter(|id| !id.is_empty()) {
                matching.find(|(_, entry)| entry.upload_id == *upload_id).map(|(index, _)| index)
            } else if target.summary_message_id.is_some() {
                matching.find(|(_, entry)| entry.summary_message_id == target.summary_message_id).map(|(index, _)| index)
            } else {
                select_latest(matching)
            };
            let Some(index) = index else { return Ok(None) };
            let record = &mut state.records[index];
            record.status = FileWorkflowStatus::Processing;
            record.updated_at = now_iso();
            let claimed = record.clone();
            state.prune_terminal();
            store.store.write(&state).await?;
            Ok(Some(claimed))
        })
    }

    pub fn reset(&self) -> Promise<()> {
        self.enqueue_write(|store| async move { store.store.write(&FileWorkflowState::default()).await })
    }
}

#[cfg(test)]
#[path = "file_workflow_store_tests.rs"]
mod tests;
