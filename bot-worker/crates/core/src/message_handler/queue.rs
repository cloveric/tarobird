//! A message's place in the queue of its conversation: how it gets it, the
//! "queued" card while it waits, `/q`, and the opt-in preemption.
use std::rc::Rc;

use tb_core_api::{QueueCard, SendInput};
use tb_delivery::delivery::reply_to_message;
use tb_engine_api::Locale;
use tb_js::string::{trim, trim_start};
use tb_js::{Promise, Res, Value, obj, re};
use tb_locale::core_locale::{render_core_conversation_queue_wait, render_core_queued_task_skipped};
use tb_media::chat_queue::{ChatQueueWaitEvent, EnqueueOptions, OnQueueWait};
use tb_media::message_normalizer::NormalizedBridgeMessage;
use tb_protocol::slash_command_registry::is_taro_cub_core_slash_command;
use tb_state::timeline_log::TimelineEventType;

use crate::shared_turn::{
    append_turn_event, defer_core_queued_turn, denied_core_access_reply, settle_lingering_core_queue_card, update_core_queue_card_in_place,
};
use crate::turn::{TurnContext, run_normalized_core_message};
use tb_cards::card_renderer::{QueueLifecycle, QueueWaitCardInput, render_core_queue_lifecycle_card, render_core_queue_wait_card};
use tb_cards::managed_card::send_managed_card;
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};
use tb_delivery::redaction::redact_core_error_detail;

const WAIT_NOTICE_AFTER_MS: u64 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QueueEscape {
    /// `/q` without a message.
    Bare,
    Payload,
}

pub(super) fn parse_core_queue_escape(command_text: &str) -> Option<QueueEscape> {
    let found = re!(r"^\/(?:q|queue)(?:\s+([\s\S]+))?$", "i").exec(trim(command_text))?;
    Some(if trim(found.at(1)).is_empty() { QueueEscape::Bare } else { QueueEscape::Payload })
}

/// Strips a leading `/q` or `/queue` (with an optional `@botname`) and leaves
/// the rest verbatim, so that the engine sees clean text. The prefix is cut off
/// the message itself: the command text of a mention (`/q@bot …`) is no longer a
/// part of the raw text.
pub(super) fn strip_core_queue_prefix(text: &str) -> String {
    let body = trim_start(text);
    let prefix = re!(r"^(\s*\/(?:q|queue)(?:@[\w.-]+)?)(?:[ \t]+|(?=\n)|$)", "i").exec(body).map_or(0, |found| found.end());
    [&text[..text.len() - body.len()], &body[prefix..]].concat()
}

pub(super) fn is_slash_command(text: &str) -> bool {
    is_taro_cub_core_slash_command(Some(text))
}

/// Takes the message's place in the queue before this returns, or starts its
/// turn at once when the message already owns the running slot.
pub(super) fn enqueue_core_turn(input: &Rc<TurnContext>, message: &Rc<NormalizedBridgeMessage>, locale: Locale, on_wait: Option<OnQueueWait>) -> Promise<bool> {
    let TurnContext { channel, runtime, .. } = &**input;
    if channel.owns_message_queue_slot(&message.chat_id, &message.message_id) {
        channel.release_message_admission();
        return Promise::start(run_queued_core_turn(input.clone(), message.clone()));
    }
    let already_busy = runtime.chat_queue.is_busy(&message.conversation_key);
    let options = EnqueueOptions {
        task_id: Some(message.message_id.clone()),
        on_skipped: Some({
            let (input, message) = (input.clone(), message.clone());
            Box::new(move || Box::pin(skip_queued_core_turn(input, message, locale)))
        }),
        wait_notify_after_ms: Some(WAIT_NOTICE_AFTER_MS),
        on_wait: on_wait.map(|on_wait| {
            let channel = channel.clone();
            let on_wait: OnQueueWait = Rc::new(move |event| if channel.should_defer_new_input() { Box::pin(async { Ok(()) }) } else { on_wait(event) });
            on_wait
        }),
    };
    let job = {
        let (input, message) = (input.clone(), message.clone());
        move || run_queued_core_turn(input, message)
    };
    let pending = runtime.chat_queue.enqueue(&message.conversation_key, job, options);
    channel.release_message_admission();
    if already_busy {
        channel.mark_turn_config_ready();
    }
    // A skipped task has its own handler above, so there is always a result.
    Promise::start(async move { Ok(pending.await?.unwrap_or(true)) })
}

