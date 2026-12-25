//! `src/core/message-handler.ts`, first half: a user message from its arrival
//! until its turn has come. `crate::turn` is the second half.
//!
//! Much here is decided synchronously, before the first await: who owns a queue
//! slot, a batch or a run. A second message can arrive at every await.
use std::rc::Rc;

use tb_core_api::{Bridge, Channel, FetchedMessage, ServiceRuntime};
use tb_js::json::ValueExt;
use tb_js::string::{head16, trim};
use tb_js::{Res, json, re};
use tb_media::message_normalizer::{ChatMode, IncomingMessage, NormalizedBridgeMessage, ReplyContext, normalize_core_message};
use tb_media::platform_policy::gateway_requires_mention;

use crate::turn::TurnContext;

mod accept;
mod batch;
mod queue;

/// Input of `handleCoreMessage`.
#[derive(Clone)]
pub struct MessageInput {
    pub channel: Channel,
    pub bridge: Bridge,
    pub runtime: ServiceRuntime,
    pub state_dir: String,
    pub instance_name: Option<String>,
    pub message: IncomingMessage,
    pub require_mention_in_group: Option<bool>,
    pub workspace_override: Option<String>,
}

/// Whether the message was for this Bot.
pub async fn handle_core_message(input: MessageInput) -> Res<bool> {
    let MessageInput { channel, bridge, runtime, state_dir, instance_name, mut message, require_mention_in_group, workspace_override } = input;
    let private = message.chat_type == "p2p";
    let require_mention = !private && gateway_requires_mention(&state_dir, &message.chat_id, Some(require_mention_in_group != Some(false))).await?;
    // The App has no topics: a group conversation shares one session.
    message.chat_mode = Some(if private { ChatMode::P2p } else { message.chat_mode.unwrap_or(ChatMode::Group) });

    let mut normalized = if require_mention {
        match normalize_core_message(message.clone(), true) {
            Some(normalized) => normalized,
            None => match normalize_core_message(message, false) {
                Some(unmentioned) if batch::is_awaited_unmentioned_core_attachment(&runtime, &unmentioned) => unmentioned,
                _ => return Ok(false),
            },
        }
    } else {
        match normalize_core_message(message, false) {
            Some(normalized) => normalized,
            None => return Ok(false),
        }
    };
    enrich_core_reply_context(&channel, &mut normalized).await;
    let context = TurnContext { channel, bridge, runtime, state_dir, instance_name, require_mention_in_group, workspace_override };
    accept::run_accepted_core_message(Rc::new(context), normalized).await
}

/// Looks up the text of the message that this one quotes. Without it the
/// message goes on without a quote.
async fn enrich_core_reply_context(channel: &Channel, normalized: &mut NormalizedBridgeMessage) {
    let Some(message_id) = normalized.reply_to_message_id.clone() else { return };
    let Ok(Some(fetched)) = channel.fetch_message(&message_id).await else { return };
    let text = summarize_core_fetched_message(&fetched);
    if !text.is_empty() {
        normalized.reply_context = Some(ReplyContext { message_id, text });
    }
}

fn summarize_core_fetched_message(message: &FetchedMessage) -> String {
    let content = trim(message.content.as_deref().unwrap_or(""));
    if content.is_empty() {
        return String::new();
    }
    let parsed = json::parse(content).ok();
    let text = parsed.as_ref().and_then(|parsed| parsed.str_prop("text")).filter(|text| !text.is_empty()).unwrap_or(content);
    head16(trim(&re!(r"\s+\n", "g").replace_all(text, "\n")), 2000).to_owned()
}

#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;
