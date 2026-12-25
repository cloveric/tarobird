//! Messages that belong together run as one turn: a burst of attachments, the
//! text that announces or explains them, and, where it is switched on, texts in
//! quick succession.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_core_api::{PendingBatch, RECEIPT_DEFERRED_ERROR, ServiceRuntime};
use tb_engine_api::Locale;
use tb_js::string::{join_present, trim, trim_end};
use tb_js::timer::set_timeout;
use tb_js::{Deferred, Promise, Res, obj, re, spawn};
use tb_media::chat_queue::OnQueueWait;
use tb_media::message_normalizer::{BridgeChatType, NormalizedAttachment, NormalizedBridgeMessage};
use tb_state::timeline_log::TimelineEventType;

use super::queue::{enqueue_core_turn, is_slash_command, preempt_active_core_turn_if_enabled};
use crate::commands::extract_core_message_body;
use crate::shared_turn::{append_turn_event, defer_core_queued_turn};
use crate::turn::TurnContext;

/// Always-on quiet window that coalesces an attachment burst (e.g. a multi-image
/// send from the mobile picker, which arrives as N separate messages) plus the
/// same sender's caption text into ONE turn — instead of N turns where only one
/// carries the question. Independent of the opt-in batch queue mode. 500ms
/// (operator-tuned): a drag-drop batch arrives back-to-back over one connection,
/// and the window RESETS on every join, so only the gap between consecutive
/// messages must fit — while a lone image only costs 0.5s latency.
const ATTACHMENT_BURST_WINDOW_MS: u64 = 500;

/// A text-first request such as "我发你个图" and its image are separate
/// messages. Hold only explicit attachment announcements long enough for a human
/// to pick and send the file; ordinary text still enters the queue immediately.
const ANNOUNCED_ATTACHMENT_WINDOW_MS: u64 = 15_000;

/// An attachment without a mention still belongs to the Bot when the same
/// sender has just announced it.
pub(super) fn is_awaited_unmentioned_core_attachment(runtime: &ServiceRuntime, message: &NormalizedBridgeMessage) -> bool {
    message.bridge_chat_type == BridgeChatType::Group
        && !message.attachments.is_empty()
        && runtime
            .pending_batches
            .get(&message.conversation_key)
            .is_some_and(|batch| batch.awaiting_attachment.get() && batch.normalized.borrow().sender_id == message.sender_id)
}

pub(super) fn should_batch_core_message(runtime: &ServiceRuntime, message: &NormalizedBridgeMessage, command_text: &str) -> bool {
    if is_slash_command(command_text) {
        return false;
    }
    // Opt-in text batching (batch / preempt-batch queue modes): private chats
    // only. In a group, text on one conversationKey can come from DIFFERENT
    // users; merging would run a second user's text under the first sender's
    // authorization (and attribution). p2p has a single sender, so it's safe.
    if runtime.queue_policy.batch_window_ms > 0 && message.bridge_chat_type == BridgeChatType::Private && message.attachments.is_empty() {
        return true;
    }
    // Always-on attachment-burst coalescing (p2p AND groups): an
    // attachment-bearing message opens (or joins) a short quiet window, and a
    // follow-up from the SAME sender (typically the caption text) joins it.
    // Group safety: only one sender's burst ever merges — a different sender
    // neither joins nor disturbs the pending burst. Quoted replies keep their
    // own path (their composed quote would be lost in a merge).
    if message.reply_context.is_some() {
        return false;
    }
    let pending = runtime.pending_batches.get(&message.conversation_key);
    if pending.as_ref().is_some_and(|batch| batch.normalized.borrow().sender_id != message.sender_id) {
        return false;
    }
    !message.attachments.is_empty() || pending.is_some() || announces_upcoming_core_attachment(command_text)
}

pub(super) fn announces_upcoming_core_attachment(text: &str) -> bool {
    const ATTACHMENT: &str = "(?:截图|图片?|照片|文件|附件|文档|表格|压缩包|视频|音频|录音)";
    const SEND: &str = "(?:发(?!现|布|票|生|挥|明|起|热|言|的)|传|上传|补发|贴)";
    let text = re!(r"\s+", "g").replace_all(text, " ");
    let text = trim(&text);
    if text.is_empty() {
        return false;
    }
    // A question about a file that failed again is not an announcement.
    if re!(&format!("我(?:再|又).{{0,8}}{SEND}.{{0,12}}{ATTACHMENT}.{{0,12}}(?:还是|又|也).{{0,8}}(?:打不开|看不到|收不到|读不到|识别不了)")).test(text)
    {
        return false;
    }
    // 1. Chinese with a time ("马上发你截图"), 2. Chinese right now ("我发你个图"),
    // 3. English.
    re!(&format!(
        "(?:马上|待会儿?|等会儿?|等下|稍后|随后|接着|下一(?:条|个)|下条|一会儿?|这就|我(?:会|准备|打算|马上|待会儿?|等会儿?|等下|稍后|随后|接着|先|再|这就)).{{0,8}}{SEND}.{{0,16}}{ATTACHMENT}"
    ))
    .test(text)
        || re!(&format!(r"(?:^|[，。！？!?\s])我(?:先|再)?{SEND}(?:给你|你|过来)?(?:一|两|几)?(?:个|张|份|组|段)?{ATTACHMENT}(?:给你|过来)?")).test(text)
        || re!(
            r"\b(?:i(?:['’]ll| will| am going to|['’]m going to| am about to)|let me|next message(?: will)?)\s+(?:(?:send|share)\s+(?:you\s+)?(?:an?\s+|the\s+|this\s+|that\s+|my\s+)?(?:image|photo|picture|screenshot|file|attachment|document|pdf|video|audio)\b|(?:upload|attach|post)\b.{0,40}\b(?:image|photo|picture|screenshot|file|attachment|document|pdf|video|audio)\b)",
            "i"
        )
        .test(text)
}

