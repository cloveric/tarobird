//! The native session bound to each conversation.
use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::ConversationScope;
use tb_js::hash::uuid;
use tb_js::{JsError, Res};
use tb_state::conversation_history::{ConversationHistoryScope, HistorySessionManager};
use tb_state::conversation_key::get_conversation_key;
use tb_state::session_history_error::session_history_pending_error;
use tb_state::session_store::{SafeSessionRecord, SessionHistoryBinding, SessionHistoryFinalization, SessionRecord, SessionStatus, SessionStore};
use tb_state::turn_lock::session_lock_namespace;

pub const SESSION_STATE: &str = "SessionStateError";

const REPAIRABLE_SESSION_STATE_ERROR: &str = "Session state is unreadable right now. The operator needs to repair session state and retry.";
const NON_REPAIRABLE_SESSION_STATE_ERROR: &str = "Session state is unavailable right now. The operator needs to restore read access and retry.";

/// `repairable` is readable with `error.get("repairable")`.
pub fn session_state_error(repairable: bool) -> JsError {
    let message = if repairable { REPAIRABLE_SESSION_STATE_ERROR } else { NON_REPAIRABLE_SESSION_STATE_ERROR };
    JsError::class(&[SESSION_STATE], message).with("repairable", repairable)
}

/// `SessionManagerLike`
#[async_trait(?Send)]
pub trait Sessions: HistorySessionManager {
    async fn get_or_create_session(&self, scope: &ConversationScope) -> Res<String>;
    async fn get_existing_session(&self, scope: &ConversationScope) -> Res<Option<String>>;
    async fn is_session_shared(&self, conversation_key: &str, session_id: &str) -> Res<bool>;
    async fn bind_session(&self, scope: &ConversationScope, session_id: &str) -> Res;
    async fn assert_history_available(&self, scope: &ConversationScope) -> Res;
}

#[derive(Clone)]
pub struct SessionManager {
    store: Rc<SessionStore>,
}

fn key_of(scope: &ConversationScope) -> String {
    scope.conversation_key.clone().unwrap_or_else(|| get_conversation_key(scope.chat_id, scope.message_thread_id))
}

fn readable(found: SafeSessionRecord) -> Res<Option<SessionRecord>> {
    if found.warning.is_some() {
        return Err(session_state_error(found.repairable.unwrap_or(false)));
    }
    Ok(found.record)
}

impl SessionManager {
    pub fn new(store: Rc<SessionStore>) -> Self {
        Self { store }
    }

    pub async fn clear_session(&self, scope: &ConversationScope) -> Res<bool> {
        self.store.remove_by_conversation_key(&key_of(scope)).await
    }
}

#[async_trait(?Send)]
impl HistorySessionManager for SessionManager {
    async fn get_lock_namespace(&self) -> Res<Option<String>> {
        session_lock_namespace(self.store.file_path()).await.map(Some)
    }
    async fn get_history_binding(&self, scope: &ConversationHistoryScope) -> Res<Option<SessionHistoryBinding>> {
        self.store.inspect_history(&scope.conversation_key).await
    }
    async fn reserve_history(&self, scope: &ConversationHistoryScope, revision: &str, operation_id: &str) -> Res<SessionHistoryBinding> {
        self.store.reserve_history(&scope.conversation_key, revision, operation_id).await
    }
    async fn release_history(&self, scope: &ConversationHistoryScope, operation_id: &str) -> Res {
        self.store.release_history(&scope.conversation_key, operation_id).await
    }
    async fn finalize_history(&self, scope: &ConversationHistoryScope, input: SessionHistoryFinalization) -> Res<String> {
        self.store.finalize_history(&scope.conversation_key, input).await
    }
}

#[async_trait(?Send)]
impl Sessions for SessionManager {
    async fn get_or_create_session(&self, scope: &ConversationScope) -> Res<String> {
        if let Some(record) = readable(self.store.find_by_conversation_key_safe(&key_of(scope)).await?)? {
            if record.history_fence.is_some() {
                return Err(session_history_pending_error());
            }
            return Ok(record.codex_session_id);
        }
        // A missing binding means a fresh native context. Some engines use this
        // supplied id verbatim, so a stable chat-derived id would reopen history
        // after /reset. Keep the logical prefix expected by the other adapters;
        // existing (including legacy) native bindings still return unchanged above.
        let chat_id = scope.chat_id;
        Ok(match scope.message_thread_id {
            None => format!("tarobot-{chat_id}-{}", uuid()),
            Some(thread) => format!("tarobot-{chat_id}-topic-{thread}-{}", uuid()),
        })
    }

    async fn get_existing_session(&self, scope: &ConversationScope) -> Res<Option<String>> {
        let record = readable(self.store.find_by_conversation_key_safe(&key_of(scope)).await?)?;
        Ok(record.map(|record| record.codex_session_id))
    }

    async fn is_session_shared(&self, conversation_key: &str, session_id: &str) -> Res<bool> {
        let snapshot = self.store.inspect().await?;
        if snapshot.warning.is_some() {
            return Err(session_state_error(false));
        }
        Ok(snapshot.state.chats.iter().any(|record| record.codex_session_id == session_id && record.key() != conversation_key))
    }

    async fn bind_session(&self, scope: &ConversationScope, session_id: &str) -> Res {
        let conversation_key = key_of(scope);
        let existing = self.store.find_by_conversation_key(&conversation_key).await?;
        let (resume, suspended_previous) = existing.map(|record| (record.resume, record.suspended_previous)).unwrap_or_default();
        self.store
            .upsert(SessionRecord {
                telegram_chat_id: scope.chat_id,
                telegram_thread_id: scope.message_thread_id,
                conversation_key: Some(conversation_key),
                codex_session_id: session_id.to_owned(),
                status: SessionStatus::Idle,
                updated_at: tb_js::time::now_iso(),
                resume,
                suspended_previous,
                ..SessionRecord::default()
            })
            .await
    }

    async fn assert_history_available(&self, scope: &ConversationScope) -> Res {
        let record = self.store.find_by_conversation_key(&key_of(scope)).await?;
        if record.is_some_and(|record| record.history_fence.is_some()) { Err(session_history_pending_error()) } else { Ok(()) }
    }
}
