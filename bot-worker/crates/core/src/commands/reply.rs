//! How a command answers: a card below the message, and an event in the
//! timeline of the conversation.
use std::rc::Rc;

use tb_cards::command_cards::render_command_result_card;
use tb_cards::timeline::{CoreTimelineInput, append_core_timeline_event};
use tb_core_api::{Channel, SendInput};
use tb_delivery::delivery::{reply_to_message, send_core_markdown};
use tb_js::{Res, Value, obj};
use tb_media::message_normalizer::NormalizedBridgeMessage;
use tb_state::timeline_log::TimelineEventType;

use super::CommandInput;
use crate::shared::Reply;

/// `command.handled` with further fields.
pub(super) async fn note_command(input: &CommandInput, normalized: &NormalizedBridgeMessage, command: &str, outcome: &str, metadata: Value) {
    let metadata = metadata.as_object().cloned().unwrap_or_default();
    let event = CoreTimelineInput { outcome: Some(outcome.to_owned()), detail: Some(command.to_owned()), metadata };
    append_core_timeline_event(&input.state_dir, normalized, TimelineEventType::CommandHandled, event).await;
}

/// `sendCoreCommandMarkdown` with a card of its own.
pub(super) async fn send_command_card(input: &CommandInput, normalized: &NormalizedBridgeMessage, command: &str, card: Value) -> Res {
    input.channel.send(&normalized.chat_id, SendInput::Card(card.into()), reply_to_message(normalized)).await?;
    note_command(input, normalized, command, "success", obj! {}).await;
    Ok(())
}

/// `sendCoreCommandMarkdown`
pub(super) async fn send_command_markdown(input: &CommandInput, normalized: &NormalizedBridgeMessage, command: &str, markdown: &str) -> Res {
    send_command_card(input, normalized, command, render_command_result_card(command, markdown)).await
}

/// The `api.sendMessage` of the shared commands: plain markdown below the
/// message.
pub(super) fn markdown_reply(channel: &Channel, normalized: &NormalizedBridgeMessage) -> Reply {
    let (channel, chat_id, options) = (channel.clone(), normalized.chat_id.clone(), reply_to_message(normalized));
    Rc::new(move |text| {
        let (channel, chat_id, options) = (channel.clone(), chat_id.clone(), options.clone());
        Box::pin(async move { send_core_markdown(&channel, &chat_id, &text, options).await })
    })
}