/// Opens a batch with this message or adds it to the open one before this
/// returns. The result settles when the turn of the whole batch has run.
pub(super) fn schedule_batched_core_turn(
    input: &Rc<TurnContext>,
    message: &NormalizedBridgeMessage,
    command_text: &str,
    locale: Locale,
    on_wait: OnQueueWait,
) -> Promise<bool> {
    let (runtime, key) = (&input.runtime, message.conversation_key.as_str());
    let configured_window_ms = runtime.queue_policy.batch_window_ms;
    let announces_attachment = message.attachments.is_empty() && announces_upcoming_core_attachment(command_text);
    // Stamp each attachment with its carrier message: after a merge the batch's
    // messageId is the NEWEST member, but downloads may require the original
    // message for each file.
    let stamped = message.attachments.iter().map(|attachment| NormalizedAttachment {
        source_message_id: attachment.source_message_id.clone().or_else(|| Some(message.message_id.clone())),
        ..attachment.clone()
    });
    let batch = match runtime.pending_batches.get(key) {
        Some(batch) => {
            drop(batch.timer.take());
            if configured_window_ms == 0 {
                if !message.attachments.is_empty() {
                    batch.awaiting_attachment.set(false);
                } else if announces_attachment {
                    batch.awaiting_attachment.set(true);
                }
            }
            let mut members = batch.members.borrow_mut();
            members.push(message.clone());
            let mut merged = batch.normalized.borrow_mut();
            merged.history_input_merged = true;
            merged.message_id = message.message_id.clone();
            // Merge on the raw MEMBERS (body + attachments each), not on the
            // already-merged text — see merge_batched_texts.
            merged.text = merge_batched_texts(&members);
            let routing = members.iter().map(|member| member.asr_routing_text.as_deref().unwrap_or(&member.text));
            merged.asr_routing_text = Some(routing.collect::<Vec<_>>().join("\n"));
            merged.attachments.extend(stamped);
            drop((members, merged));
            batch.texts.borrow_mut().push(message.text.clone());
            drop(batch.on_wait.replace(on_wait));
            batch
        }
        None => {
            let batch = Rc::new(PendingBatch {
                normalized: RefCell::new(NormalizedBridgeMessage { attachments: stamped.collect(), ..message.clone() }),
                members: RefCell::new(vec![message.clone()]),
                texts: RefCell::new(vec![message.text.clone()]),
                awaiting_attachment: Cell::new(configured_window_ms == 0 && announces_attachment),
                on_wait: RefCell::new(on_wait),
                timer: RefCell::default(),
                waiting: RefCell::default(),
            });
            runtime.pending_batches.set(key, batch.clone());
            batch
        }
    };
    let window_ms = match (configured_window_ms, batch.awaiting_attachment.get()) {
        (0, true) => ANNOUNCED_ATTACHMENT_WINDOW_MS,
        (0, false) => ATTACHMENT_BURST_WINDOW_MS,
        (configured, _) => configured,
    };
    let settled = Deferred::new();
    batch.waiting.borrow_mut().push(settled.clone());
    let (input, key) = (input.clone(), key.to_owned());
    batch.timer.replace(Some(set_timeout(window_ms, move || spawn(flush_batched_core_turn(input, key, locale)))));
    settled.promise()
}

async fn flush_batched_core_turn(input: Rc<TurnContext>, conversation_key: String, locale: Locale) {
    let Some(batch) = input.runtime.pending_batches.take(&conversation_key) else { return };
    let result = run_batched_core_turn(&input, &batch, locale).await;
    settle_core_batch(&input.state_dir, &batch, result).await;
}

async fn run_batched_core_turn(input: &Rc<TurnContext>, batch: &PendingBatch, locale: Locale) -> Res<bool> {
    // The batch has left the map, so nothing joins it any more.
    let message = Rc::new(batch.normalized.borrow().clone());
    if input.channel.should_defer_new_input() {
        return Err(defer_core_queued_turn(input, &message).await);
    }
    preempt_active_core_turn_if_enabled(input, &message, &message.text, locale).await?;
    let on_wait = batch.on_wait.borrow().clone();
    enqueue_core_turn(input, &message, locale, Some(on_wait)).await
}

