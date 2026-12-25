//! `/status` and `/usage`.
use tb_cards::command_cards::{StatusCardInput, render_command_usage_card, render_core_status_card};
use tb_cards::known_chats::CoreKnownChatStore;
use tb_config::engine_settings_display::{render_engine_effort_setting, render_engine_model_setting};
use tb_config::instance_config::{InstanceConfig, load_instance_config};
use tb_core_api::ServiceRuntime;
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};
use tb_delivery::delivery::reply_to_message;
use tb_engine_api::{Engine, Locale};
use tb_engine_kit::user_defaults::{CodexUserDefaults, load_codex_user_defaults};
use tb_js::path::join;
use tb_js::string::to_fixed;
use tb_js::{Res, Value};
use tb_locale::core_locale::read_raw_core_config;
use tb_locale::host_t;
use tb_media::message_normalizer::{BridgeChatType, NormalizedBridgeMessage};
use tb_media::platform_policy::{GroupModeRequest, apply_gateway_group_mode};
use tb_protocol::approval_mode::render_approval_mode_status;
use tb_protocol::speed::normalize_codex_service_tier;
use tb_state::file_workflow_store::{FileWorkflowStatus, FileWorkflowStore};
use tb_state::session_store::SessionStore;
use tb_state::usage_store::UsageStore;

use super::reply::{note_command, send_command_card};
use super::{CommandInput, outside};

pub(super) async fn handle_status_command(input: &CommandInput, normalized: &NormalizedBridgeMessage, locale: Locale) -> Res {
    let markdown = render_core_status_message(&input.runtime, normalized, &input.state_dir, locale, input.require_mention_in_group).await?;
    let card = render_core_status_card(&StatusCardInput {
        markdown: &markdown,
        locale,
        conversation_key: &normalized.conversation_key,
        bridge_chat_type: normalized.bridge_chat_type,
        lark_chat_id: &normalized.chat_id,
        bridge_chat_id: normalized.bridge_access_chat_id,
        reply_in_thread: normalized.in_thread(),
    });
    send_core_card_with_fallback(CardWithFallback {
        channel: &input.channel,
        chat_id: &normalized.chat_id,
        card: card.into(),
        fallback_text: &markdown,
        options: reply_to_message(normalized),
        locale,
    })
    .await?;
    note_command(input, normalized, "/status", "success", Value::Null).await;
    Ok(())
}

pub(super) async fn handle_usage_command(input: &CommandInput, normalized: &NormalizedBridgeMessage, locale: Locale) -> Res {
    let usage = UsageStore::new(&input.state_dir).load().await?;
    // Every non-Claude engine has a telemetry limitation. Kimi omits structured
    // usage entirely; DeepSeek reports tokens but no dollars; Codex/Antigravity
    // cannot enforce dollar budgets. Surface relevant gaps instead of implying
    // that the usage card or configured budget is complete.
    let config = load_instance_config(&input.state_dir).await;
    let note = if config.engine == Engine::Claude { String::new() } else { render_core_engine_usage_note(&config, locale) };
    send_command_card(input, normalized, "/usage", render_command_usage_card(&usage.totals, locale, &note)).await
}

/// On or off, or the name of the tier, for a Codex tier as it is saved.
pub(super) fn codex_fast_mode_label(config: &InstanceConfig, defaults: Option<&CodexUserDefaults>, locale: Locale) -> String {
    let tier = match config.codex_service_tier {
        Some(tier) => Some(Value::from(tier.as_str())),
        None => defaults.and_then(|defaults| defaults.service_tier.as_deref()).map(Value::from),
    };
    match normalize_codex_service_tier(tier.as_ref()).map_or("default", |tier| tier.as_str()) {
        "ultrafast" => "Ultrafast".to_owned(),
        "flex" => "Flex".to_owned(),
        "priority" => host_t!(locale, "开启"),
        _ => host_t!(locale, "关闭"),
    }
}

