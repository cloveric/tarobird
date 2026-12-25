//! The buttons of the board and of the configuration card.
use std::rc::Rc;
use tb_delivery::delivery::reply_options;
use tb_engine_api::Locale;
use tb_js::{Map, Res, Value, obj};
use tb_locale::core_locale::resolve_core_locale;
use tb_media::message_normalizer::{
    BridgeChatType, NormalizedBridgeMessage, core_access_chat_id_from_conversation_key, core_access_conversation_key_from_conversation_key,
    stable_core_numeric_id,
};

use super::CardActionInput;
use super::approval::request_core_approval;
use super::common::{ActionEvent, object};
use super::form_value::inspect_core_card_action_form_value;
use tb_bus::bus::{BusCommandInput, handle_core_board_command};
use tb_cards::config_card::{ConfigCardContext, apply_core_config_card_action, render_core_config_card};
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};

/// The tap as a message of the person who tapped.
pub(super) fn message_of(input: &CardActionInput, text: &str, conversation_key: &str, group: bool) -> NormalizedBridgeMessage {
    NormalizedBridgeMessage {
        history_input_merged: false,
        native_review_admission: false,
        native_input: None,
        teamwork_turn: None,
        teamwork_background: false,
        teamwork_controller: None,
        bot_source: None,
        agent_bus: None,
        group_discussion: None,
        group_schedule: None,
        group_task: None,
        engine_override: None,
        workspace_override: None,
        message_id: input.event.message_id.clone(),
        chat_id: input.event.chat_id.clone(),
        chat_mode: None,
        chat_name: None,
        thread_id: None,
        reply_to_message_id: None,
        sender_id: input.event.operator_id.clone(),
        sender_name: None,
        bridge_chat_id: stable_core_numeric_id(conversation_key),
        bridge_access_chat_id: core_access_chat_id_from_conversation_key(conversation_key),
        bridge_user_id: input.user_id(),
        bridge_chat_type: if group { BridgeChatType::Group } else { BridgeChatType::Private },
        conversation_key: conversation_key.to_owned(),
        access_conversation_key: core_access_conversation_key_from_conversation_key(conversation_key),
        text: text.to_owned(),
        asr_routing_text: None,
        reply_context: None,
        mentions: Vec::new(),
        attachments: Vec::new(),
        goal_objective: None,
    }
}

/// Runs the board command of a button as if this person had sent it.
pub(super) async fn handle_board(input: &CardActionInput, command: &str, conversation_key: &str, group: bool, reply_in_thread: bool) -> Res<bool> {
    let (Some(bridge), Some(state_dir)) = (&input.bridge, &input.state_dir) else { return Ok(false) };
    if !input.ensure_access(conversation_key, group, reply_in_thread, "board").await? {
        return Ok(true);
    }
    let bus = BusCommandInput {
        channel: input.channel.clone(),
        bridge: bridge.clone(),
        runtime: input.runtime.clone(),
        state_dir: state_dir.clone(),
        instance_name: input.instance_name.clone(),
        request_approval: Rc::new(|request| Box::pin(request_core_approval(request))),
    };
    let message = message_of(input, command, conversation_key, group);
    handle_core_board_command(bus, &message, command).await?;
    Ok(true)
}

/// A button or the form of the configuration card.
pub(super) async fn handle_config(
    input: &CardActionInput,
    value: &Map<String, Value>,
    conversation_key: &str,
    group: bool,
    locale: Locale,
    reply_in_thread: bool,
) -> Res<bool> {
    let Some(state_dir) = &input.state_dir else { return Ok(false) };
    if !input.ensure_access(conversation_key, group, reply_in_thread, "config").await? {
        return Ok(true);
    }
    let form = inspect_core_card_action_form_value(&input.event.action).value;
    let notice = apply_core_config_card_action(state_dir, value, locale, &form).await?;
    let whole = |number: &Value| number.as_f64().filter(|number| number.fract() == 0.0).map(|number| number as i64);
    let card = render_core_config_card(ConfigCardContext {
        state_dir: state_dir.clone(),
        conversation_key: conversation_key.to_owned(),
        bridge_chat_type: if group { BridgeChatType::Group } else { BridgeChatType::Private },
        lark_chat_id: value.get("larkChatId").and_then(Value::as_str).unwrap_or(&input.event.chat_id).to_owned(),
        bridge_chat_id: value.get("bridgeChatId").and_then(whole).unwrap_or_else(|| stable_core_numeric_id(conversation_key)),
        reply_in_thread,
        locale: resolve_core_locale(state_dir).await,
        require_mention_in_group: None,
        notice: Some(notice.clone()),
    })
    .await?;
    if input.channel.update_card(&input.event.message_id, card.clone().into(), false).await.is_err() {
        send_core_card_with_fallback(CardWithFallback {
            channel: &input.channel,
            chat_id: &input.event.chat_id,
            card: card.into(),
            fallback_text: &notice,
            options: reply_options(Some(&input.event.message_id), reply_in_thread),
            locale,
        })
        .await?;
    }
    // The "Save settings" button is a form SUBMIT, whose in-place result is easy
    // to miss. Post the notice as a separate message so the save is visibly
    // confirmed. The quick-action buttons don't need this.
    let action = value.get("action").and_then(Value::as_str);
    if action == Some("submit") && !notice.is_empty() {
        input.reply(notice, reply_in_thread).await?;
    }
    if let Some(scope) = input.scope(conversation_key, group) {
        let metadata = object(obj! { "configAction": action, "configValue" ?: value.get("value") });
        scope.turn_completed(ActionEvent { action: "config", outcome: Some("success"), detail: Some("config".to_owned()), metadata }).await;
    }
    Ok(true)
}
