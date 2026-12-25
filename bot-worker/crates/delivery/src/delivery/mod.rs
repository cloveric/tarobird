//! `src/core/delivery.ts`: carries out what an answer asks for after the turn.
//! Files, tool calls and reminders come first, the text last.
//!
//! The original serves Feishu too. Left out, because the App never gets there:
//! splitting long Markdown, mentions, cards that ask for a missing permission,
//! separate caption messages, and `allowAnyAbsolutePath`, which the App
//! ignores.
use std::collections::HashSet;

use bytes::Bytes;
use tb_cards::card_renderer::normalize_core_markdown;
use tb_core_api::{Channel, MediaKind, SendInput, SendOptions, ServiceRuntime};
use tb_engine_api::Locale;
use tb_js::path::basename;
use tb_js::{JsError, Map, Res, Value, fs, obj};
use tb_locale::core_locale::resolve_core_locale;
use tb_locale::host_t;
use tb_media::codex_file_citations::render_codex_file_citations;
use tb_media::codex_web_citations::{CodexWebCitationOptions, render_codex_web_citations};
use tb_media::delivery_preflight::{
    CoreFileRejectReason, CoreSendPathKind, InlineFile, extract_whole_response_file_block, preflight_core_delivery_path, preflight_core_inline_file,
    resolve_reply_artifact_path,
};
use tb_media::message_normalizer::NormalizedBridgeMessage;
use tb_media::shared::cron_tags::{extract_cron_add_tag_matches, strip_cron_add_tags};
use tb_media::shared::delivery_tags::{
    extract_delivery_tag_matches, extract_invalid_delivery_pseudo_tag_matches, strip_delivery_tags, strip_invalid_delivery_pseudo_tags,
};
use tb_media::shared::tool_tags::{
    ToolTagMatch, extract_core_tool_tag_matches, is_malformed_core_attachment_directive, is_malformed_core_widget_directive, parse_core_tool_tag_payload,
    strip_core_tool_tags,
};
use tb_runtime::timeline_events::append_timeline_event_best_effort;
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType};

use crate::errors::{ErrorPhase, render_core_user_facing_error};
use crate::redaction::redact_core_error_detail;
use crate::video_delivery::send_core_video;

mod cards;
mod files;
mod images;
mod questions;
mod recovery_response;
mod tools;

pub use questions::{TrackedChoiceCard, UserInputRequest, deliver_core_user_input_request, send_tracked_core_choice_card, track_core_choice_card};
pub use recovery_response::{build_core_recovery_response, caption_for_core_image, has_core_post_turn_delivery};

use files::{
    CORE_FILE_UPLOAD_MAX_BYTES, Rejection, claim_core_artifact_path, effective_core_send_path_kind, reject_reason_from_error, render_core_file_delivery_error,
};
use images::ImageArtifact;

/// Whether an answer may create or change reminders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CronMutations {
    #[default]
    Allowed,
    /// Scheduled task results must not create or mutate schedules recursively.
    Scheduled,
    /// Neither may a spoken turn of a group discussion.
    Discussion,
}

/// Input of `deliverCoreResponse`.
#[derive(Clone)]
pub struct DeliverResponse {
    pub channel: Channel,
    pub runtime: ServiceRuntime,
    pub chat_id: String,
    pub reply_to: Option<String>,
    pub reply_in_thread: bool,
    pub text: String,
    pub state_dir: String,
    pub request_output_dir: Option<String>,
    pub workspace_override: Option<String>,
    pub conversation_key: Option<String>,
    /// `bridgeChatType === "group"`; `None` when unknown.
    pub group: Option<bool>,
    pub bridge_chat_id: Option<i64>,
    pub bridge_user_id: Option<i64>,
    pub lark_thread_id: Option<String>,
    pub lark_message_id: Option<String>,
    pub instance_name: Option<String>,
    /// `false`: the text is shown elsewhere, for example in the run card.
    pub send_text: bool,
    pub cron_mutations: CronMutations,
}

