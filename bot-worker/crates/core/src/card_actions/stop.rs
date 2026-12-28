//! How the work of a conversation is stopped.
use std::rc::Rc;

use futures_util::future::join_all;
use tb_core_api::{ActiveRun, Bridge, Channel, PendingBatch, SendInput, SendOptions, ServiceRuntime};
use tb_engine_api::{Locale, StopBackground};
use tb_engine_kit::turn_cancellation::app_user_stop_reason;
use tb_js::string::join_present;
use tb_js::{Map, Promise, Res, Value, obj};
use tb_locale::core_locale::render_core_stop_result;
use tb_locale::host_t;
use tb_media::message_normalizer::stable_core_numeric_id;
use tb_state::timeline_log::TimelineEventType;

use super::CardActionInput;
use super::common::{ActionEvent, object};
use tb_cards::card_renderer::render_core_queue_cancelled_card;
use tb_cards::managed_card::settle_then_update_managed_card;
use tb_cards::timeline::{CoreTimelineInput, append_core_timeline_event};

/// Cancel a conversation's PENDING attachment batch (the quiet window that
/// coalesces a multi-image send plus its caption, or waits for an explicitly
/// announced follow-up attachment, before creating one turn).
///
/// A burst parked in its window is invisible to every stop control: /stop and
/// the card's stop button used to report "nothing running" and then the burst
/// fired a moment later anyway. Dropping it here resolves its waiters (their
/// promises are the ones the message handler returns — leaving them pending
/// would hang the caller) and returns the dropped batch so the caller can report
/// it and terminalize its members' timeline entries.
pub fn drop_pending_core_attachment_burst(runtime: &ServiceRuntime, conversation_key: &str) -> Option<Rc<PendingBatch>> {
    let batch = runtime.pending_batches.get(conversation_key)?;
    let timer = batch.timer.borrow_mut().take();
    drop(timer);
    runtime.pending_batches.delete(conversation_key);
    // Resolve (never reject): a rejected waiter would surface as a service-level
    // error reply for a burst the user themselves cancelled.
    let waiting = batch.waiting.borrow().clone();
    for waiter in waiting {
        waiter.resolve(true);
    }
    Some(batch)
}

pub fn render_core_dropped_burst_notice(count: usize, locale: Locale) -> String {
    host_t!(locale, "已同时取消 {0} 条尚未合并成任务的待发送消息。", count)
}

/// Result of `stopBackgroundWork` as the callers use it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackgroundStop {
    pub stopped: bool,
    pub summary: Option<String>,
}

pub struct AbortedConversation {
    pub active: Option<Rc<ActiveRun>>,
    pub cancelled_questions: usize,
    /// Already running; `None` when a foreground run owns the stop.
    pub background_stop: Option<Promise<BackgroundStop>>,
}

/// Calls the abort handler of a pending request, which may already be gone.
fn cancel(pending: &tb_core_api::PendingApproval) {
    let handler = pending.abort_handler.borrow().clone();
    if let Some(handler) = handler {
        handler();
    }
}

/// Interrupts current work, its outstanding questions and post-turn background
/// work while retaining pending inputs. Shared by /stop and /restart.
pub fn abort_core_conversation(runtime: &ServiceRuntime, conversation_key: &str, bridge: Option<&Bridge>, locale: Option<Locale>) -> AbortedConversation {
    let active = runtime.active_runs.get(conversation_key);
    let concurrent = runtime.concurrent_runs.get(conversation_key).unwrap_or_default();
    let has_foreground_run = active.is_some() || !concurrent.is_empty();
    // Let a goal route stop to its live ordinary turns before they are aborted;
    // otherwise it mistakes this same stop request for a second goal-level stop.
    for run in active.iter().chain(&concurrent) {
        run.abort_controller.abort_with(app_user_stop_reason());
    }
    // A goal's own question closes with the goal's signal. When this stop was
    // routed to an attached ordinary turn, the surviving pursuit keeps it.
    let surviving_goal =
        active.as_ref().map(|active| &active.abort_controller).filter(|goal| goal.is_goal() && !goal.signal().is_aborted()).map(|goal| goal.signal());
    let mut cancelled_questions = runtime.pending_approvals.values();
    cancelled_questions.retain(|pending| {
        let of_goal = || surviving_goal.as_ref().is_some_and(|goal| pending.abort_signal.as_ref().is_some_and(|signal| signal.same(goal)));
        pending.async_question.is_some() && pending.conversation_key.as_deref() == Some(conversation_key) && !of_goal()
    });
    cancelled_questions.iter().for_each(|pending| cancel(pending));
    // When an active foreground turn (or surviving goal) already owns this stop,
    // its abort handler manages cancellation cleanly (preserving session/cancel
    // grace for ordinary ACP turns while still stopping active swarms). Only stop
    // post-turn background work here when no foreground run owns the stop.
    let background_stop = bridge.filter(|_| !has_foreground_run && surviving_goal.is_none()).map(|bridge| {
        let (bridge, runtime, key) = (bridge.clone(), runtime.clone(), conversation_key.to_owned());
        let options = StopBackground { locale: locale.map(|locale| if locale == Locale::Zh { Locale::Zh } else { Locale::En }), scope: Some("conversation") };
        Promise::start(async move {
            let background = bridge.stop_background_work(stable_core_numeric_id(&key), &key, options).await.unwrap_or_default();
            if background.stopped {
                for pending in runtime.pending_approvals.values() {
                    if pending.conversation_key.as_deref() == Some(key.as_str()) && !pending.cancelled.get() {
                        cancel(&pending);
                    }
                }
            }
            Ok(BackgroundStop { stopped: background.stopped, summary: background.summary })
        })
    });
    AbortedConversation { active, cancelled_questions: cancelled_questions.len(), background_stop }
}