async fn render_core_status_message(
    runtime: &ServiceRuntime,
    normalized: &NormalizedBridgeMessage,
    state_dir: &str,
    locale: Locale,
    require_mention_in_group: Option<bool>,
) -> Res<String> {
    let config = load_instance_config(state_dir).await;
    let engine = config.engine;
    let codex_defaults = if engine == Engine::Codex { Some(load_codex_user_defaults(&outside::env()).await) } else { None };
    let codex_defaults = codex_defaults.as_ref();
    let raw = read_raw_core_config(state_dir).await;
    let known_chat = CoreKnownChatStore::new(state_dir).get(&normalized.conversation_key).await.ok().flatten();
    let session = SessionStore::new(&join(&[state_dir, "session.json"])).find_by_conversation_key_safe(&normalized.conversation_key).await?;
    let workflow_lines = render_core_workflow_status_lines(state_dir, normalized.bridge_chat_id, locale).await?;
    let group = normalized.bridge_chat_type == BridgeChatType::Group;
    let group_mode_line = if group {
        let request = GroupModeRequest {
            state_dir: state_dir.to_owned(),
            chat_id: Some(normalized.chat_id.clone()),
            group: true,
            action: "status".to_owned(),
            locale,
            default_mention: Some(require_mention_in_group != Some(false)),
        };
        Some(apply_gateway_group_mode(request).await?)
    } else {
        None
    };
    let active_run = runtime.active_runs.has(&normalized.conversation_key);
    let effort = config.effort.map(|effort| effort.as_str());
    let kimi_acknowledged = raw.get("kimiAutoNeverAskAcknowledged") == Some(&Value::Bool(true));
    let mut lines = vec![
        host_t!(locale, "**TaroBird App 会话状态**"),
        String::new(),
        host_t!(locale, "引擎：{0}", engine.as_str()),
        host_t!(locale, "模型：{0}", render_engine_model_setting(engine, config.model.as_deref(), codex_defaults, locale)),
        host_t!(locale, "推理强度：{0}", render_engine_effort_setting(engine, effort, codex_defaults, locale)),
    ];
    match engine {
        Engine::Claude => lines.push(host_t!(locale, "Claude Fast Mode：{0}", on_off(config.claude_fast_mode == Some(true), locale))),
        Engine::Codex => lines.push(host_t!(locale, "Codex Fast Mode：{0}", codex_fast_mode_label(&config, codex_defaults, locale))),
        _ => {}
    }
    lines.extend([
        host_t!(locale, "审批模式：{0}", render_approval_mode_status(engine.as_str(), raw.get("approvalMode"), locale, kimi_acknowledged)),
        match config.budget_usd {
            Some(budget) => host_t!(locale, "预算：{0}", format!("${}", to_fixed(budget, 2))),
            None => host_t!(locale, "预算：无"),
        },
    ]);
    // Kimi omits usage entirely and DeepSeek omits dollar cost. Show those
    // telemetry limits even without a budget so status never implies complete
    // accounting; other non-Claude engines need the warning only when a cap exists.
    if matches!(engine, Engine::Kimi | Engine::Deepseek) || (config.budget_usd.is_some() && engine != Engine::Claude) {
        lines.push(render_core_engine_usage_note(&config, locale));
    }
    lines.extend([
        host_t!(locale, "语言：{0}", locale.as_str()),
        host_t!(locale, "详细度：{0}", config.verbosity),
        host_t!(locale, "时区：{0}", &config.timezone),
        host_t!(locale, "当前聊天：{0}", known_chat.map_or_else(|| normalized.chat_id.clone(), |chat| chat.label)),
        // Every key starts with the name of the first channel.
        host_t!(locale, "会话：{0}", normalized.conversation_key.strip_prefix("lark:").unwrap_or(&normalized.conversation_key)),
        host_t!(locale, "聊天类型：{0}", normalized.bridge_chat_type.as_str()),
    ]);
    lines.extend(group_mode_line);
    lines.push(match (session.warning, &session.record) {
        (Some(warning), _) => host_t!(locale, "会话绑定：未知（{0}）", warning),
        (None, Some(_)) => host_t!(locale, "会话绑定：是"),
        (None, None) => host_t!(locale, "会话绑定：否"),
    });
    let current = match engine {
        Engine::Codex => Some("当前 thread：{0}"),
        Engine::Antigravity => Some("当前 conversation：{0}"),
        Engine::Kimi => Some("当前 Kimi session：{0}"),
        Engine::Deepseek => Some("当前 DeepSeek Harness session：{0}"),
        Engine::Pi => Some("当前 Pi session：{0}"),
        Engine::Omp => Some("当前 omp session：{0}"),
        Engine::Opencode => Some("当前 OpenCode session：{0}"),
        Engine::Claude | Engine::CustomAcp => None,
    };
    if let (Some(text), Some(session)) = (current, &session.record) {
        lines.push(host_t!(locale, text, &session.codex_session_id));
    }
    lines.extend(workflow_lines);
    lines.push(host_t!(locale, if active_run { "当前运行：是" } else { "当前运行：否" }));
    lines.push(host_t!(locale, "待处理审批：{0}", runtime.pending_approvals.len()));
    Ok(lines.join("\n"))
}

