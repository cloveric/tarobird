//! `src/core/timeline.ts`
use tb_js::json::assign;
use tb_js::{Map, Value};
use tb_media::message_normalizer::NormalizedBridgeMessage;
use tb_runtime::timeline_events::append_timeline_event_best_effort;
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType};

#[derive(Clone, Debug, Default)]
pub struct CoreTimelineInput {
    pub outcome: Option<String>,
    pub detail: Option<String>,
    /// Added to what every event of a conversation says; the same key wins.
    pub metadata: Map<String, Value>,
}

/// Writes one line to the timeline of the Bot. A failure is only logged.
pub async fn append_core_timeline_event(state_dir: &str, normalized: &NormalizedBridgeMessage, kind: TimelineEventType, input: CoreTimelineInput) {
    let mut metadata = Map::new();
    metadata.insert("sourceChatId".to_owned(), normalized.chat_id.as_str().into());
    metadata.insert("messageId".to_owned(), normalized.message_id.as_str().into());
    metadata.insert("bridgeChatType".to_owned(), normalized.bridge_chat_type.as_str().into());
    assign(&mut metadata, &input.metadata);
    let event = TimelineEvent {
        channel: Some(TimelineChannel::Gateway),
        chat_id: Some(normalized.bridge_chat_id),
        user_id: Some(normalized.bridge_user_id),
        conversation_key: Some(normalized.conversation_key.clone()),
        outcome: input.outcome,
        detail: input.detail,
        metadata: Some(metadata),
        ..TimelineEvent::new(kind)
    };
    append_timeline_event_best_effort(state_dir, event, "Conversation timeline event").await;
}
