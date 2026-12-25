//! What every card action shares: whose card it was, whether they may, and what
//! the timeline records about it.
use tb_core_api::{AccessDecision, AccessInput, SendInput};
use tb_delivery::delivery::reply_options;
use tb_js::json::assign;
use tb_js::{Map, Res, Value, obj};
use tb_locale::core_locale::{render_core_operator_access_denied, resolve_core_locale};
use tb_media::message_normalizer::{core_access_chat_id_from_conversation_key, core_access_conversation_key_from_conversation_key, stable_core_numeric_id};
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType};

use super::CardActionInput;
use tb_cards::id_map::{CoreNumericIdKind, assert_stable_core_id_mappings};
use tb_runtime::timeline_events::append_timeline_event_best_effort;

pub(super) fn chat_type(group: bool) -> &'static str {
    if group { "group" } else { "private" }
}

/// An object literal as the map the timeline takes.
pub(super) fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// One card action of one person in one conversation, as the timeline names it.
#[derive(Clone)]
pub(super) struct ActionScope {
    pub state_dir: String,
    pub chat_id: String,
    /// The message with the card.
    pub reply_to: String,
    pub conversation_key: String,
    /// `bridgeChatType === "group"`
    pub group: bool,
    pub user_id: i64,
}

/// What an event says besides whose it is.
#[derive(Default)]
pub(super) struct ActionEvent<'a> {
    pub action: &'a str,
    pub outcome: Option<&'a str>,
    pub detail: Option<String>,
    pub metadata: Map<String, Value>,
}

impl ActionScope {
    async fn append(&self, kind: TimelineEventType, event: ActionEvent<'_>, label: &str) {
        let mut metadata = object(obj! {
            "source": "card_action",
            "action": event.action,
            "larkChatId": self.chat_id.as_str(),
            "larkMessageId": self.reply_to.as_str(),
            "bridgeChatType": chat_type(self.group),
        });
        assign(&mut metadata, &event.metadata);
        let entry = TimelineEvent {
            channel: Some(TimelineChannel::Gateway),
            chat_id: Some(stable_core_numeric_id(&self.conversation_key)),
            user_id: Some(self.user_id),
            conversation_key: Some(self.conversation_key.clone()),
            outcome: event.outcome.map(str::to_owned),
            detail: event.detail,
            metadata: Some(metadata),
            ..TimelineEvent::new(kind)
        };
        append_timeline_event_best_effort(&self.state_dir, entry, label).await;
    }

    pub(super) async fn engine_event(&self, event: ActionEvent<'_>) {
        self.append(TimelineEventType::EngineEvent, event, "Lark card action engine timeline event").await;
    }

    pub(super) async fn delivery_failed(&self, event: ActionEvent<'_>) {
        self.append(TimelineEventType::EngineEventDeliveryFailed, event, "Lark card action engine timeline event").await;
    }

    /// Persist acceptance before enqueueing. The service restart guard pairs
    /// this with turn.completed, so a card action waiting behind another turn
    /// cannot be mistaken for an idle instance during a deferred release restart.
    pub(super) async fn input_received(&self, action: &str, metadata: Value) {
        let event = ActionEvent { action, outcome: Some("accepted"), detail: None, metadata: object(metadata) };
        self.append(TimelineEventType::InputReceived, event, "Lark card action input timeline event").await;
    }

    pub(super) async fn turn_started(&self, action: &str, metadata: Map<String, Value>) {
        let event = ActionEvent { action, metadata, ..ActionEvent::default() };
        self.append(TimelineEventType::TurnStarted, event, "Lark card action turn timeline event").await;
    }

    pub(super) async fn turn_completed(&self, event: ActionEvent<'_>) {
        self.append(TimelineEventType::TurnCompleted, event, "Lark card action turn timeline event").await;
    }
}

impl CardActionInput {
    /// `stableCoreNumericId("user:" + operator)`
    pub(super) fn user_id(&self) -> i64 {
        stable_core_numeric_id(&format!("user:{}", self.event.operator_id))
    }

    /// `None` without a state folder: then nothing is recorded.
    pub(super) fn scope(&self, conversation_key: &str, group: bool) -> Option<ActionScope> {
        Some(ActionScope {
            state_dir: self.state_dir.clone()?,
            chat_id: self.event.chat_id.clone(),
            reply_to: self.event.message_id.clone(),
            conversation_key: conversation_key.to_owned(),
            group,
            user_id: self.user_id(),
        })
    }

    /// Sends a text as the reply to the card.
    pub(super) async fn reply(&self, text: String, reply_in_thread: bool) -> Res {
        let options = reply_options(Some(&self.event.message_id), reply_in_thread);
        self.channel.send(&self.event.chat_id, SendInput::Text(text), options).await.map(drop)
    }

    /// Whether this person may do this in the conversation the card names. A
    /// refusal has been answered and recorded.
    pub(super) async fn ensure_access(&self, conversation_key: &str, group: bool, reply_in_thread: bool, action: &str) -> Res<bool> {
        let (Some(bridge), Some(state_dir), Some(scope)) = (&self.bridge, &self.state_dir, self.scope(conversation_key, group)) else { return Ok(true) };
        let chat_id = core_access_chat_id_from_conversation_key(conversation_key);
        let conversation_chat_id = stable_core_numeric_id(conversation_key);
        let access_key = core_access_conversation_key_from_conversation_key(conversation_key);
        let locale = resolve_core_locale(state_dir).await;
        assert_stable_core_id_mappings(
            state_dir,
            &[
                (CoreNumericIdKind::Chat, conversation_chat_id, conversation_key),
                (CoreNumericIdKind::Chat, chat_id, &access_key),
                (CoreNumericIdKind::User, scope.user_id, &self.event.operator_id),
            ],
        )
        .await?;
        let decision = bridge
            .check_access(AccessInput {
                chat_id,
                conversation_chat_id: Some(conversation_chat_id),
                user_id: scope.user_id,
                chat_type: chat_type(group).to_owned(),
                message_thread_id: None,
                conversation_key: Some(conversation_key.to_owned()),
                locale: Some(locale),
            })
            .await?;
        let text = match decision {
            AccessDecision::Allow => return Ok(true),
            AccessDecision::Reply { text, .. } | AccessDecision::Deny { text, .. } => text,
        };
        self.reply(text.unwrap_or_else(|| render_core_operator_access_denied(locale)), reply_in_thread).await?;
        let metadata = object(obj! { "phase": "access" });
        scope.turn_completed(ActionEvent { action, outcome: Some("denied"), detail: Some("access denied".to_owned()), metadata }).await;
        Ok(false)
    }
}
