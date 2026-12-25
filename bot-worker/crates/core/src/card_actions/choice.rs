//! Choice cards: the first tap claims the card, turns it into a receipt and
//! starts a follow-up turn with the choice.
use std::cell::Cell;
use std::rc::Rc;

use tb_core_api::{ChoiceCard, RunController, ServiceRuntime};
use tb_engine_api::{EngineStreamEvent, Locale};
use tb_js::json::{ValueExt, stringify};
use tb_js::promise::spawn_quiet;
use tb_js::string::len16;
use tb_js::time::now_ms;
use tb_js::{JsError, Map, Promise, Res, Value, fs, obj};
use tb_locale::host_t;

use super::CardActionInput;
use super::answer::{OnAnswerPhase, receipt_anchor};
use super::common::{ActionEvent, object};
use super::turn::{CardTurn, RunningTurn, event_sink, report_exhausted_budget, user_facing};
use crate::run_card::{AnswerScope, FinishOptions, RunCard};
use tb_bus::bus::RunSlot;
use tb_cards::card_renderer::clean_card_text;
use tb_cards::managed_card::settle_then_update_managed_card;
use tb_cards::question_feedback::AsyncAnswerPhase;
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};
use tb_delivery::delivery::{UserInputRequest, deliver_core_response, deliver_core_user_input_request, reply_options};
use tb_delivery::engine_question::answer_active_turn;
use tb_delivery::redaction::redact_core_error_detail;
use tb_runtime::bridge_turn::{check_budget_availability, record_bridge_turn_usage, record_failed_turn_usage};
use tb_runtime::timeline_events::should_persist_engine_timeline_event;

const MAX_TRACKED_LARK_CHOICE_CARDS: usize = 512;

/// Marks the card as answered. `None`: an earlier tap already did.
pub(super) fn claim_core_choice_card(runtime: &ServiceRuntime, message_id: &str, selected_label: &str) -> Option<Rc<ChoiceCard>> {
    let cards = &runtime.choice_cards;
    let current = cards.get(message_id);
    if current.as_ref().is_some_and(|card| card.resolved.get()) {
        return None;
    }
    let known = current.as_deref();
    let claimed = Rc::new(ChoiceCard {
        message_id: message_id.to_owned(),
        answer_active_turn: known.and_then(|card| card.answer_active_turn.clone()),
        handle: known.and_then(|card| card.handle.clone()),
        original_card: known.and_then(|card| card.original_card.clone()),
        preserve_body: known.is_some_and(|card| card.preserve_body),
        resolved: Cell::new(true),
        created_at: known.map_or_else(now_ms, |card| card.created_at),
        selected_label: Some(selected_label.to_owned()).into(),
    });
    // The newest claim is the last one to be forgotten.
    cards.delete(message_id);
    cards.set(message_id, claimed.clone());
    while cards.len() > MAX_TRACKED_LARK_CHOICE_CARDS {
        let Some(oldest) = cards.first_key().filter(|key| !key.is_empty()) else { break };
        cards.delete(&oldest);
    }
    Some(claimed)
}

/// The green receipt that replaces a card after its tap.
pub(super) fn receipt_card(title: &str, body: String) -> Value {
    obj! {
        "schema": "2.0",
        "config": obj! { "update_multi": true, "summary": obj! { "content": title } },
        "header": obj! {
            "template": "green",
            "title": obj! { "tag": "plain_text", "content": format!("✅ {title}") },
        },
        "body": obj! {
            "direction": "vertical",
            "padding": "12px 12px 12px 12px",
            "elements": [obj! { "tag": "markdown", "content": body }],
        },
    }
}

fn is_choice(value: Option<&Value>) -> bool {
    value.is_some_and(|value| value.str_prop("cctb_lark") == Some("choice"))
}