async fn run_queued_core_turn(input: Rc<TurnContext>, message: Rc<NormalizedBridgeMessage>) -> Res<bool> {
    if input.channel.should_defer_new_input() {
        return Err(defer_core_queued_turn(&input, &message).await);
    }
    run_turn(&input, &message).await
}

/// The second half, unless a test wants to see which messages get here.
async fn run_turn(input: &TurnContext, message: &NormalizedBridgeMessage) -> Res<bool> {
    #[cfg(test)]
    if let Some(turn) = super::testing::injected_turn() {
        return turn(input.clone(), message.clone()).await;
    }
    run_normalized_core_message(input, message).await
}

async fn skip_queued_core_turn(input: Rc<TurnContext>, message: Rc<NormalizedBridgeMessage>, locale: Locale) -> Res<bool> {
    let TurnContext { channel, runtime, state_dir, .. } = &*input;
    let skipped = |detail| append_turn_event(state_dir, &message, TimelineEventType::TurnCompleted, "skipped", detail, obj! { "phase": "queue" });
    // A task the user cancelled from its card was already acknowledged (card
    // updated to "cancelled") by the stop handler — stay silent here so the
    // skip doesn't post a duplicate notice.
    let cancelled = runtime.cancelled_queue_task_ids.borrow_mut().remove(&message.message_id);
    if cancelled {
        runtime.queue_cards.delete(&message.message_id);
        channel.record_turn_outcome(obj! { "outcome": "cancelled" });
        skipped("queued turn cancelled by user").await;
        return Ok(true);
    }
    channel.record_turn_outcome(obj! { "outcome": "cancelled" });
    skipped("queued turn skipped").await;
    // A skipped turn must not leave its "queued" card spinning forever.
    let text = render_core_queued_task_skipped(locale);
    if let Some(queued) = runtime.queue_cards.take(&message.message_id) {
        let card = render_core_queue_lifecycle_card(Some(&message.message_id), &message.conversation_key, QueueLifecycle::Skipped, &text);
        if update_core_queue_card_in_place(channel, &queued, card).await {
            return Ok(true);
        }
    }
    channel.send(&message.chat_id, SendInput::Text(text), reply_to_message(&message)).await?;
    Ok(true)
}

/// Shows the "queued" card of this message each time the queue reports that it
/// still waits.
pub(super) fn show_conversation_queue_wait(input: &Rc<TurnContext>, message: &Rc<NormalizedBridgeMessage>, locale: Locale) -> OnQueueWait {
    let (input, message) = (input.clone(), message.clone());
    Rc::new(move |event| {
        let (input, message) = (input.clone(), message.clone());
        Box::pin(async move {
            handle_conversation_queue_wait(&input, &message, &event, locale).await;
            Ok(())
        })
    })
}

fn task_still_pending(input: &TurnContext, message: &NormalizedBridgeMessage) -> bool {
    input.runtime.chat_queue.is_pending(&message.conversation_key, &message.message_id)
}

async fn handle_conversation_queue_wait(input: &TurnContext, message: &NormalizedBridgeMessage, event: &ChatQueueWaitEvent, locale: Locale) {
    // If the user already cancelled this queued task from its card, do not
    // re-render a "queued" wait card. The cancel tap terminalizes the card to
    // "cancelled"; a wait notification that fires just after (in-flight) would
    // otherwise overwrite it back to "queued" — the reported flicker-then-revert.
    let cancelled = input.runtime.cancelled_queue_task_ids.borrow().contains(&message.message_id);
    if cancelled || !task_still_pending(input, message) {
        return;
    }
    let metadata = obj! { "waitedMs": event.waited_ms, "reason": ChatQueueWaitEvent::REASON };
    append_turn_event(&input.state_dir, message, TimelineEventType::EngineLockWaiting, "", "waiting for Lark conversation queue", metadata).await;
    if let Err(error) = show_core_queue_card(input, message, locale).await {
        let metadata = obj! { "eventType": "engine.lock.waiting", "phase": "queue" };
        let detail = redact_core_error_detail(&error);
        append_turn_event(&input.state_dir, message, TimelineEventType::EngineEventDeliveryFailed, "error", &detail, metadata).await;
    }
}

