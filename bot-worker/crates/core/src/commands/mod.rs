//! `src/core/commands.ts`: the slash commands of a conversation.
mod adapters;
mod bg;
mod goal;
mod group;
mod new_group;
mod outside;
mod parse;
mod reply;
mod settings;
mod status;
#[cfg(test)]
mod tests;

use std::rc::Rc;

use tb_bus::bus::BusCommandInput;
use tb_cards::config_card::{ConfigCardContext, is_core_config_command};
use tb_config::instance_config::load_instance_config;
use tb_core_api::{AccessDecision, AccessInput, Bridge, Channel, SendInput, ServiceRuntime};
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};
use tb_delivery::delivery::reply_to_message;
use tb_engine_api::{Effort, Engine, IsCurrentSession, Locale};
use tb_js::promise::LocalFuture;
use tb_js::{AbortSignal, Res, Value, json};
use tb_locale::core_locale::{render_core_user_access_denied, resolve_core_locale};
use tb_locale::{host_t, is_chinese_locale};
use tb_media::message_normalizer::{BridgeChatType, NormalizedBridgeMessage};
use tb_media::platform_policy::render_gateway_help;
use tb_runtime::conversation_resume::session_resume;

use self::goal::GoalOutcome;
use self::outside::{handle_core_board_command, handle_core_delegation_command, handle_core_mini_bus_command, render_core_config_card};
use self::reply::{note_command, send_command_markdown};
use crate::account_card::{is_lark_account_command, render_lark_account_card};
use crate::card_actions::RequestApproval;
use crate::run_card::CreateRunCard;
use crate::shared::antigravity_commands::{parse_antigravity_local_command, render_antigravity_local_command_reply};
use crate::shared::cron_commands::is_cron_command;

pub use self::bg::handle_core_bg_command_text;
pub use self::goal::{try_handle_core_goal_control_before_queue, with_core_goal_command_lock};
pub(crate) use self::parse::is_native_goal_control;
pub use self::parse::{
    extract_core_message_body, format_core_access_reply, is_core_bg_command, is_core_goal_control_command, is_core_local_engine_command, is_restart_command,
    is_stop_command,
};
pub use crate::restart_command::handle_core_restart;

/// `CoreCommandInput`
#[derive(Clone)]
pub struct CommandInput {
    pub channel: Channel,
    pub bridge: Bridge,
    pub runtime: ServiceRuntime,
    pub state_dir: String,
    pub instance_name: Option<String>,
    pub request_approval: RequestApproval,
    pub require_mention_in_group: Option<bool>,
    pub abort_signal: Option<AbortSignal>,
    /// `Some(None)`: attached to no resumed workspace. Holds a `ResumeState`.
    pub conversation_resume: Option<Option<Value>>,
    pub is_current_goal_session: Option<IsCurrentSession>,
    pub workspace_override: Option<String>,
    pub resolve_engine_workspace: Option<Rc<dyn Fn() -> LocalFuture<'static, Res<Option<String>>>>>,
    pub create_run_card: Option<CreateRunCard>,
}

