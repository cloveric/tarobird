//! `session.json`: which engine session each conversation continues.
use serde::{Deserialize, Deserializer, Serialize};
use tb_js::hash::{sha256_hex, uuid};
use tb_js::promise::Chain;
use tb_js::{JsError, Promise, Res, bail, json, obj};

use crate::conversation_key::get_conversation_key;
use crate::file_mutex::{FileMutexOptions, with_file_mutex};
use crate::json_store::{JsonStore, validated};
use crate::session_history_error::session_history_pending_error;
use crate::session_state_schema::session_state_schema;

pub const SESSION_STATE_UNREADABLE_WARNING: &str = "session state unreadable";
const INVALID: &str = "invalid session state";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    #[default]
    Idle,
    Running,
    Queued,
    Blocked,
}

/// A conversation continued from another project of the engine.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeState {
    pub session_id: String,
    pub dir_name: String,
    pub workspace_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symlink_path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuspendedConversationState {
    pub session_id: Option<String>,
    pub resume: Option<ResumeState>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryFence {
    pub operation_id: String,
    pub source_revision: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryLastOperation {
    pub operation_id: String,
    pub signature: String,
    pub revision: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    pub telegram_chat_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram_thread_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_key: Option<String>,
    pub codex_session_id: String,
    pub status: SessionStatus,
    pub updated_at: String,
    /// `Some(None)` is a stored `null`, `None` an absent key.
    #[serde(default, deserialize_with = "stored", skip_serializing_if = "Option::is_none")]
    pub resume: Option<Option<ResumeState>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspended_previous: Option<SuspendedConversationState>,
    /// Initialized only when native history controls first inspect this binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_generation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_fence: Option<HistoryFence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_last_operation: Option<HistoryLastOperation>,
}

fn stored<'de, D: Deserializer<'de>>(source: D) -> Result<Option<Option<ResumeState>>, D::Error> {
    Option::deserialize(source).map(Some)
}

impl SessionRecord {
    pub fn key(&self) -> String {
        self.conversation_key.clone().unwrap_or_else(|| get_conversation_key(self.telegram_chat_id, self.telegram_thread_id))
    }

    fn matches_chat_id(&self, chat_id: i64) -> bool {
        if self.telegram_thread_id.is_some() {
            return false;
        }
        if self.conversation_key.as_deref().is_some_and(|key| key.starts_with("lark:")) {
            return self.telegram_chat_id == chat_id;
        }
        self.key() == get_conversation_key(chat_id, None)
    }

    /// Topics always carry their conversation key.
    fn normalize(&mut self) {
        if self.conversation_key.is_some() || self.telegram_thread_id.is_some() {
            self.conversation_key = Some(self.key());
        }
    }

    /// The stored resume state, whether it is `null` or absent.
    pub fn resume_state(&self) -> Option<&ResumeState> {
        self.resume.as_ref()?.as_ref()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<i64>,
    pub chats: Vec<SessionRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionHistoryBinding {
    pub record: SessionRecord,
    /// Another conversation continues the same engine session.
    pub shared: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionHistoryFinalization {
    pub operation_id: String,
    pub rewind: bool,
    pub destination: Option<SessionRecord>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionInspection {
    pub state: SessionState,
    pub warning: Option<&'static str>,
    /// Set together with `warning`: whether a reset can repair the file.
    pub repairable: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SafeSessionRecord {
    pub record: Option<SessionRecord>,
    pub warning: Option<&'static str>,
    pub repairable: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecoveredRemoval {
    pub removed: bool,
    pub repaired: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClearedSessions<T> {
    pub removed_count: usize,
    pub result: T,
}

fn require_no_history_fence<'a>(records: impl IntoIterator<Item = &'a SessionRecord>) -> Res {
    match records.into_iter().any(|record| record.history_fence.is_some()) {
        true => Err(session_history_pending_error()),
        false => Ok(()),
    }
}

fn is_repairable(error: &JsError) -> bool {
    error.is("SyntaxError") || error.message() == INVALID
}

/// Signatures are stored and compared by whichever background finishes the
/// operation, so the resume state is written in the order its only caller,
/// the conversation history controller, has always built it.
fn finalization_signature(input: &SessionHistoryFinalization) -> String {
    let destination = input.destination.as_ref().map(|destination| {
        let resume = destination.resume_state().map(|resume| {
            obj! { "sessionId": resume.session_id, "workspacePath": resume.workspace_path, "dirName": resume.dir_name, "symlinkPath" ?: resume.symlink_path.as_ref() }
        });
        json!([destination.key(), destination.codex_session_id, resume])
    });
    sha256_hex(tb_js::json::stringify(&json!([input.operation_id, input.rewind, destination])))
}

/// Cheap to clone; clones share one write queue.
#[derive(Clone)]
pub struct SessionStore {
    store: JsonStore<SessionState>,
    pending_write: Chain,
}

impl SessionStore {
    pub fn new(file_path: &str) -> Self {
        Self { store: JsonStore::new(file_path, validated(session_state_schema, INVALID)), pending_write: Chain::new() }
    }

    pub fn file_path(&self) -> &str {
        self.store.file_path()
    }

    pub async fn load(&self) -> Res<SessionState> {
        let store = self.clone();
        with_file_mutex(self.file_path(), move || async move { store.load_unlocked().await }, FileMutexOptions::default()).await
    }

    async fn load_unlocked(&self) -> Res<SessionState> {
        self.store.read(SessionState::default()).await
    }

    fn enqueue_write<T: Clone + 'static, Fut: Future<Output = Res<T>> + 'static>(&self, task: impl FnOnce(Self) -> Fut + 'static) -> Promise<T> {
        let store = self.clone();
        self.pending_write.push(async move {
            let path = store.file_path().to_owned();
            with_file_mutex(&path, move || task(store), FileMutexOptions::default()).await
        })
    }

    /// Reports an unreadable file as a warning with an empty state.
    pub async fn inspect(&self) -> Res<SessionInspection> {
        match self.load().await {
            Ok(state) => Ok(SessionInspection { state, ..SessionInspection::default() }),
            Err(error) if is_repairable(&error) || matches!(error.code(), Some("EACCES" | "EPERM")) => Ok(SessionInspection {
                state: SessionState::default(),
                warning: Some(SESSION_STATE_UNREADABLE_WARNING),
                repairable: Some(is_repairable(&error)),
            }),
            Err(error) => Err(error),
        }
    }

    pub fn upsert(&self, mut record: SessionRecord) -> Promise<()> {
        self.enqueue_write(move |store| async move {
            let mut state = store.load_unlocked().await?;
            record.normalize();
            let key = record.key();
            let index = state.chats.iter().position(|entry| entry.key() == key);
            require_no_history_fence(
                state
                    .chats
                    .iter()
                    .enumerate()
                    .filter(|(at, entry)| Some(*at) == index || entry.codex_session_id == record.codex_session_id)
                    .map(|(_, entry)| entry),
            )?;
            // Old callers pass whole records or rebuild them. Neither may clear a
            // history fence or restore a stale revision. Only the dedicated
            // transaction below can finish a pending native mutation.
            record.history_fence = None;
            record.history_last_operation = None;
            let old = index.map(|index| &state.chats[index]);
            if old.is_some_and(|old| old.history_generation.is_some()) || record.history_generation.is_some() {
                let kept = old.filter(|old| old.codex_session_id == record.codex_session_id).and_then(|old| old.history_generation.clone());
                record.history_generation = Some(kept.unwrap_or_else(uuid));
                record.history_revision = Some(uuid());
            }
            match index {
                Some(index) => state.chats[index] = record,
                None => state.chats.push(record),
            }
            store.store.write(&state).await
        })
    }

    pub async fn find_by_chat_id(&self, chat_id: i64) -> Res<Option<SessionRecord>> {
        Ok(self.load().await?.chats.into_iter().find(|record| record.matches_chat_id(chat_id)))
    }

    pub async fn find_by_conversation_key(&self, conversation_key: &str) -> Res<Option<SessionRecord>> {
        Ok(self.load().await?.chats.into_iter().find(|record| record.key() == conversation_key))
    }

    async fn find_safe(&self, wanted: impl Fn(&SessionRecord) -> bool) -> Res<SafeSessionRecord> {
        let SessionInspection { state, warning, repairable } = self.inspect().await?;
        Ok(SafeSessionRecord { record: state.chats.into_iter().find(wanted), warning, repairable })
    }

    pub async fn find_by_chat_id_safe(&self, chat_id: i64) -> Res<SafeSessionRecord> {
        self.find_safe(|record| record.matches_chat_id(chat_id)).await
    }

    pub async fn find_by_conversation_key_safe(&self, conversation_key: &str) -> Res<SafeSessionRecord> {
        self.find_safe(|record| record.key() == conversation_key).await
    }

    pub fn remove_by_chat_id(&self, chat_id: i64) -> Promise<bool> {
        self.enqueue_write(move |store| async move { store.remove_matching_unlocked(&|record| record.matches_chat_id(chat_id)).await })
    }

    pub fn remove_by_conversation_key(&self, conversation_key: &str) -> Promise<bool> {
        let key = conversation_key.to_owned();
        self.enqueue_write(move |store| async move { store.remove_matching_unlocked(&|record| record.key() == key).await })
    }

    async fn remove_matching_unlocked(&self, matching: &dyn Fn(&SessionRecord) -> bool) -> Res<bool> {
        let mut state = self.load_unlocked().await?;
        require_no_history_fence(state.chats.iter().filter(|record| matching(record)))?;
        let before = state.chats.len();
        state.chats.retain(|record| !matching(record));
        let removed = state.chats.len() != before;
        if removed {
            self.store.write(&state).await?;
        }
        Ok(removed)
    }

    pub fn clear_all(&self) -> Promise<usize> {
        self.enqueue_write(|store| async move {
            let mut state = store.load_unlocked().await?;
            require_no_history_fence(&state.chats)?;
            let removed_count = std::mem::take(&mut state.chats).len();
            if removed_count > 0 {
                store.store.write(&state).await?;
            }
            Ok(removed_count)
        })
    }

    /// Clear bindings while another durable update runs. The session mutex
    /// stays held for the whole operation so concurrent upserts cannot be
    /// overwritten; if the update fails, the original bindings are restored
    /// before release.
    pub fn clear_all_then<T: Clone + 'static, Fut: Future<Output = Res<T>> + 'static>(
        &self,
        operation: impl FnOnce() -> Fut + 'static,
    ) -> Promise<ClearedSessions<T>> {
        self.enqueue_write(|store| async move {
            let original = store.load_unlocked().await?;
            require_no_history_fence(&original.chats)?;
            let removed_count = original.chats.len();
            if removed_count > 0 {
                store.store.write(&SessionState::default()).await?;
            }
            let cause = match operation().await {
                Ok(result) => return Ok(ClearedSessions { removed_count, result }),
                Err(cause) => cause,
            };
            if removed_count > 0
                && let Err(rollback) = store.store.write(&original).await
            {
                let error = JsError::class(&["AggregateError"], "session bindings could not be restored after a failed update");
                return Err(error.with_data(vec![cause, rollback]));
            }
            Err(cause)
        })
    }

    pub fn remove_by_chat_id_recovering(&self, chat_id: i64) -> Promise<RecoveredRemoval> {
        self.remove_matching_recovering(move |record| record.matches_chat_id(chat_id))
    }

    fn remove_matching_recovering(&self, matching: impl Fn(&SessionRecord) -> bool + 'static) -> Promise<RecoveredRemoval> {
        self.enqueue_write(|store| async move {
            match store.remove_matching_unlocked(&matching).await {
                Ok(removed) => Ok(RecoveredRemoval { removed, repaired: false }),
                Err(error) if is_repairable(&error) => {
                    store.store.quarantine_current_file("corrupt").await?;
                    store.store.write(&SessionState::default()).await?;
                    Ok(RecoveredRemoval { removed: false, repaired: true })
                }
                Err(error) => Err(error),
            }
        })
    }

    pub fn reset(&self) -> Promise<()> {
        self.enqueue_write(|store| async move {
            match store.load_unlocked().await {
                Ok(state) => require_no_history_fence(&state.chats)?,
                // Explicit reset has always been a repair entry point. Preserve the
                // damaged file, but never erase a readable pending history operation.
                Err(error) if is_repairable(&error) => {
                    store.store.quarantine_current_file("corrupt").await?;
                }
                Err(error) => return Err(error),
            }
            store.store.write(&SessionState::default()).await
        })
    }

    pub fn inspect_history(&self, conversation_key: &str) -> Promise<Option<SessionHistoryBinding>> {
        let key = conversation_key.to_owned();
        self.enqueue_write(move |store| async move {
            let mut state = store.load_unlocked().await?;
            let Some(index) = state.chats.iter().position(|entry| entry.key() == key) else { return Ok(None) };
            let record = &mut state.chats[index];
            if record.history_generation.is_none() || record.history_revision.is_none() {
                record.history_generation.get_or_insert_with(uuid);
                record.history_revision.get_or_insert_with(uuid);
                store.store.write(&state).await?;
            }
            Ok(Some(SessionHistoryBinding { shared: is_shared(&state, index), record: state.chats.swap_remove(index) }))
        })
    }

    pub fn reserve_history(&self, conversation_key: &str, expected_revision: &str, operation_id: &str) -> Promise<SessionHistoryBinding> {
        let (key, source_revision, operation_id) = (conversation_key.to_owned(), expected_revision.to_owned(), operation_id.to_owned());
        self.enqueue_write(move |store| async move {
            let mut state = store.load_unlocked().await?;
            let index =
                state.chats.iter().position(|entry| entry.key() == key).filter(|index| state.chats[*index].history_revision.as_ref() == Some(&source_revision));
            let Some(index) = index else { bail!("history_source_changed") };
            require_no_history_fence([&state.chats[index]])?;
            if is_shared(&state, index) {
                bail!("history_shared_session");
            }
            state.chats[index].history_fence = Some(HistoryFence { operation_id, source_revision });
            store.store.write(&state).await?;
            Ok(SessionHistoryBinding { record: state.chats.swap_remove(index), shared: false })
        })
    }

    /// Only a definitely unadmitted or refused native operation may release its
    /// reservation. An RPC timeout or missing result is never such evidence.
    pub fn release_history(&self, conversation_key: &str, operation_id: &str) -> Promise<()> {
        let (key, operation_id) = (conversation_key.to_owned(), operation_id.to_owned());
        self.enqueue_write(move |store| async move {
            let mut state = store.load_unlocked().await?;
            let Some(record) = state.chats.iter_mut().find(|entry| entry.key() == key) else { bail!("history_source_changed") };
            let signature = sha256_hex("rejected");
            if record.history_last_operation.as_ref().is_some_and(|last| last.operation_id == operation_id && last.signature == signature) {
                return Ok(());
            }
            if record.history_fence.as_ref().is_none_or(|fence| fence.operation_id != operation_id) {
                bail!("history_source_changed");
            }
            record.history_fence = None;
            record.history_last_operation =
                Some(HistoryLastOperation { operation_id, signature, revision: record.history_revision.clone().unwrap_or_default() });
            store.store.write(&state).await
        })
    }

    /// The native receipt must already be durable. Commits the local binding
    /// only; it never invokes a native operation. A repeated identical
    /// finalization is safe. Answers the revision of the source.
    pub fn finalize_history(&self, conversation_key: &str, input: SessionHistoryFinalization) -> Promise<String> {
        let key = conversation_key.to_owned();
        self.enqueue_write(move |store| async move {
            let mut state = store.load_unlocked().await?;
            let Some(index) = state.chats.iter().position(|entry| entry.key() == key) else { bail!("history_source_changed") };
            let record = &state.chats[index];
            let signature = finalization_signature(&input);
            if let Some(last) = record.history_last_operation.as_ref().filter(|last| last.operation_id == input.operation_id) {
                if last.signature != signature {
                    bail!("history_request_conflict");
                }
                return Ok(last.revision.clone());
            }
            let fence = record.history_fence.as_ref().filter(|fence| fence.operation_id == input.operation_id);
            if fence.is_none_or(|fence| Some(&fence.source_revision) != record.history_revision.as_ref()) {
                bail!("history_source_changed");
            }
            if let Some(mut destination) = input.destination {
                let target = destination.key();
                if input.rewind || state.chats.iter().any(|entry| entry.key() == target || entry.codex_session_id == destination.codex_session_id) {
                    bail!("history_destination_exists");
                }
                destination.normalize();
                destination.history_generation = Some(uuid());
                destination.history_revision = Some(uuid());
                destination.history_fence = None;
                destination.history_last_operation = None;
                destination.suspended_previous = None;
                state.chats.push(destination);
            }
            let record = &mut state.chats[index];
            if input.rewind {
                record.history_revision = Some(uuid());
            }
            let revision = record.history_revision.clone().unwrap_or_default();
            record.history_fence = None;
            record.history_last_operation = Some(HistoryLastOperation { operation_id: input.operation_id, signature, revision: revision.clone() });
            store.store.write(&state).await?;
            Ok(revision)
        })
    }
}

fn is_shared(state: &SessionState, index: usize) -> bool {
    let session = &state.chats[index].codex_session_id;
    state.chats.iter().enumerate().any(|(at, other)| at != index && other.codex_session_id == *session)
}

#[cfg(test)]
#[path = "session_store_tests.rs"]
mod tests;
