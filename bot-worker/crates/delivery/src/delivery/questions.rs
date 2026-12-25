//! Question forms and choice cards that an answer or an engine event shows.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_cards::async_user_input::normalize_async_user_input;
use tb_cards::managed_card::send_managed_card;
use tb_core_api::{AnswerActiveTurn, ApprovalInput, AsyncQuestion, Card, Channel, ChoiceCard, ManagedCard, SendOptions, ServiceRuntime, SharedMap};
use tb_engine_api::{ApprovalRequest, Engine, Locale};
use tb_js::time::now_ms;
use tb_js::{AbortSignal, Deferred, Promise, Res, Value, spawn};

use crate::approval_hook::request_core_approval;
use crate::card_delivery::{CardWithFallback, send_core_card_with_fallback};

const MAX_QUESTION_RECEIPTS: usize = 512;
const MAX_TRACKED_LARK_CHOICE_CARDS: usize = 512;

/// Input of `deliverCoreUserInputRequest`.
#[derive(Clone)]
pub struct UserInputRequest {
    pub request_id: Option<String>,
    pub session_id: Option<String>,
    pub abort_signal: Option<AbortSignal>,
    pub is_current_turn: Option<Rc<dyn Fn() -> bool>>,
    pub channel: Channel,
    pub runtime: ServiceRuntime,
    pub chat_id: String,
    pub tool_input: Value,
    pub answer_active_turn: Option<AnswerActiveTurn>,
    pub conversation_key: Option<String>,
    /// `bridgeChatType === "group"`; `None` when unknown.
    pub group: Option<bool>,
    pub reply_to: Option<String>,
    pub reply_in_thread: bool,
    pub locale: Locale,
}

fn forget(receipts: &SharedMap<Promise<()>>, key: &str, delivery: &Promise<()>) {
    if receipts.get(key).is_some_and(|known| known.same(delivery)) {
        receipts.delete(key);
    }
}

/// Resolves once the form is visible. An engine that repeats a request gets the
/// result of the first one; a failed one may be tried again.
pub async fn deliver_core_user_input_request(input: UserInputRequest) -> Res {
    if input.abort_signal.as_ref().is_some_and(AbortSignal::is_aborted) {
        return Ok(());
    }
    let Some(request_id) = input.request_id.as_deref().filter(|id| !id.is_empty()) else { return present(input).await };
    let key = format!("{}:{request_id}", input.conversation_key.as_deref().unwrap_or(&input.chat_id));
    let receipts = input.runtime.question_receipts.clone();
    if let Some(delivery) = receipts.get(&key) {
        return delivery.await;
    }
    let delivery = Promise::start(present(input));
    receipts.set(key.as_str(), delivery.clone());
    // Also when the caller does not wait to the end.
    spawn({
        let (receipts, key, delivery) = (receipts.clone(), key.clone(), delivery.clone());
        async move {
            if delivery.clone().await.is_err() {
                forget(&receipts, &key, &delivery);
            }
        }
    });
    while receipts.len() > MAX_QUESTION_RECEIPTS
        && let Some(oldest) = receipts.first_key()
    {
        receipts.delete(&oldest);
    }
    let shown = delivery.clone().await;
    if shown.is_err() {
        forget(&receipts, &key, &delivery);
    }
    shown
}

/// Presentation completes the engine event; the pending form remains live after
/// a normal turn end and resolves separately when the user responds.
async fn present(input: UserInputRequest) -> Res {
    let tool_input = if input.tool_input.is_object() { &input.tool_input } else { &Value::Null };
    let tool_input = normalize_async_user_input(tool_input, input.locale)?;
    let presented = Deferred::<()>::new();
    let on_presented = presented.clone();
    let approval = ApprovalInput {
        channel: input.channel,
        runtime: input.runtime,
        chat_id: input.chat_id,
        conversation_key: input.conversation_key,
        group: input.group,
        requester_user_id: None,
        reply_to: input.reply_to,
        reply_in_thread: input.reply_in_thread,
        locale: Some(input.locale),
        request: ApprovalRequest {
            engine: Engine::Codex,
            tool_name: "AskUserQuestion".to_owned(),
            tool_input,
            worker_name: None,
            cwd: None,
            session_id: None,
            abort_signal: None,
            permission_suggestions: None,
            approval_scopes: None,
            supports_answer_progress: false,
        },
        async_question: Some(AsyncQuestion {
            native_request_id: input.request_id,
            native_session_id: input.session_id,
            is_current_turn: input.is_current_turn,
            answer_active_turn: input.answer_active_turn,
        }),
        on_presented: Some(Rc::new(move |_| {
            on_presented.resolve(());
        })),
        on_submitted: None,
        abort_signal: input.abort_signal,
    };
    let answered = presented.clone();
    spawn(async move {
        answered.settle(request_core_approval(approval).await.map(|_| ()));
    });
    presented.promise().await
}

/// Input of `sendTrackedCoreChoiceCard`.
pub struct TrackedChoiceCard<'a> {
    pub channel: &'a Channel,
    pub runtime: &'a ServiceRuntime,
    pub chat_id: &'a str,
    pub card: Value,
    pub fallback_text: &'a str,
    pub options: SendOptions,
    pub locale: Locale,
    /// Keep the card's own content once an option is chosen.
    pub preserve_body: bool,
    pub answer_active_turn: Option<AnswerActiveTurn>,
}

pub async fn send_tracked_core_choice_card(input: TrackedChoiceCard<'_>) -> Res {
    let original = input.preserve_body.then(|| input.card.clone());
    let managed = send_managed_card(input.channel, input.chat_id, Card::from(input.card.clone()), input.options.clone()).await?;
    if let Some(managed) = managed {
        let message_id = managed.message_id().to_owned();
        track_core_choice_card(input.runtime, &message_id, Some(managed), original, input.preserve_body, input.answer_active_turn);
        return Ok(());
    }
    let sent = send_core_card_with_fallback(CardWithFallback {
        channel: input.channel,
        chat_id: input.chat_id,
        card: Card::from(input.card),
        fallback_text: input.fallback_text,
        options: input.options,
        locale: input.locale,
    })
    .await?;
    if !sent.fallback {
        track_core_choice_card(input.runtime, &sent.message_id, None, original, input.preserve_body, input.answer_active_turn);
    }
    Ok(())
}

pub fn track_core_choice_card(
    runtime: &ServiceRuntime,
    message_id: &str,
    handle: Option<ManagedCard>,
    original_card: Option<Value>,
    preserve_body: bool,
    answer_active_turn: Option<AnswerActiveTurn>,
) {
    let card = ChoiceCard {
        answer_active_turn,
        message_id: message_id.to_owned(),
        handle,
        original_card,
        preserve_body,
        resolved: Cell::new(false),
        created_at: now_ms(),
        selected_label: RefCell::new(None),
    };
    runtime.choice_cards.delete(message_id);
    runtime.choice_cards.set(message_id, Rc::new(card));
    while runtime.choice_cards.len() > MAX_TRACKED_LARK_CHOICE_CARDS
        && let Some(oldest) = runtime.choice_cards.first_key()
    {
        runtime.choice_cards.delete(&oldest);
    }
}