#[derive(Default)]
pub struct StopResult {
    pub active: Option<Rc<ActiveRun>>,
    pub dropped_burst: Option<Rc<PendingBatch>>,
    pub cancelled_questions: usize,
    pub background_stopped: bool,
    pub background_summary: Option<String>,
}

/// Shared by /stop, the run card and the App's composer stop control. Call only
/// after the surface has authorized it. Queued turns are intentionally kept.
pub async fn stop_core_conversation(
    runtime: &ServiceRuntime,
    conversation_key: &str,
    state_dir: Option<&str>,
    bridge: Option<&Bridge>,
    locale: Option<Locale>,
) -> StopResult {
    let AbortedConversation { active, cancelled_questions, background_stop } = abort_core_conversation(runtime, conversation_key, bridge, locale);
    let background = match background_stop {
        Some(stop) => stop.await.unwrap_or_default(),
        None => BackgroundStop::default(),
    };
    let dropped_burst = drop_pending_core_attachment_burst(runtime, conversation_key);
    if let (Some(burst), Some(state_dir)) = (&dropped_burst, state_dir) {
        let members = burst.members.borrow().clone();
        join_all(members.iter().map(|member| {
            let input = CoreTimelineInput { outcome: Some("noop".to_owned()), detail: Some("batch-cancelled".to_owned()), metadata: Map::new() };
            append_core_timeline_event(state_dir, member, TimelineEventType::CommandHandled, input)
        }))
        .await;
    }
    StopResult { active, dropped_burst, cancelled_questions, background_stopped: background.stopped, background_summary: background.summary }
}

/// A goal control must never fall back to a room stop. A pursuit may already
/// have an attached ordinary turn whose first card has not reached the Hub.
pub fn stop_core_goal(runtime: &ServiceRuntime, conversation_key: &str, run_id: &str) -> bool {
    let Some(active) = runtime.active_runs.get(conversation_key) else { return false };
    let controller = &active.abort_controller;
    if controller.signal().is_aborted() || !active.matches_goal.borrow().as_ref().is_some_and(|matches| matches(run_id)) {
        return false;
    }
    if controller.is_goal() {
        controller.abort_goal();
    } else {
        // Engines with a native /goal run it inside an ordinary engine turn.
        controller.abort_with(app_user_stop_reason());
    }
    true
}

/// Stops only the run executing one queued input, never another turn of the
/// same conversation that may have started after it. Returns whether something
/// was stopped.
pub fn stop_core_run_for_message(runtime: &ServiceRuntime, conversation_key: &str, message_id: &str) -> bool {
    // The Hub may have handed this input to a worker that is still finishing
    // other work. Cancel only this queued task; its existing on_skipped path
    // publishes the receipt once the queue advances.
    let queued = runtime.chat_queue.cancel(conversation_key, message_id);
    let mut runs: Vec<Rc<ActiveRun>> = runtime.active_runs.get(conversation_key).into_iter().collect();
    runs.extend(runtime.concurrent_runs.get(conversation_key).unwrap_or_default());
    runs.retain(|run| run.source_message_id.borrow().as_deref() == Some(message_id) && !run.abort_controller.signal().is_aborted());
    for run in &runs {
        run.abort_controller.abort_with(app_user_stop_reason());
    }
    // Asynchronous questions bound to this run's signal close with it.
    if !runs.is_empty() {
        for pending in runtime.pending_approvals.values() {
            let aborted = pending.abort_signal.as_ref().is_some_and(|signal| signal.is_aborted());
            if pending.async_question.is_some() && pending.conversation_key.as_deref() == Some(conversation_key) && aborted {
                cancel(&pending);
            }
        }
    }
    queued || !runs.is_empty()
}

