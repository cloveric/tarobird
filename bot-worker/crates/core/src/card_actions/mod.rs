//! `src/core/card-actions.ts`: approvals, questions and buttons of cards, and
//! how a conversation is stopped.
//!
//! An action belongs to whoever claims it first, and the claim is always made
//! without an await between the check and the mark: the entry of
//! `pending_approvals` is taken, `submitting` is set, a choice card becomes
//! `resolved`, or a queued task is cancelled. Everything after a claim only
//! reports about it.
mod answer;
mod approval;
mod approval_timeouts;
mod archive;
mod choice;
mod common;
mod form_value;
mod questions;
mod resume;
mod settings;
mod stop;
mod turn;

#[cfg(test)]
mod tests;

use std::rc::Rc;

use tb_core_api::{Bridge, CardActionEvent, Channel, ServiceRuntime};
use tb_engine_api::Locale;
use tb_js::{Res, Value};
use tb_locale::core_locale::resolve_core_locale;
use tb_locale::host_t;

pub use approval::{ApprovalTextCommand, ApprovalTextOutcome, handle_core_approval_text_command, is_core_approval_text_command, request_core_approval};
pub use approval_timeouts::{APPROVAL_BRIDGE_FETCH_TIMEOUT_MS, CORE_APPROVAL_TIMEOUT_MS};
pub use stop::{
    AbortedConversation, BackgroundStop, StopResult, abort_core_conversation, drop_pending_core_attachment_burst, render_core_conversation_stop,
    render_core_dropped_burst_notice, stop_core_conversation, stop_core_goal, stop_core_run_for_message,
};
pub use tb_core_api::{ApprovalInput, RequestApproval};

use crate::run_card::CreateRunCard;
use tb_cards::config_card::is_core_config_card_action_value;
use tb_delivery::approval_hook::set_request_core_approval;

/// Lets `tb-delivery` ask through `request_core_approval`, which it cannot call
/// because it is below this crate. To be called once before any turn runs.
pub fn connect_core_approvals() {
    set_request_core_approval(Some(Rc::new(|request| Box::pin(request_core_approval(request)))));
}

/// Input of `handleCoreCardAction`.
#[derive(Clone)]
pub struct CardActionInput {
    pub channel: Channel,
    pub bridge: Option<Bridge>,
    pub runtime: ServiceRuntime,
    pub state_dir: Option<String>,
    pub instance_name: Option<String>,
    pub create_run_card: Option<CreateRunCard>,
    pub event: CardActionEvent,
}

/// Whether the action was one of the core's.
pub async fn handle_core_card_action(input: CardActionInput) -> Res<bool> {
    let Some(value) = input.event.action.get("value").and_then(form_value::action_value) else { return Ok(false) };
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let reply_in_thread = value.get("replyInThread") == Some(&Value::Bool(true));
    let group = text("bridgeChatType") == Some("group");
    let locale = match &input.state_dir {
        Some(state_dir) => resolve_core_locale(state_dir).await,
        None => Locale::Zh,
    };
    let (kind, conversation) = (text("cctb_lark"), text("conversationKey"));
    match (kind, conversation) {
        (Some("stop"), Some(key)) => return stop::handle_stop(&input, &value, key, group, locale, reply_in_thread).await,
        (Some("noop"), _) => return Ok(true),
        (Some("board"), Some(key)) => {
            if let Some(command) = text("command") {
                return settings::handle_board(&input, command, key, group, reply_in_thread).await;
            }
        }
        (Some("config"), Some(key)) if is_core_config_card_action_value(&value) => {
            return settings::handle_config(&input, &value, key, group, locale, reply_in_thread).await;
        }
        (Some("resume_scan"), Some(key)) => return resume::handle_resume_scan(&input, key, group, locale, reply_in_thread).await,
        (Some("resume"), Some(key)) => {
            if let Some(session) = resume::Resume::of(&value) {
                return resume::handle_resume(&input, session, key, group, locale, reply_in_thread).await;
            }
        }
        (Some("ask_user_question"), _) => {
            if let Some(request_id) = text("requestId") {
                return answer::handle_question_submit(&input, request_id, locale, reply_in_thread).await;
            }
        }
        (Some("approval"), _) => {
            if let (Some(request_id), Some(decision @ ("allow_once" | "allow_session" | "deny"))) = (text("requestId"), text("decision")) {
                return approval::handle_approval(&input, &value, request_id, decision, locale, reply_in_thread).await;
            }
        }
        (Some("choice"), Some(key)) => return choice::handle_choice(&input, &value, key, group, locale, reply_in_thread).await,
        (Some("continue_archive"), Some(key)) => {
            if let Some(upload_id) = text("uploadId") {
                return archive::handle_continue_archive(&input, upload_id, key, group, locale, reply_in_thread).await;
            }
        }
        _ => {}
    }
    if kind.is_none() {
        return Ok(false);
    }
    input.reply(host_t!(locale, "这张卡片的操作已不再有效，或当前机器人版本不支持。请发送新消息继续。"), reply_in_thread).await?;
    Ok(true)
}