impl DeliverResponse {
    pub fn new(channel: Channel, runtime: ServiceRuntime, chat_id: impl Into<String>, text: impl Into<String>, state_dir: impl Into<String>) -> Self {
        Self {
            channel,
            runtime,
            chat_id: chat_id.into(),
            reply_to: None,
            reply_in_thread: false,
            text: text.into(),
            state_dir: state_dir.into(),
            request_output_dir: None,
            workspace_override: None,
            conversation_key: None,
            group: None,
            bridge_chat_id: None,
            bridge_user_id: None,
            lark_thread_id: None,
            lark_message_id: None,
            instance_name: None,
            send_text: true,
            cron_mutations: CronMutations::Allowed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeliveryResult {
    /// True only when every requested post-turn action received a definite success.
    pub ok: bool,
    /// Whether the cleaned answer text (or an inline file response) became visible.
    pub text_delivered: bool,
}

/// One answer on its way to its conversation.
struct Delivery<'a> {
    input: &'a DeliverResponse,
    locale: Locale,
    options: SendOptions,
}

impl Delivery<'_> {
    async fn send(&self, message: SendInput) -> Res {
        self.input.channel.send(&self.input.chat_id, message, self.options.clone()).await.map(|_| ())
    }

    async fn notice(&self, text: impl Into<String>) -> Res {
        self.send(SendInput::Text(text.into())).await
    }

    async fn markdown(&self, text: &str) -> Res {
        send_core_markdown(&self.input.channel, &self.input.chat_id, text, self.options.clone()).await
    }

    async fn error_event(&self, kind: TimelineEventType, detail: impl Into<String>, metadata: Value, label: &str) {
        let input = self.input;
        let event = TimelineEvent {
            channel: Some(TimelineChannel::Gateway),
            chat_id: input.bridge_chat_id,
            user_id: input.bridge_user_id,
            conversation_key: input.conversation_key.clone(),
            outcome: Some("error".to_owned()),
            detail: Some(detail.into()),
            metadata: object(metadata),
            ..TimelineEvent::new(kind)
        };
        append_timeline_event_best_effort(&input.state_dir, event, label).await;
    }

    /// `larkMessageId ?? replyTo`
    fn message_id(&self) -> Option<&str> {
        self.input.lark_message_id.as_deref().or(self.input.reply_to.as_deref())
    }
}

fn object(value: Value) -> Option<Map<String, Value>> {
    match value {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn chat_type(group: Option<bool>) -> Option<&'static str> {
    group.map(|group| if group { "group" } else { "private" })
}

/// `coreReplyOptions`
pub fn reply_options(reply_to: Option<&str>, reply_in_thread: bool) -> SendOptions {
    match reply_to.filter(|message_id| !message_id.is_empty()) {
        Some(message_id) => SendOptions { reply_to: Some(message_id.to_owned()), reply_in_thread },
        None => SendOptions::default(),
    }
}

/// The options of a direct reply to this message; also `coreCommandReplyOptions`.
pub fn reply_to_message(message: &NormalizedBridgeMessage) -> SendOptions {
    SendOptions { reply_to: Some(message.message_id.clone()), reply_in_thread: message.in_thread() }
}

/// The App shows Markdown of any length in one message.
pub async fn send_core_markdown(channel: &Channel, chat_id: &str, markdown: &str, options: SendOptions) -> Res {
    channel.send(chat_id, SendInput::Markdown(normalize_core_markdown(markdown)), options).await.map(|_| ())
}

pub async fn deliver_core_response(input: DeliverResponse) -> Res<DeliveryResult> {
    let locale = resolve_core_locale(&input.state_dir).await;
    let delivery = Delivery { input: &input, locale, options: reply_options(input.reply_to.as_deref(), input.reply_in_thread) };
    if let Some(file) = extract_whole_response_file_block(&input.text) {
        let ok = deliver_inline_file(&delivery, file).await?;
        return Ok(DeliveryResult { ok, text_delivered: ok });
    }

    let mut ok = true;
    let text = &input.text;
    let invalid_directives = extract_invalid_delivery_pseudo_tag_matches(text).len();
    if invalid_directives > 0 {
        ok = false;
        let metadata = obj! {
            "phase": "post-turn",
            "invalidDirectiveCount": invalid_directives,
            "larkChatId": input.chat_id.as_str(),
            "larkMessageId" ?: delivery.message_id(),
        };
        let kind = TimelineEventType::EngineEventDeliveryFailed;
        delivery.error_event(kind, "invalid delivery directive", metadata, "invalid Lark delivery directive").await;
        delivery
            .notice(host_t!(locale, "交付失败：回复使用了无法执行的发送指令。请改用 [send-file:/绝对路径]、[send-image:/绝对路径] 或 send.* 工具调用后重试。"))
            .await?;
    }
    // Structured and legacy send directives are alternative spellings of the
    // same operation. Claim paths across both before sending so a model cannot
    // accidentally upload one artifact twice by emitting both protocols.
    let mut claimed = HashSet::new();
    for found in extract_core_tool_tag_matches(text) {
        ok &= deliver_tool_tag(&delivery, &found, &mut claimed).await?;
    }
    for found in extract_cron_add_tag_matches(text) {
        match tools::execute_core_tool_tag(&delivery, "cron.add", &Value::String(found.payload), &mut claimed).await {
            Ok(tool_ok) => ok &= tool_ok,
            Err(error) => {
                ok = false;
                delivery.notice(render_core_user_facing_error(&error, ErrorPhase::Tool, locale)).await?;
            }
        }
    }
    ok &= deliver_legacy_tags(&delivery, &mut claimed).await?;

    // Deliver the cleaned answer text even when a tool tag or file was rejected —
    // the rejection notices above are sent IN ADDITION to the text, never instead
    // of it: one bad tag must not swallow the whole answer.
    let mut text_delivered = false;
    if input.send_text {
        let cleaned = strip_invalid_delivery_pseudo_tags(&strip_cron_add_tags(&strip_core_tool_tags(&strip_delivery_tags(text))));
        let cleaned = render_codex_web_citations(&render_codex_file_citations(&cleaned, locale, false), locale, CodexWebCitationOptions::default());
        if !cleaned.is_empty() {
            // Best effort: the delivery error is surfaced by the channel and the
            // timeline, and must not turn a successful engine run into a failed
            // card. A failed request may already have reached the App. Sending the
            // text again could show it twice, so recovery is left to a fresh turn.
            text_delivered = delivery.markdown(&cleaned).await.is_ok();
            if !text_delivered {
                ok = false;
                let metadata = obj! {
                    "phase": "final-markdown",
                    "failedChunks": 1,
                    "larkChatId": input.chat_id.as_str(),
                    "larkMessageId" ?: delivery.message_id(),
                };
                let kind = TimelineEventType::EngineEventDeliveryFailed;
                delivery.error_event(kind, "1 markdown chunk(s) failed", metadata, "Lark markdown delivery failure").await;
                let _ = delivery.notice(host_t!(locale, "回复有部分内容未送达（1 个分块）。请让我重新发送。")).await;
            }
        }
    }
    Ok(DeliveryResult { ok, text_delivered })
}

/// An answer that is nothing but one file.
async fn deliver_inline_file(delivery: &Delivery<'_>, file: InlineFile) -> Res<bool> {
    let refused = preflight_core_inline_file(&file).err();
    let InlineFile { file_name, body } = file;
    if let Some((reason, file_bytes)) = refused {
        let detail = (reason == CoreFileRejectReason::TooLarge).then(|| format!("{file_bytes} bytes > {CORE_FILE_UPLOAD_MAX_BYTES}"));
        delivery.rejected(Rejection { path: &file_name, real_path: None, reason, detail, kind: CoreSendPathKind::File }).await;
        delivery.notice(render_core_file_delivery_error(reason, delivery.locale, None, Some(&file_name), Some(file_bytes))).await?;
        return Ok(false);
    }
    let source = Bytes::from(body);
    let bytes = source.len();
    let sent = delivery.send(SendInput::Media { kind: MediaKind::File, source, file_name: Some(file_name.clone()), caption: None }).await;
    if let Err(error) = sent {
        let (reason, detail) = (CoreFileRejectReason::UploadFailed, Some(error.message().to_owned()));
        delivery.rejected(Rejection { path: &file_name, real_path: None, reason, detail, kind: CoreSendPathKind::File }).await;
        delivery.notice(render_core_file_delivery_error(reason, delivery.locale, None, Some(&file_name), None)).await?;
        return Ok(false);
    }
    delivery.accepted(&file_name, bytes, CoreSendPathKind::File, None).await;
    Ok(true)
}

async fn deliver_tool_tag(delivery: &Delivery<'_>, found: &ToolTagMatch, claimed: &mut HashSet<String>) -> Res<bool> {
    let locale = delivery.locale;
    let (tool_name, error) = match parse_core_tool_tag_payload(&found.payload) {
        Ok(tool) => match tools::execute_core_tool_tag(delivery, &tool.name, &tool.payload, claimed).await {
            Ok(ok) => return Ok(ok),
            // Widget validation can throw SyntaxError after valid tool JSON. A
            // malformed invocation earns widget copy only when its tool name is clear.
            Err(error) => (tool.name, error),
        },
        Err(error) => {
            let widget = is_malformed_core_widget_directive(&found.payload);
            if widget || is_malformed_core_attachment_directive(&found.payload) {
                append_tool_error(delivery, if widget { "send.widget" } else { "send.*" }, &JsError::new("invalid-directive")).await;
                let text = if widget {
                    "交互组件没发出来。Bot 的发送指令无法读取。请让 Bot 只补发这个组件。"
                } else {
                    "有附件没发出来。Bot 的发送指令无法读取。请让 Bot 只补发缺少的附件。"
                };
                delivery.notice(host_t!(locale, text)).await?;
                return Ok(false);
            }
            if error.is("SyntaxError") {
                let text = host_t!(locale, "错误：tool tag JSON 格式无效，未执行。批量文件或长文本请改用 fenced tool-call 代码块。");
                delivery.notice(text).await?;
                return Ok(false);
            }
            ("unknown".to_owned(), error)
        }
    };
    append_tool_error(delivery, &tool_name, &error).await;
    delivery
        .notice(if tool_name == "send.widget" {
            host_t!(locale, "图形未能确认发布。请让 Bot 检查图形内容和交付状态后再处理，详细原因已记录到日志。")
        } else {
            render_core_user_facing_error(&error, ErrorPhase::Tool, locale)
        })
        .await?;
    Ok(false)
}

async fn append_tool_error(delivery: &Delivery<'_>, tool_name: &str, error: &JsError) {
    let input = delivery.input;
    let metadata = obj! {
        "phase": "tool",
        "tool": tool_name,
        "larkChatId": input.chat_id.as_str(),
        "larkMessageId" ?: delivery.message_id(),
        "bridgeChatType" ?: chat_type(input.group),
    };
    delivery.error_event(TimelineEventType::ServiceError, redact_core_error_detail(error), metadata, "Lark tool error timeline event").await;
}

/// `[send-file:…]` and `[send-image:…]`
async fn deliver_legacy_tags(delivery: &Delivery<'_>, claimed: &mut HashSet<String>) -> Res<bool> {
    let (input, locale) = (delivery.input, delivery.locale);
    let mut matches = Vec::new();
    for mut found in extract_delivery_tag_matches(&input.text) {
        found.path = resolve_reply_artifact_path(&found.path).await;
        if claim_core_artifact_path(claimed, &found.path).await {
            matches.push(found);
        }
    }
    if matches.is_empty() {
        return Ok(true);
    }
    let mut ok = true;
    let roots = delivery.roots().await;
    // One identical failure notice per delivery, not one per file: a reply
    // carrying five refused tags posted the same lecture five times. The
    // timeline still records every rejected path individually.
    let mut sent_errors: HashSet<String> = HashSet::new();
    // Image descriptors are collected, but image bodies are read only while each
    // upload is in flight. This keeps a large titled series from living in RAM at once.
    let mut images = Vec::new();
    for found in matches {
        let path = found.path;
        let kind = effective_core_send_path_kind(if found.prefer_photo { CoreSendPathKind::Image } else { CoreSendPathKind::File }, &path);
        let file = match preflight_core_delivery_path(&path, &roots).await {
            Ok(file) => file,
            Err(refused) => {
                ok = false;
                let text = delivery.refused(&path, kind, refused).await;
                if sent_errors.insert(text.clone()) {
                    delivery.notice(text).await?;
                }
                continue;
            }
        };
        if found.prefer_photo {
            images.push(ImageArtifact { path, caption: caption_for_core_image(&input.text, found.index) });
            continue;
        }
        if let Err(error) = deliver_legacy_file(delivery, &path, &file.real_path, kind, &mut ok).await {
            ok = false;
            let (reason, detail) = (reject_reason_from_error(&error), Some(redact_core_error_detail(&error)));
            delivery.rejected(Rejection { path: &path, real_path: None, reason, detail, kind }).await;
            delivery.notice(render_core_file_delivery_error(reason, locale, None, Some(basename(&path)), None)).await?;
        }
    }
    if !images.is_empty() {
        // Best-effort: image delivery must never abort the text reply or the rest of
        // the turn. Per-image failures already record rejected-timeline events.
        ok &= delivery.send_images(&images).await.unwrap_or(false);
    }
    Ok(ok)
}

/// Fails when the file cannot be read, and when the notice about a failed
/// upload cannot be sent.
async fn deliver_legacy_file(delivery: &Delivery<'_>, path: &str, real_path: &str, kind: CoreSendPathKind, ok: &mut bool) -> Res {
    let input = delivery.input;
    let source = Bytes::from(fs::read(real_path).await?);
    let (bytes, file_name) = (source.len(), basename(real_path));
    let sent = if kind == CoreSendPathKind::Video {
        send_core_video(&input.channel, &input.chat_id, source, file_name, delivery.options.clone()).await
    } else {
        delivery.send(SendInput::Media { kind: MediaKind::File, source, file_name: Some(file_name.to_owned()), caption: None }).await
    };
    if let Err(error) = sent {
        *ok = false;
        // The file was read fine — the App rejected the upload. Say so instead
        // of the misleading "failed to read the file".
        let (reason, detail) = (CoreFileRejectReason::UploadFailed, Some(error.message().to_owned()));
        delivery.rejected(Rejection { path, real_path: Some(real_path), reason, detail, kind }).await;
        return delivery.notice(render_core_file_delivery_error(reason, delivery.locale, None, Some(file_name), None)).await;
    }
    delivery.accepted(file_name, bytes, kind, None).await;
    Ok(())
}