fn disable_core_choice_callbacks(value: &mut Value) {
    let record = match value {
        Value::Array(entries) => return entries.iter_mut().for_each(disable_core_choice_callbacks),
        Value::Object(record) => record,
        _ => return,
    };
    let mut disabled = false;
    if is_choice(record.get("value")) {
        record.shift_remove("value");
        disabled = true;
    }
    if let Some(Value::Array(behaviors)) = record.get_mut("behaviors") {
        let before = behaviors.len();
        behaviors.retain(|behavior| behavior.str_prop("type") != Some("callback") || !is_choice(behavior.prop("value")));
        disabled |= behaviors.len() < before;
        if behaviors.is_empty() {
            record.shift_remove("behaviors");
        }
    }
    if disabled {
        record.insert("disabled".to_owned(), true.into());
    }
    record.values_mut().for_each(disable_core_choice_callbacks);
}

/// The card as it was, without its choice buttons and with the choice below.
fn render_preserved_core_choice_submitted_card(card: &ChoiceCard, label: &str, locale: Locale) -> Option<Value> {
    let mut preserved = card.original_card.clone().filter(|_| card.preserve_body)?;
    disable_core_choice_callbacks(&mut preserved);
    let Value::Object(root) = &mut preserved else { return None };
    let Some(Value::Array(elements)) = root.get_mut("body").and_then(|body| body.get_mut("elements")) else { return None };
    elements.push(obj! { "tag": "markdown", "content": host_t!(locale, "✅ 已选择：**{0}**。任务将继续，无需重复点击。", label) });
    let mut config = match root.get("config") {
        Some(Value::Object(config)) => config.clone(),
        _ => Map::new(),
    };
    config.insert("update_multi".to_owned(), true.into());
    root.insert("config".to_owned(), Value::Object(config));
    Some(preserved)
}

/// Shows the receipt in place of the tapped card, without making its callback
/// wait. Without a handle, or when the update fails, a read-only summary
/// replaces the card with the live buttons.
pub(super) fn settle_tapped_card(input: &CardActionInput, card: &ChoiceCard, submitted: Value, fallback_text: String, reply_in_thread: bool, locale: Locale) {
    let post_summary = {
        let (channel, chat_id, message_id, submitted) = (input.channel.clone(), input.event.chat_id.clone(), card.message_id.clone(), submitted.clone());
        async move {
            send_core_card_with_fallback(CardWithFallback {
                channel: &channel,
                chat_id: &chat_id,
                card: submitted.into(),
                fallback_text: &fallback_text,
                options: reply_options(Some(&message_id), reply_in_thread),
                locale,
            })
            .await?;
            let _ = channel.recall_message(&message_id).await;
            Ok(())
        }
    };
    match &card.handle {
        Some(handle) => settle_then_update_managed_card(&input.channel, handle, submitted.into(), Some(Box::new(move || Box::pin(post_summary)))),
        None => spawn_quiet(post_summary),
    }
}

/// `None` without a bridge or a state folder: then no turn can start.
pub(super) fn card_turn(input: &CardActionInput, conversation_key: &str, group: bool, reply_in_thread: bool, locale: Locale) -> Option<CardTurn> {
    Some(CardTurn {
        scope: input.scope(conversation_key, group)?,
        channel: input.channel.clone(),
        bridge: input.bridge.clone()?,
        runtime: input.runtime.clone(),
        reply_in_thread,
        locale,
        instance_name: input.instance_name.clone(),
        create_run_card: input.create_run_card.clone(),
    })
}