/// Whether the text was a command that is now done. `false` with a changed
/// `normalized`: the engine takes `/goal` itself, as an ordinary turn.
pub async fn handle_core_simple_command(input: &CommandInput, normalized: &mut NormalizedBridgeMessage, command_text: &str) -> Res<bool> {
    let locale = resolve_core_locale(&input.state_dir).await;
    let state_dir = input.state_dir.as_str();
    if parse::is_help_command(command_text) {
        let engine = load_instance_config(state_dir).await.engine;
        let help = render_gateway_help(engine.as_str(), locale, Some(input.bridge.supports_conversation_restart()));
        send_command_markdown(input, normalized, "/help", &help).await?;
        return Ok(true);
    }
    if is_core_config_command(command_text) {
        send_config_card(input, normalized, locale).await?;
        return Ok(true);
    }
    if adapters::handle_core_session_command(input, normalized, command_text, locale).await? {
        return Ok(true);
    }
    if let Some(command) = parse::parse_core_new_group_command(command_text) {
        new_group::handle_core_new_group_command(input, normalized, command, locale).await?;
        return Ok(true);
    }
    if adapters::handle_core_local_engine_command(input, normalized, command_text, locale).await? {
        return Ok(true);
    }
    if let Some(action) = parse_antigravity_local_command(command_text)
        && load_instance_config(state_dir).await.engine == Engine::Antigravity
    {
        let (label, markdown) = render_antigravity_local_command_reply(&action, locale);
        send_command_markdown(input, normalized, label, &markdown).await?;
        return Ok(true);
    }
    if parse::is_goal_text(command_text) {
        let config = load_instance_config(state_dir).await;
        if let Some(action) = parse::parse_core_goal_command(command_text, config.engine) {
            let resume = adapters::given_resume(input).unwrap_or_else(|| config.resume.as_ref().map(session_resume));
            match goal::handle_core_goal_command(input, normalized, config, resume, action, command_text, locale).await? {
                GoalOutcome::Handled => return Ok(true),
                GoalOutcome::Forward { text, objective } => {
                    normalized.text = text;
                    if objective.is_some() {
                        normalized.goal_objective = objective;
                    }
                }
            }
        }
    }
    let normalized: &NormalizedBridgeMessage = normalized;
    let team = BusCommandInput {
        channel: input.channel.clone(),
        bridge: input.bridge.clone(),
        runtime: input.runtime.clone(),
        state_dir: input.state_dir.clone(),
        instance_name: input.instance_name.clone(),
        request_approval: input.request_approval.clone(),
    };
    if handle_core_board_command(team.clone(), normalized, command_text).await?
        || handle_core_mini_bus_command(team.clone(), normalized, command_text).await?
        || handle_core_delegation_command(team, normalized, command_text).await?
    {
        return Ok(true);
    }
    if handle_core_access_command(input, normalized, command_text, locale).await? {
        return Ok(true);
    }
    if is_cron_command(command_text) {
        adapters::handle_core_cron_command(input, normalized, command_text, locale).await?;
        return Ok(true);
    }
    if is_lark_account_command(command_text) {
        send_account_card(input, normalized, locale).await?;
        return Ok(true);
    }
    if parse::is_status_command(command_text) {
        status::handle_status_command(input, normalized, locale).await?;
        return Ok(true);
    }
    if parse::is_usage_command(command_text) {
        status::handle_usage_command(input, normalized, locale).await?;
        return Ok(true);
    }
    // /bg is dispatched pre-queue in the message handler (instance-scoped process
    // control must not be serialized behind the running turn), so it never reaches
    // here. The predicate/handler are exported for that path.
    let Some((command, answer)) = answer_settings_command(input, normalized, command_text, locale).await? else { return Ok(false) };
    send_command_markdown(input, normalized, command, &answer).await?;
    Ok(true)
}

/// `/model` and `/effort` change the Bot's default; a conversation with a choice of its own keeps that.
fn render_own_setting_note(command: &str, own: Option<&str>, locale: Locale) -> String {
    own.filter(|own| !own.is_empty()).map_or_else(String::new, |own| {
        let note = host_t!(locale, "`{0}` 改的是这个 Bot 的默认设置。当前对话单独选了 `{1}`，会继续用它；要更换，请在输入框旁的菜单里选。", command, own);
        format!("\n\n{note}")
    })
}

/// The commands that read or change one setting and answer with a text.
async fn answer_settings_command(
    input: &CommandInput,
    normalized: &NormalizedBridgeMessage,
    text: &str,
    locale: Locale,
) -> Res<Option<(&'static str, String)>> {
    let state_dir = input.state_dir.as_str();
    let config = || load_instance_config(state_dir);
    let answer = if let Some(model) = parse::parse_core_model_command(text) {
        let mut config = config().await;
        // Pi /model is a native per-session picker; the App's model settings remain
        // the explicit Bot-wide default. Do not silently rewrite that scope here.
        if config.engine == Engine::Pi {
            return Ok(None);
        }
        // Without a name it answers what this conversation uses: its own model comes before the Bot's.
        let own = normalized.engine_override.as_ref().and_then(|chosen| chosen.model.clone());
        if model.is_empty() && own.is_some() {
            config.model.clone_from(&own);
        }
        let mut answer = settings::handle_core_model_command(state_dir, &config, &model, locale).await?;
        if !model.is_empty() {
            answer += &render_own_setting_note("/model", own.as_deref(), locale);
        }
        ("/model", answer)
    } else if let Some(level) = parse::parse_core_effort_command(text) {
        let mut config = config().await;
        let own = normalized.engine_override.as_ref().and_then(|chosen| chosen.effort);
        // Pi and omp name the Bot's default, the other engines what this conversation uses.
        let of_bot = !level.is_empty() || matches!(config.engine, Engine::Pi | Engine::Omp);
        if !of_bot && own.is_some() {
            config.effort = own;
        }
        let mut answer = settings::handle_core_effort_command(state_dir, &config, &level, locale).await?;
        if of_bot {
            answer += &render_own_setting_note("/effort", own.map(Effort::as_str), locale);
        }
        ("/effort", answer)
    } else if let Some(action) = parse::parse_core_fast_command(text) {
        let config = config().await;
        // OMP manages service tier on the exact native session. The ordinary
        // authorized slash-command path preserves its model and account checks.
        if config.engine == Engine::Omp {
            return Ok(None);
        }
        let answer = settings::handle_core_fast_command(state_dir, &config, &action, locale).await?;
        if matches!(config.engine, Engine::Codex | Engine::Claude) && !action.is_empty() && !action.eq_ignore_ascii_case("status") {
            settings::apply_changed_speed(input, &config).await;
        }
        ("/fast", answer)
    } else if let Some(action) = parse::parse_core_stream_command(text) {
        ("/stream", settings::handle_core_stream_command(state_dir, &config().await, &action, locale).await?)
    } else if let Some(action) = parse::parse_core_timeout_command(text) {
        ("/timeout", settings::handle_core_timeout_command(state_dir, &config().await, &action, locale).await?)
    } else if let Some(action) = parse::parse_core_steer_command(text) {
        ("/steer", settings::handle_core_steer_command(state_dir, &config().await, &action, locale).await?)
    } else if let Some(requested) = parse::parse_core_engine_command(text) {
        ("/engine", settings::handle_core_engine_command(state_dir, &config().await, &requested, locale).await?)
    } else if let Some(action) = parse::parse_core_yolo_command(text) {
        ("/yolo", settings::handle_core_yolo_command(state_dir, &action, locale).await?)
    } else {
        return Ok(None);
    };
    Ok(Some(answer))
}