pub(super) fn on_off(on: bool, locale: Locale) -> String {
    host_t!(locale, if on { "开启" } else { "关闭" })
}

/// One-line caveat shown next to a configured budget on non-Claude engines:
/// Non-Claude engines do not currently report dollar cost, so budgetUsd can never
/// trip there — pretending otherwise would be a false safety net.
fn render_core_engine_usage_note(config: &InstanceConfig, locale: Locale) -> String {
    let budget_suffix = |text: &'static str| if config.budget_usd.is_some() { host_t!(locale, text) } else { String::new() };
    match config.engine {
        Engine::Pi => host_t!(locale, "Pi 会记录提供商返回的用量和费用，费用可能为估算值；主机预算检查不等于原生单轮费用上限。"),
        Engine::Omp => host_t!(locale, "omp 会记录提供商返回的用量和费用，费用可能为估算值；主机预算检查不等于原生单轮费用上限。"),
        Engine::Opencode => host_t!(locale, "OpenCode 会记录提供商返回的用量和费用，不同供应商的上报口径可能不同；主机预算检查不等于原生单轮费用上限。"),
        Engine::Kimi => host_t!(
            locale,
            "注意：Kimi ACP 当前不上报结构化的单轮 token 或费用；这些累计数据不包含 Kimi turn{0}。",
            budget_suffix("，已配置的预算上限也无法追踪它们")
        ),
        Engine::Deepseek => {
            host_t!(locale, "注意：DeepSeek Harness 会上报 token 用量，但不上报美元费用{0}。", budget_suffix("；已配置的预算上限无法追踪或约束 DeepSeek turn"))
        }
        Engine::Claude | Engine::Codex | Engine::Antigravity | Engine::CustomAcp => {
            host_t!(locale, "注意：Codex/Antigravity 引擎不上报美元成本，预算上限目前只对 Claude 生效。")
        }
    }
}

async fn render_core_workflow_status_lines(state_dir: &str, chat_id: i64, locale: Locale) -> Res<Vec<String>> {
    use FileWorkflowStatus::*;
    let workflows = FileWorkflowStore::new(state_dir).inspect().await?;
    if let Some(warning) = workflows.warning {
        return Ok(vec![host_t!(locale, "工作流：未知（{0}）", warning)]);
    }
    let count =
        |wanted: fn(FileWorkflowStatus) -> bool| workflows.state.records.iter().filter(|record| record.chat_id == chat_id && wanted(record.status)).count();
    Ok(vec![
        host_t!(locale, "阻塞工作流：{0}", count(|status| matches!(status, Preparing | Processing | Failed))),
        host_t!(locale, "等待工作流：{0}", count(|status| status == AwaitingContinue)),
    ])
}
