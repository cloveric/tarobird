//! `src/core/engine-question.ts`: a question that the engine asks while it goes
//! on working.
use std::rc::Rc;

use tb_cards::steer_split::{SteerSplit, create_steer_split_coordinator};
use tb_core_api::{AnswerActiveTurn, Bridge, BridgeSteer, Channel, ContinuationAnchor, ConversationScope, ServiceRuntime, SplitRunCard};
use tb_engine_api::{EngineStreamEvent, Locale};
use tb_js::{AbortSignal, Res};
use tb_media::message_normalizer::stable_core_numeric_id;

use crate::delivery::{UserInputRequest, deliver_core_user_input_request};

/// Input of `deliverEngineQuestion`.
#[derive(Clone)]
pub struct EngineQuestion {
    pub bridge: Bridge,
    pub channel: Channel,
    pub runtime: ServiceRuntime,
    pub chat_id: String,
    pub conversation_key: String,
    /// `bridgeChatType === "group"`; `None` when unknown.
    pub group: Option<bool>,
    pub reply_to: Option<String>,
    pub reply_in_thread: bool,
    pub locale: Locale,
    pub is_current_turn: Rc<dyn Fn() -> bool>,
    pub abort_signal: Option<AbortSignal>,
}

/// Same asynchronous question delivery on every visible engine entry point.
/// `false`: the event is no question.
pub async fn deliver_engine_question(event: &EngineStreamEvent, input: EngineQuestion) -> Res<bool> {
    let EngineStreamEvent::UserInputRequest { tool_input, request_id, session_id, .. } = event else { return Ok(false) };
    let (runtime, key) = (input.runtime.clone(), input.conversation_key.clone());
    let split = Rc::new(move || runtime.active_runs.get(&key).and_then(|run| run.split_run_card.borrow().clone()));
    let answer_active_turn = answer_active_turn(&input.bridge, &input.conversation_key, input.is_current_turn.clone(), split);
    deliver_core_user_input_request(UserInputRequest {
        request_id: request_id.clone(),
        session_id: session_id.clone(),
        abort_signal: input.abort_signal,
        is_current_turn: Some(input.is_current_turn),
        channel: input.channel,
        runtime: input.runtime,
        chat_id: input.chat_id,
        tool_input: tool_input.clone(),
        answer_active_turn,
        conversation_key: Some(input.conversation_key),
        group: input.group,
        reply_to: input.reply_to,
        reply_in_thread: input.reply_in_thread,
        locale: input.locale,
    })
    .await?;
    Ok(true)
}

/// Gives a live turn the answer of its own asynchronous question. `split` finds
/// the run card that continues below the answer.
pub fn answer_active_turn(
    bridge: &Bridge,
    conversation_key: &str,
    is_current_turn: Rc<dyn Fn() -> bool>,
    split: Rc<dyn Fn() -> Option<SplitRunCard>>,
) -> Option<AnswerActiveTurn> {
    if !bridge.supports_steering() {
        return None;
    }
    let (bridge, key) = (bridge.clone(), conversation_key.to_owned());
    Some(Rc::new(move |text: String, anchor: Option<ContinuationAnchor>| {
        let (bridge, key, is_current_turn, split) = (bridge.clone(), key.clone(), is_current_turn.clone(), split.clone());
        Box::pin(async move {
            if !is_current_turn() {
                return Ok(false);
            }
            let split = create_steer_split_coordinator(SteerSplit {
                bridge: bridge.clone(),
                is_current_turn: is_current_turn.clone(),
                split_run_card: split(),
                split_anchor: anchor,
                message_mode: false,
                report_outcome: None,
                report_native_progress: None,
            });
            let outcome = split.clone();
            let steer = BridgeSteer {
                media: Vec::new(),
                scope: ConversationScope::new(stable_core_numeric_id(&key), key.as_str()),
                text,
                is_current_turn: Some(is_current_turn),
                throw_on_error: true,
                on_outcome: Some(Rc::new(move |application, live| outcome.on_outcome(application, live))),
                native_input: None,
            };
            let accepted = bridge.steer_active_turn(steer).await?;
            if accepted {
                split.on_accepted().await?;
            }
            Ok(accepted)
        })
    }))
}