/// `/group`, `/invite` and `/remove`
async fn handle_core_access_command(input: &CommandInput, normalized: &NormalizedBridgeMessage, command_text: &str, locale: Locale) -> Res<bool> {
    if parse::is_group_command(command_text) {
        let answer = group::render_and_apply_core_group_command(input, normalized, command_text, locale).await?;
        send_command_markdown(input, normalized, "/group", &answer).await?;
        return Ok(true);
    }
    if parse::is_core_invite_remove_command(command_text) {
        group::handle_core_invite_remove_command(input, normalized, command_text, locale).await?;
        return Ok(true);
    }
    Ok(false)
}

async fn send_config_card(input: &CommandInput, normalized: &NormalizedBridgeMessage, locale: Locale) -> Res {
    let card = render_core_config_card(ConfigCardContext {
        state_dir: input.state_dir.clone(),
        conversation_key: normalized.conversation_key.clone(),
        bridge_chat_type: normalized.bridge_chat_type,
        lark_chat_id: normalized.chat_id.clone(),
        bridge_chat_id: normalized.bridge_access_chat_id,
        reply_in_thread: normalized.in_thread(),
        locale,
        require_mention_in_group: input.require_mention_in_group,
        notice: None,
    })
    .await?;
    reply::send_command_card(input, normalized, "/config", card).await
}

async fn send_account_card(input: &CommandInput, normalized: &NormalizedBridgeMessage, locale: Locale) -> Res {
    let fallback_text = if is_chinese_locale(locale) {
        "当前飞书应用状态（更换 app 请运行 `lark wizard`）。"
    } else {
        "Current Lark app status (run `lark wizard` to switch apps)."
    };
    send_core_card_with_fallback(CardWithFallback {
        channel: &input.channel,
        chat_id: &normalized.chat_id,
        card: render_lark_account_card(input.instance_name.as_deref(), &input.state_dir, locale).into(),
        fallback_text,
        options: reply_to_message(normalized),
        locale,
    })
    .await?;
    note_command(input, normalized, "/account", "success", Value::Null).await;
    Ok(())
}

/// Group members may open or close the group to the Bot before the group itself
/// is allowed.
pub async fn handle_core_group_command_before_access(
    input: &CommandInput,
    normalized: &NormalizedBridgeMessage,
    command_text: &str,
    locale: Locale,
) -> Res<bool> {
    let is_access_command = parse::is_group_command(command_text) || parse::is_core_invite_remove_command(command_text);
    if !is_access_command || normalized.bridge_chat_type != BridgeChatType::Group {
        return Ok(false);
    }
    let access = input.bridge.check_user_authorization(AccessInput {
        chat_id: normalized.bridge_access_chat_id,
        user_id: normalized.bridge_user_id,
        chat_type: normalized.bridge_chat_type.as_str().to_owned(),
        conversation_key: Some(normalized.conversation_key.clone()),
        locale: Some(locale),
        ..AccessInput::default()
    });
    if let AccessDecision::Reply { text, .. } | AccessDecision::Deny { text, .. } = access.await? {
        let text = format_core_access_reply(&text.unwrap_or_else(|| render_core_user_access_denied(locale)));
        input.channel.send(&normalized.chat_id, SendInput::Text(text), reply_to_message(normalized)).await?;
        let command = if parse::is_group_command(command_text) { "/group" } else { parse::extract_core_invite_remove_command_name(command_text) };
        note_command(input, normalized, command, "denied", json!({ "rejected": "unauthorized-user" })).await;
        return Ok(true);
    }
    handle_core_access_command(input, normalized, command_text, locale).await
}