/// A button of a choice card.
pub(super) async fn handle_choice(
    input: &CardActionInput,
    value: &Map<String, Value>,
    conversation_key: &str,
    group: bool,
    locale: Locale,
    reply_in_thread: bool,
) -> Res<bool> {
    let Some(turn) = card_turn(input, conversation_key, group, reply_in_thread, locale) else { return Ok(false) };
    if !input.ensure_access(conversation_key, group, reply_in_thread, "choice").await? {
        return Ok(true);
    }
    let label = value.get("label").and_then(Value::as_str).unwrap_or("choice");
    let Some(card) = claim_core_choice_card(&input.runtime, &input.event.message_id, label) else {
        // The first tap already claimed this card. A repeated tap is
        // acknowledged but must not enqueue a second engine turn.
        return Ok(true);
    };
    let choice_value = match value.get("value") {
        Some(Value::String(text)) => text.clone(),
        None | Some(Value::Null) => stringify(label),
        Some(value) => stringify(value),
    };
    let text = [
        "<lark_card_action>".to_owned(),
        format!("message_id: {}", input.event.message_id),
        format!("operator_id: {}", input.event.operator_id),
        format!("choice_label: {label}"),
        format!("choice_value: {choice_value}"),
        "</lark_card_action>".to_owned(),
        String::new(),
        host_t!(locale, "用户点击了飞书卡片按钮：{0}", label),
        format!("value: {choice_value}"),
    ]
    .join("\n");
    turn.scope.input_received("choice", obj! { "choiceLabel": label }).await;
    let metadata = object(obj! { "choiceLabel": label });
    turn.scope.engine_event(ActionEvent { action: "choice", outcome: Some("received"), detail: Some("choice_button".to_owned()), metadata }).await;
    let submitted = render_preserved_core_choice_submitted_card(&card, label, locale)
        .unwrap_or_else(|| receipt_card(&host_t!(locale, "已收到选择"), host_t!(locale, "✅ 已选择：**{0}**\n\n任务将按此选择继续，无需重复点击。", label)));
    let receipt = || settle_tapped_card(input, &card, submitted, host_t!(locale, "已收到选择：{0}。任务将按此选择继续。", label), reply_in_thread, locale);

    // Native asynchronous questions can leave the originating turn waiting.
    // Deliver its answer into that same turn instead of deadlocking behind it.
    // Anchor to the Hub-recorded submission action receipt (not the question
    // card's initial presentation time) so continuations stay ordered at answer
    // time even across intervening steers or delayed card publishes.
    if let Some(answer) = &card.answer_active_turn {
        // The answer is on its way before the receipt shows it.
        let answered = Promise::start(answer(text.clone(), receipt_anchor(input.event.receipt_id.as_deref())));
        receipt();
        if answered.await? {
            return Ok(true);
        }
    } else {
        receipt();
    }
    turn.enqueue("choice", move |turn| Box::pin(run_core_card_choice(turn, text, None)));
    Ok(true)
}

/// What the end of a turn needs, however far the turn got.
#[derive(Default)]
pub(super) struct Progress {
    pub run_card: Option<RunCard>,
    /// The answer, once the engine has given one.
    pub generated: Option<String>,
    /// Released only if a newer run (e.g. a /goal watcher started while this
    /// turn was finishing) hasn't already replaced it.
    pub slot: Option<RunSlot>,
}

/// One turn with a choice or an answer as its input.
pub(super) async fn run_core_card_choice(turn: CardTurn, text: String, on_phase: Option<OnAnswerPhase>) {
    let controller = RunController::default();
    let mut progress = Progress::default();
    let report = |phase| {
        if let Some(on_phase) = &on_phase {
            on_phase(phase);
        }
    };
    let Err(error) = choice_turn(&turn, text, &controller, &mut progress, &report).await else { return };
    let (scope, locale) = (&turn.scope, turn.locale);
    let aborted = || controller.signal().is_aborted();
    // Only an engine failure carries usage; it happens before the completed
    // turn's usage is recorded.
    record_failed_turn_usage(&scope.state_dir, &error, None).await;
    let error_text = user_facing(&error, locale);
    if let Some(card) = &progress.run_card {
        if aborted() {
            let _ = card.interrupt(None).await;
        } else if let Some(generated) = &progress.generated {
            let _ = card.fail_delivery(&clean_card_text(generated, locale), &error_text).await;
        } else {
            let _ = card.fail(&error_text).await;
        }
    }
    report(if aborted() { AsyncAnswerPhase::Interrupted } else { AsyncAnswerPhase::Failed });
    let detail = Some(redact_core_error_detail(&error));
    scope.turn_completed(ActionEvent { action: "choice", outcome: Some("error"), detail, metadata: Map::new() }).await;
    if progress.run_card.is_none() {
        let _ = turn.send(error_text).await;
    }
}