pub fn render_core_conversation_stop(result: &StopResult, locale: Locale, related_stopped: bool) -> Option<String> {
    let has_run_card = result.active.as_ref().is_some_and(|active| active.has_run_card.get());
    let summary = result.background_summary.as_deref().filter(|summary| !summary.is_empty());
    let dropped = result.dropped_burst.as_ref().map(|burst| render_core_dropped_burst_notice(burst.members.borrow().len(), locale));
    let notice = [summary.filter(|_| !has_run_card), dropped.as_deref()].into_iter().flatten().collect::<Vec<_>>().join("\n");
    // A live run card supplies its own acknowledgment. A dropped burst has no card.
    if has_run_card {
        return Some(notice).filter(|notice| !notice.is_empty());
    }
    if summary.is_some() {
        return Some(notice);
    }
    let stopped = result.active.is_some() || result.dropped_burst.is_some() || result.cancelled_questions > 0 || result.background_stopped || related_stopped;
    let text = render_core_stop_result(stopped, locale);
    Some(join_present([text, notice], "\n"))
}

/// When a queue card cannot be updated in place: a fresh notice instead of the
/// now useless card with its button.
async fn post_cancelled(channel: Channel, chat_id: String, text: String, reply_in_thread: bool, card: Option<String>) -> Res {
    channel.send(&chat_id, SendInput::Text(text), SendOptions { reply_to: None, reply_in_thread }).await?;
    if let Some(card) = card.filter(|id| !id.is_empty()) {
        // Best-effort: if recall fails, the notice above still confirms it.
        let _ = channel.recall_message(&card).await;
    }
    Ok(())
}

/// The stop button of a run card or of a queue card.
pub(super) async fn handle_stop(
    input: &CardActionInput,
    value: &Map<String, Value>,
    conversation_key: &str,
    group: bool,
    locale: Locale,
    reply_in_thread: bool,
) -> Res<bool> {
    if !input.ensure_access(conversation_key, group, reply_in_thread, "stop").await? {
        return Ok(true);
    }
    let task_id = value.get("taskId").and_then(Value::as_str);
    // Receipt record, BEFORE acting: a stop tap used to leave no trace in the
    // timeline, so there was no way to tell "callback never reached us" from "we
    // received it and failed". One entry per arrival makes that question
    // answerable.
    if let Some(scope) = input.scope(conversation_key, group) {
        let metadata = object(obj! { "taskId" ?: task_id });
        scope.engine_event(ActionEvent { action: "stop", outcome: Some("received"), detail: Some("stop_button".to_owned()), metadata }).await;
    }
    let runtime = &input.runtime;
    // A queue card carries the id of its own still-queued task. If that task is
    // still pending, cancel just it (the user can still /stop the running one).
    if let Some(task_id) = task_id.filter(|id| !id.is_empty()) {
        if runtime.cancelled_queue_task_ids.borrow().contains(task_id) {
            // Already cancelled (e.g. a double-tap before the card re-rendered).
            // Treat as a no-op — never fall through to abort the active run.
            return Ok(true);
        }
        if runtime.chat_queue.cancel(conversation_key, task_id) {
            // Claim the task so the eventual queue skip stays silent (no
            // duplicate notice), and forget its card so no wait/skip path
            // re-renders it.
            runtime.cancelled_queue_task_ids.borrow_mut().insert(task_id.to_owned());
            let card = runtime.queue_cards.take(task_id);
            if let Some(on_cancelled) = card.as_ref().and_then(|card| card.on_cancelled.clone()) {
                on_cancelled();
                return Ok(true);
            }
            let (handle, message_id) = card.map_or((None, None), |card| (card.handle, Some(card.message_id)));
            let fallback =
                post_cancelled(input.channel.clone(), input.event.chat_id.clone(), host_t!(locale, "已取消此排队任务。"), reply_in_thread, message_id);
            // Preferred: flip the queue card to "已取消" IN PLACE — no recall, no
            // extra notice, and without making this callback wait.
            if let Some(handle) = handle {
                let card = render_core_queue_cancelled_card(locale, Some((task_id, conversation_key)));
                settle_then_update_managed_card(&input.channel, &handle, card.into(), Some(Box::new(move || Box::pin(fallback))));
                return Ok(true);
            }
            fallback.await?;
            return Ok(true);
        }
        // A stop tap carrying a taskId comes from a QUEUE card. Its task is no
        // longer pending (it already started or finished), so the card is stale —
        // never fall through to abort whatever run is active NOW.
        input.reply(host_t!(locale, "该任务已不在队列中。"), reply_in_thread).await?;
        return Ok(true);
    }
    let stopped = stop_core_conversation(runtime, conversation_key, input.state_dir.as_deref(), input.bridge.as_ref(), Some(locale)).await;
    if let Some(text) = render_core_conversation_stop(&stopped, locale, false).filter(|text| !text.is_empty()) {
        input.reply(text, reply_in_thread).await?;
    }
    Ok(true)
}
