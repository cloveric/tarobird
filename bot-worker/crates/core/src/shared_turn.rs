//! Helpers of `src/core/message-handler.ts` that a message needs both before
//! and during its turn: the state of its "queued" card, the deferral to the
//! next worker, access replies and what an attachment is.
use tb_core_api::{AccessDecision, AccessInput, Bridge, Channel, QueueCard, ServiceRuntime, receipt_deferred};
use tb_engine_api::{AdapterUsage, Locale};
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{JsError, Res, Value, obj, re};
use tb_locale::core_locale::render_core_chat_access_denied;
use tb_locale::host_t;
use tb_media::media_extensions::has_transcribable_video_extension;
use tb_media::message_normalizer::{AttachmentKind, BridgeChatType, NormalizedAttachment, NormalizedBridgeMessage};
use tb_protocol::voice_presentation::is_generated_voice_filename;
use tb_state::timeline_log::TimelineEventType;

use crate::commands::format_core_access_reply;
use crate::turn::TurnContext;
use tb_cards::card_renderer::{QueueLifecycle, render_core_queue_lifecycle_card};
use tb_cards::managed_card::update_managed_card;
use tb_cards::timeline::{CoreTimelineInput, append_core_timeline_event};

/// `appendCoreTimelineEvent`. An empty outcome or detail is left out, as is
/// `Value::Null` for the metadata.
pub async fn append_turn_event(state_dir: &str, message: &NormalizedBridgeMessage, kind: TimelineEventType, outcome: &str, detail: &str, metadata: Value) {
    let text = |text: &str| Some(text.to_owned()).filter(|text| !text.is_empty());
    let metadata = match metadata {
        Value::Object(metadata) => metadata,
        _ => Default::default(),
    };
    append_core_timeline_event(state_dir, message, kind, CoreTimelineInput { outcome: text(outcome), detail: text(detail), metadata }).await;
}

pub fn claude_goal_receipt_text(receipt: Option<&Value>, locale: Locale) -> String {
    let flag = |key: &str| receipt.and_then(|receipt| receipt.prop(key)).is_some_and(ValueExt::truthy);
    let state = receipt.and_then(|receipt| receipt.str_prop("state"));
    if flag("rejection") {
        return if state == Some("active") {
            host_t!(locale, "Claude 未受理这个目标。原有目标仍保留。可用 /goal 查询原生状态。")
        } else {
            host_t!(locale, "Claude 未受理这个目标。可用 /goal 查询原生状态。")
        };
    }
    match state {
        Some("active") if flag("capped") => host_t!(locale, "本轮达到 Claude 的目标检查次数限制；原生目标仍保留。可用 /goal 查询，或用 /goal clear 清除。"),
        Some("active") => host_t!(locale, "本轮已结束；原生目标仍保留。可用 /goal 查询，或用 /goal clear 清除。"),
        Some("none") if flag("cleared") => host_t!(locale, "Claude 已确认清除目标。"),
        Some("none") => host_t!(locale, "Claude 当前未报告已设置的目标；这不代表已确认达成目标条件。"),
        _ => host_t!(locale, "尚未核实原生目标状态，可用 /goal 查询。"),
    }
}

pub fn merge_core_turn_usage(first: Option<AdapterUsage>, second: Option<AdapterUsage>) -> Option<AdapterUsage> {
    let (first, second) = match (first, second) {
        (Some(first), Some(second)) => (first, second),
        (first, second) => return first.or(second),
    };
    let either = first.cached_tokens.is_some() || second.cached_tokens.is_some();
    let cost = first.cost_usd.is_some() || second.cost_usd.is_some();
    Some(AdapterUsage {
        input_tokens: first.input_tokens + second.input_tokens,
        output_tokens: first.output_tokens + second.output_tokens,
        cached_tokens: either.then(|| first.cached_tokens.unwrap_or(0) + second.cached_tokens.unwrap_or(0)),
        cost_usd: cost.then(|| first.cost_usd.unwrap_or(0.0) + second.cost_usd.unwrap_or(0.0)),
        ..AdapterUsage::default()
    })
}

/// Whether the answer consists of one non-empty `file:` block and nothing else.
pub fn is_whole_response_file_block_text(text: &str) -> bool {
    re!(r"```file:([^\n`]+)\n([\s\S]*?)```").exec(text).is_some_and(|found| {
        let around = [&text[..found.start()], &text[found.end()..]];
        !trim(found.at(1)).is_empty() && !found.at(2).is_empty() && around.iter().all(|part| trim(part).is_empty())
    })
}

