//! `src/core/known-chats.ts`: the conversations this Bot has seen, with the
//! name the cards and commands show for each.
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Number;
use tb_js::json::ValueExt;
use tb_js::path::join;
use tb_js::string::{locale_compare, trim};
use tb_js::{Promise, Res, Value, time};
use tb_media::message_normalizer::{BridgeChatType, ChatMode, NormalizedBridgeMessage};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::json_store::JsonStore;

use crate::write_queue::enqueue_write;

const MAX_KNOWN_LARK_CHATS: usize = 500;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreKnownChat {
    pub chat_id: String,
    pub conversation_key: String,
    pub bridge_chat_id: Number,
    pub bridge_access_chat_id: Number,
    /// `private` or `group`
    pub chat_type: &'static str,
    pub label: String,
    pub last_seen_at: String,
    /// `p2p`, `group` or `topic`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_mode: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
struct KnownChatState {
    chats: Vec<CoreKnownChat>,
}

fn parse_state(value: Value) -> Res<KnownChatState> {
    let chats = value.arr_prop("chats").into_iter().flatten().filter_map(parse_known_chat).collect();
    Ok(KnownChatState { chats: newest(chats) })
}

/// The last entry of each conversation at the place of the first one, sorted by
/// when it was seen.
fn newest(chats: Vec<CoreKnownChat>) -> Vec<CoreKnownChat> {
    let by_conversation: IndexMap<_, _> = chats.into_iter().map(|chat| (chat.conversation_key.clone(), chat)).collect();
    let mut chats: Vec<_> = by_conversation.into_values().collect();
    chats.sort_by(|a, b| locale_compare(&b.last_seen_at, &a.last_seen_at));
    chats.truncate(MAX_KNOWN_LARK_CHATS);
    chats
}

fn parse_known_chat(raw: &Value) -> Option<CoreKnownChat> {
    let text = |key: &str| raw.str_prop(key);
    let number = |key: &str| raw.prop(key)?.as_number().cloned();
    let (chat_id, conversation_key) = (text("chatId")?, text("conversationKey")?);
    let topic_scoped = conversation_key.starts_with(&format!("lark:{chat_id}:"));
    let filled = |key: &str| text(key).filter(|text| !text.is_empty());
    Some(CoreKnownChat {
        chat_id: chat_id.to_owned(),
        conversation_key: conversation_key.to_owned(),
        bridge_chat_id: number("bridgeChatId")?,
        bridge_access_chat_id: number("bridgeAccessChatId")?,
        chat_type: BridgeChatType::from_name(text("chatType")?)?.as_str(),
        label: sanitized_label(text("label")?, chat_id, text("chatName"), filled("threadId"), topic_scoped),
        last_seen_at: text("lastSeenAt")?.to_owned(),
        chat_mode: text("chatMode").and_then(ChatMode::from_name).map(|mode| mode.as_str()),
        thread_id: filled("threadId").filter(|_| topic_scoped).map(str::to_owned),
        chat_name: filled("chatName").map(str::to_owned),
        sender_name: filled("senderName").map(str::to_owned),
    })
}

/// Older builds named a whole group after the first topic they saw in it.
fn sanitized_label(label: &str, chat_id: &str, chat_name: Option<&str>, thread_id: Option<&str>, topic_scoped: bool) -> String {
    match thread_id {
        Some(thread_id) if !topic_scoped && label == format!("{chat_id} / {thread_id}") => {
            chat_name.map(trim).filter(|name| !name.is_empty()).unwrap_or(chat_id).to_owned()
        }
        _ => label.to_owned(),
    }
}

async fn read_unlocked(store: &JsonStore<KnownChatState>) -> Res<KnownChatState> {
    match store.read(KnownChatState::default()).await {
        Err(error) if error.is("SyntaxError") => {
            // Corrupt / non-JSON known-chats.json: quarantine it and continue with an
            // empty set, matching the other state stores. Without this a corrupt file
            // throws on every read and silently disables chat-label recording forever
            // (record() swallows the throw before it can overwrite the file).
            let _ = store.quarantine_current_file("corrupt").await;
            Ok(KnownChatState::default())
        }
        read => read,
    }
}

pub struct CoreKnownChatStore {
    store: JsonStore<KnownChatState>,
}

impl CoreKnownChatStore {
    pub fn new(state_dir: &str) -> Self {
        Self { store: JsonStore::new(join(&[state_dir, "known-chats.json"]), parse_state) }
    }

    /// Notes that the conversation of this message was seen now.
    pub fn record(&self, normalized: &NormalizedBridgeMessage) -> Promise<()> {
        self.record_at(normalized, time::now_ms())
    }

    pub fn record_at(&self, normalized: &NormalizedBridgeMessage, now: i64) -> Promise<()> {
        let (entry, store) = (known_chat(normalized, now), self.store.clone());
        enqueue_write(self.store.file_path(), async move {
            let file_path = store.file_path().to_owned();
            let update = move || async move {
                let mut chats = vec![entry];
                chats.extend(
                    read_unlocked(&store).await?.chats.into_iter().filter(|chat| chat.conversation_key != chats[0].conversation_key).collect::<Vec<_>>(),
                );
                store.write(&KnownChatState { chats: newest(chats) }).await
            };
            with_file_mutex(&file_path, update, FileMutexOptions::default()).await
        })
    }

    pub async fn get(&self, conversation_key: &str) -> Res<Option<CoreKnownChat>> {
        Ok(self.read().await?.chats.into_iter().find(|chat| chat.conversation_key == conversation_key))
    }

    /// The most recently seen conversations.
    pub async fn list(&self, limit: usize) -> Res<Vec<CoreKnownChat>> {
        let mut chats = self.read().await?.chats;
        chats.truncate(limit);
        Ok(chats)
    }

    async fn read(&self) -> Res<KnownChatState> {
        let store = self.store.clone();
        with_file_mutex(self.store.file_path(), move || async move { read_unlocked(&store).await }, FileMutexOptions::default()).await
    }
}

fn known_chat(normalized: &NormalizedBridgeMessage, now: i64) -> CoreKnownChat {
    let filled = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
    let thread_id = filled(&normalized.thread_id).filter(|_| normalized.conversation_key != normalized.access_conversation_key);
    let named = |name: &Option<String>| name.as_deref().map(trim).filter(|name| !name.is_empty()).map(str::to_owned);
    let name = named(&normalized.chat_name)
        .or_else(|| named(&normalized.sender_name).filter(|_| normalized.bridge_chat_type == BridgeChatType::Private))
        .unwrap_or_else(|| normalized.chat_id.clone());
    CoreKnownChat {
        chat_id: normalized.chat_id.clone(),
        conversation_key: normalized.conversation_key.clone(),
        bridge_chat_id: normalized.bridge_chat_id.into(),
        bridge_access_chat_id: normalized.bridge_access_chat_id.into(),
        chat_type: normalized.bridge_chat_type.as_str(),
        label: thread_id.as_ref().map_or_else(|| name.clone(), |thread_id| format!("{name} / {thread_id}")),
        last_seen_at: time::iso(now),
        chat_mode: normalized.chat_mode.map(|mode| mode.as_str()),
        thread_id,
        chat_name: filled(&normalized.chat_name),
        sender_name: filled(&normalized.sender_name),
    }
}