/// Atomically reserve queue order for a parked attachment batch. The enqueue
/// call happens synchronously before this function returns, so the caller can
/// immediately enqueue /q behind it without waiting for the batch turn itself.
pub(super) fn queue_pending_core_batch_now(input: &Rc<TurnContext>, conversation_key: &str, locale: Locale) -> bool {
    let Some(batch) = input.runtime.pending_batches.take(conversation_key) else { return false };
    drop(batch.timer.take());
    let message = Rc::new(batch.normalized.borrow().clone());
    let on_wait = batch.on_wait.borrow().clone();
    let turn = enqueue_core_turn(input, &message, locale, Some(on_wait));
    let state_dir = input.state_dir.clone();
    spawn(async move {
        let result = turn.await;
        settle_core_batch(&state_dir, &batch, result).await;
    });
    true
}

/// Answers everyone who waits for the batch.
async fn settle_core_batch(state_dir: &str, batch: &PendingBatch, result: Res<bool>) {
    let outcome = match &result {
        Ok(_) => "success",
        // No engine turn started: roll back every member's receipt so the
        // replacement worker replays them.
        Err(error) if error.is(RECEIPT_DEFERRED_ERROR) => "skipped",
        Err(_) => "error",
    };
    mark_merged_batch_members_terminal(state_dir, batch, outcome).await;
    let waiting = batch.waiting.take();
    // All waiters belong to ONE merged turn; rejecting them all would make the
    // service-level catch post N identical error replies. Reject only the newest
    // waiter (the merged turn replies to its message) and settle the rest silently.
    let silent = if outcome == "error" { waiting.len().saturating_sub(1) } else { 0 };
    for (index, waiter) in waiting.iter().enumerate() {
        waiter.settle(if index < silent { Ok(true) } else { result.clone() });
    }
}

/// The newest member owns the actual merged turn and gets its turn.completed
/// event there. Earlier inputs were consumed into that turn, so terminalize
/// them explicitly to keep startup recovery from calling them interrupted.
async fn mark_merged_batch_members_terminal(state_dir: &str, batch: &PendingBatch, outcome: &'static str) {
    let mut members = batch.members.borrow().clone();
    members.pop();
    let write = |member: NormalizedBridgeMessage| {
        let (state_dir, metadata) = (state_dir.to_owned(), obj! { "mergedInto": batch.normalized.borrow().message_id.as_str() });
        Promise::start(async move {
            append_turn_event(&state_dir, &member, TimelineEventType::CommandHandled, outcome, "batch-merged", metadata).await;
            Ok(())
        })
    };
    for written in members.into_iter().map(write).collect::<Vec<_>>() {
        let _ = written.await;
    }
}

/// Merge a burst's members into ONE prompt.
///
/// Merge bodies and append the attachment summaries once. App text stays free
/// of transport metadata, including when the user's own text discusses literal
/// context tags. Number only real text bodies.
pub(super) fn merge_batched_texts(members: &[NormalizedBridgeMessage]) -> String {
    let bodies: Vec<String> = members
        .iter()
        .map(|member| trim(strip_core_attachment_summary(&extract_core_message_body(&member.text), &member.attachments)).to_owned())
        .filter(|body| !body.is_empty())
        .collect();
    let merged_body = match &bodies[..] {
        [] | [_] => bodies.concat(),
        _ => bodies.iter().enumerate().map(|(index, body)| format!("#{}\n{body}", index + 1)).collect::<Vec<_>>().join("\n\n"),
    };
    let summary = core_attachment_summary(members.iter().flat_map(|member| &member.attachments));
    join_present([merged_body, summary], "\n\n")
}

/// Render attachment reference lines exactly as the message normalizer does, so
/// a merged burst carries ONE combined summary block instead of one per member
/// (and so the per-member block can be recognized and stripped).
fn core_attachment_summary<'a>(attachments: impl IntoIterator<Item = &'a NormalizedAttachment>) -> String {
    let line = |attachment: &NormalizedAttachment| {
        let name = attachment.file_name.as_ref().map_or_else(String::new, |name| format!(" {name}"));
        format!("[{}:{}{name}]", attachment.kind.as_str(), attachment.file_key)
    };
    attachments.into_iter().map(line).collect::<Vec<_>>().join("\n")
}

/// Remove a member's own trailing attachment-summary block from its body.
fn strip_core_attachment_summary<'a>(body: &'a str, attachments: &[NormalizedAttachment]) -> &'a str {
    let summary = core_attachment_summary(attachments);
    if summary.is_empty() { body } else { trim_end(body).strip_suffix(summary.as_str()).unwrap_or(body) }
}