/// Checks access for the sender of this message. `None`: allowed; otherwise the
/// reply that explains the refusal.
pub async fn denied_core_access_reply(bridge: &Bridge, message: &NormalizedBridgeMessage, locale: Locale) -> Res<Option<String>> {
    let decision = bridge
        .check_access(AccessInput {
            chat_id: message.bridge_access_chat_id,
            conversation_chat_id: Some(message.bridge_chat_id),
            user_id: message.bridge_user_id,
            chat_type: message.bridge_chat_type.as_str().to_owned(),
            message_thread_id: None,
            conversation_key: Some(message.conversation_key.clone()),
            locale: Some(locale),
        })
        .await?;
    Ok(match decision {
        AccessDecision::Allow => None,
        AccessDecision::Reply { text, .. } | AccessDecision::Deny { text, .. } => {
            let text = text.unwrap_or_else(|| render_core_chat_access_denied(locale));
            Some(format_core_denied_access_reply(&text, message, locale))
        }
    })
}

pub fn format_core_denied_access_reply(text: &str, message: &NormalizedBridgeMessage, locale: Locale) -> String {
    let base = format_core_access_reply(text);
    if message.bridge_chat_type != BridgeChatType::Group || base.contains("/invite group") || base.contains("/group allow") {
        return base;
    }
    let hint = host_t!(locale, "如果你是已授权用户，可在本群发送 `/invite group` 或 `/group allow` 允许当前群；否则请先私聊 bot 完成配对。");
    format!("{base}\n\n{hint}")
}

/// Takes back what an input that has not started already showed. The caller
/// returns the error, which rolls back the receipt of the message.
#[must_use = "the input is deferred by returning this error"]
pub async fn defer_core_queued_turn(input: &TurnContext, message: &NormalizedBridgeMessage) -> JsError {
    if let Some(queued) = input.runtime.queue_cards.take(&message.message_id) {
        let _ = input.channel.recall_message(&queued.message_id).await;
    }
    let metadata = obj! { "phase": "restart-defer" };
    append_turn_event(&input.state_dir, message, TimelineEventType::TurnCompleted, "skipped", "deferred pending worker restart", metadata).await;
    receipt_deferred()
}

/// Updates a "queued" card in place. Returns whether the update landed;
/// otherwise the caller sends a fresh card or notice instead.
pub async fn update_core_queue_card_in_place(channel: &Channel, queued: &QueueCard, card: Value) -> bool {
    match &queued.handle {
        Some(handle) => update_managed_card(channel, handle, card.into(), false).await,
        None => channel.update_card(&queued.message_id, card.into(), false).await.is_ok(),
    }
}

/// A queued task ran without a run card taking this "queued" card over — most
/// commonly a slash command, which the command handler processes and returns
/// from before the run-card hand-off (that hand-off is what normally
/// transitions the card in place). The task's real outcome was already posted
/// as its own message, so this card is now stale. Recall it for a clean thread.
pub async fn settle_lingering_core_queue_card(channel: &Channel, queued: &QueueCard) {
    let _ = channel.recall_message(&queued.message_id).await;
}

pub async fn transition_queued_core_card_to_started(channel: &Channel, runtime: &ServiceRuntime, message: &NormalizedBridgeMessage, locale: Locale) {
    let Some(queued) = runtime.queue_cards.get(&message.message_id) else { return };
    let progress = if message.attachments.iter().any(|attachment| is_transcribable_core_attachment(attachment, None)) {
        host_t!(locale, "已结束排队，正在转写音视频（包含下载准备）；完成后会自动交给模型继续处理。")
    } else if !message.attachments.is_empty() {
        host_t!(locale, "已结束排队，正在读取附件；完成后会自动继续处理。")
    } else {
        host_t!(locale, "已结束排队，当前任务已经开始处理。")
    };
    let card = render_core_queue_lifecycle_card(Some(&message.message_id), &message.conversation_key, QueueLifecycle::Started, &progress);
    if update_core_queue_card_in_place(channel, &queued, card).await {
        return;
    }
    // If the in-place transition failed, remove the misleading live queue card.
    // The regular run-card path will create a fresh card after preparation.
    runtime.queue_cards.delete(&message.message_id);
    let _ = channel.recall_message(&queued.message_id).await;
}

/// Videos and recordings made for the Bot become text; an uploaded audio file
/// stays a file.
pub fn is_transcribable_core_attachment(attachment: &NormalizedAttachment, fallback_path: Option<&str>) -> bool {
    if is_video_core_attachment(attachment, fallback_path) {
        return true;
    }
    attachment.kind == AttachmentKind::Audio && attachment.recording.unwrap_or_else(|| attachment.file_name.as_deref().is_some_and(is_generated_voice_filename))
}

pub fn is_video_core_attachment(attachment: &NormalizedAttachment, fallback_path: Option<&str>) -> bool {
    match attachment.kind {
        AttachmentKind::Video => true,
        AttachmentKind::File if !attachment.mime.as_deref().is_some_and(|mime| re!(r"^audio\/", "i").test(mime)) => {
            has_transcribable_video_extension(attachment.file_name.as_deref().or(fallback_path).unwrap_or(""))
        }
        _ => false,
    }
}