async fn show_core_queue_card(input: &TurnContext, message: &NormalizedBridgeMessage, locale: Locale) -> Res {
    let TurnContext { channel, runtime, .. } = input;
    let card = || -> Value {
        render_core_queue_wait_card(&QueueWaitCardInput {
            conversation_key: &message.conversation_key,
            bridge_chat_type: Some(message.bridge_chat_type),
            task_id: Some(&message.message_id),
            reply_in_thread: message.in_thread(),
            locale,
        })
    };
    // Reuse a single card across repeated wait notifications, and remember it
    // so the run card can take it over (queued → running → done) instead of
    // leaving a stale "queued" card behind once the task starts.
    if let Some(existing) = runtime.queue_cards.get(&message.message_id) {
        if update_core_queue_card_in_place(channel, &existing, card()).await {
            if !task_still_pending(input, message) {
                runtime.queue_cards.delete(&message.message_id);
                settle_lingering_core_queue_card(channel, &existing).await;
            }
            return Ok(());
        }
        // In-place refresh failed and a fresh card replaces it below: recall the
        // stale card so its live Cancel/Wait buttons can't linger and mislead.
        runtime.queue_cards.delete(&message.message_id);
        let _ = channel.recall_message(&existing.message_id).await;
    }
    // Prefer a managed card so the cancel tap can flip it to "已取消" IN PLACE.
    // Fall back to a normal inline card when it cannot be sent.
    let queued = match send_managed_card(channel, &message.chat_id, card().into(), reply_to_message(message)).await? {
        Some(managed) => QueueCard { message_id: managed.message_id().to_owned(), handle: Some(managed), on_cancelled: None },
        None => {
            let sent = send_core_card_with_fallback(CardWithFallback {
                channel,
                chat_id: &message.chat_id,
                card: card().into(),
                fallback_text: &render_core_conversation_queue_wait(locale),
                options: reply_to_message(message),
                locale,
            })
            .await?;
            if sent.fallback {
                return Ok(());
            }
            QueueCard { message_id: sent.message_id, handle: None, on_cancelled: None }
        }
    };
    // The task may have started while its card was on the way.
    if task_still_pending(input, message) {
        runtime.queue_cards.set(message.message_id.as_str(), queued);
    } else {
        settle_lingering_core_queue_card(channel, &queued).await;
    }
    Ok(())
}

pub(super) async fn preempt_active_core_turn_if_enabled(input: &TurnContext, message: &NormalizedBridgeMessage, command_text: &str, locale: Locale) -> Res {
    let (runtime, key) = (&input.runtime, message.conversation_key.as_str());
    let queue = &runtime.chat_queue;
    if !runtime.queue_policy.preempt || is_slash_command(command_text) || queue.paused_until(key).is_some() {
        return Ok(());
    }
    let active = runtime.active_runs.get(key);
    if active.is_none() && queue.pending_count(key) == 0 {
        return Ok(()); // nothing to preempt or clear — skip the access round-trip
    }
    let pending_before_authorization = queue.pending_task_snapshot(key);
    // Authorization BEFORE the abort: preempting used to run pre-access, so in
    // preempt mode an unauthorized group member's message could kill an
    // authorized user's active turn. On deny, do nothing here — the queued path
    // renders the denial reply exactly as it does today.
    if denied_core_access_reply(&input.bridge, message, locale).await?.is_some() || queue.paused_until(key).is_some() {
        return Ok(());
    }
    if let Some(active) = active {
        if active.goal_watch.get() {
            // A pursued /goal survives ordinary traffic even under an explicit preempt
            // policy (only /stop and /goal clear end it): replace just the concurrently
            // running ordinary turn, if one is attached — never the pursuit itself.
            if let Some(turn) = active.abort_controller.live_concurrent_turn() {
                turn.abort_controller.abort();
            }
        } else {
            active.abort_controller.abort();
        }
    }
    // Later /q admissions were never part of this preemption request.
    for id in pending_before_authorization {
        queue.cancel(key, &id);
    }
    Ok(())
}