async fn choice_turn(turn: &CardTurn, text: String, controller: &RunController, progress: &mut Progress, report: &dyn Fn(AsyncAnswerPhase)) -> Res {
    let state_dir = &turn.scope.state_dir;
    let settings = turn.settings().await?;
    // Enforce the spend budget before running the engine (parity with the
    // message-turn and bus entry points).
    let budget_usd = settings.config.budget_usd;
    if let Some(exhausted) = check_budget_availability(state_dir, budget_usd, turn.locale).await? {
        report(AsyncAnswerPhase::Blocked);
        report_exhausted_budget(turn, "choice", exhausted.message, Map::new()).await;
        return Ok(());
    }
    fs::mkdir_all(turn.output_dir(), None).await?;
    progress.slot = Some(turn.claim(controller));
    report(AsyncAnswerPhase::Processing);
    let running = turn.clone().start("choice", Map::new(), controller, settings).await?;
    progress.run_card = running.run_card.clone();
    controller.signal().throw_if_aborted()?;

    let handler = running.clone();
    let on_engine_event = event_sink(move |event| handle_engine_event(handler.clone(), event));
    let result = turn.bridge.handle_authorized_message(running.input(text, Vec::new(), on_engine_event)).await?.response;
    record_bridge_turn_usage(state_dir, result.usage.as_ref(), budget_usd).await?;
    let generated = final_text(&running, &result.text, result.segment).await?;
    progress.generated = Some(generated.clone());
    // Keep the run visibly delivering until files and other post-turn output
    // are confirmed. The same card owns the final text; do not post it twice.
    let card_text = clean_card_text(&generated, turn.locale);
    let shown = match &running.run_card {
        Some(card) => card.begin_delivery(&card_text).await?.shown,
        None => false,
    };
    let delivery = deliver_core_response(running.delivery(Some(turn.scope.reply_to.clone()), generated, !shown)).await?;
    if !delivery.ok {
        return Err(JsError::new("answer follow-up delivery remained unconfirmed"));
    }
    if let Some(card) = &running.run_card {
        if running.is_aborted() {
            card.interrupt(None).await?;
        } else {
            card.finish(&card_text, FinishOptions::default()).await?;
        }
    }
    report(if running.is_aborted() { AsyncAnswerPhase::Interrupted } else { AsyncAnswerPhase::Finished });
    let metadata = object(obj! { "responseChars": len16(&result.text) });
    turn.scope.turn_completed(ActionEvent { action: "choice", outcome: Some("success"), detail: None, metadata }).await;
    Ok(())
}

/// The answer of the turn without what the run card already showed of it.
pub(super) async fn final_text(running: &RunningTurn, text: &str, segment: bool) -> Res<String> {
    let Some(card) = &running.run_card else { return Ok(text.to_owned()) };
    card.settle_pending_splits().await?;
    Ok(card.resolve_final_text(text, segment.then_some(AnswerScope::Segment)))
}

async fn handle_engine_event(running: RunningTurn, event: EngineStreamEvent) -> Res {
    if let EngineStreamEvent::Scoped(_) = &event {
        return running.apply_scoped(&event).await;
    }
    if should_persist_engine_timeline_event(&event) {
        running.persist(&event).await;
    }
    match event {
        EngineStreamEvent::UserInputRequest { tool_input, request_id, session_id, .. } => {
            let (turn, is_current_turn) = (&running.turn, running.is_current_turn());
            deliver_core_user_input_request(UserInputRequest {
                channel: turn.channel.clone(),
                runtime: turn.runtime.clone(),
                chat_id: turn.scope.chat_id.clone(),
                tool_input,
                request_id,
                session_id,
                abort_signal: Some(running.controller.signal()),
                answer_active_turn: answer_active_turn(&turn.bridge, &turn.scope.conversation_key, is_current_turn.clone(), running.own_split()),
                is_current_turn: Some(is_current_turn),
                conversation_key: Some(turn.scope.conversation_key.clone()),
                group: Some(turn.scope.group),
                reply_to: Some(turn.scope.reply_to.clone()),
                reply_in_thread: turn.reply_in_thread,
                locale: turn.locale,
            })
            .await
        }
        EngineStreamEvent::TaskNotification(task) => {
            if task.settles_current_turn == Some(true) || task.suppress_user_delivery == Some(true) {
                running.finish_scoped(&task).await;
            } else {
                running.deliver_background(&task).await;
            }
            Ok(())
        }
        event => match &running.run_card {
            Some(card) => card.apply(event).await,
            None => Ok(()),
        },
    }
}
