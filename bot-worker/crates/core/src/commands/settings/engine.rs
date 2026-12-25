//! `/engine` and `/yolo`

use tb_config::instance_config::{InstanceConfig, apply_engine_selection, load_instance_config, update_instance_approval_mode, update_instance_config};
use tb_engine_api::{Engine, Locale};
use tb_js::path::join;
use tb_js::{Res, Value};
use tb_locale::core_locale::read_raw_core_config;
use tb_locale::{host_t, is_chinese_locale};
use tb_protocol::approval_mode::ApprovalMode;
use tb_protocol::approval_mode::{render_approval_mode_status, resolve_approval_mode_for_engine};
use tb_state::session_store::SessionStore;

use super::ENGINE_CHOICES;

/// `requested`: an engine that does not exist is an `Err`, and no name asks for
/// the list.
pub(crate) async fn handle_core_engine_command(state_dir: &str, config: &InstanceConfig, requested: &Result<String, ()>, locale: Locale) -> Res<String> {
    let restart_note = host_t!(locale, "请在「运行状态」安排此 Bot 空闲后重启以生效。");
    if requested.as_ref().is_ok_and(String::is_empty) {
        let offered = |engine: &Engine| !config.is_dispatcher || !matches!(engine, Engine::Pi | Engine::Omp);
        let choices: Vec<String> = ENGINE_CHOICES.into_iter().filter(offered).map(|engine| format!("/engine {}", engine.as_str())).collect();
        return Ok(host_t!(locale, "当前引擎：{0}\n用 /engine <名称> 选择引擎：\n{1}\n{2}", config.engine.as_str(), choices.join("\n"), restart_note));
    }
    let selected = requested.as_deref().ok().and_then(Engine::from_name).filter(|engine| ENGINE_CHOICES.contains(engine));
    let Some(selected) = selected else {
        return Ok(host_t!(locale, "用法: /engine [claude|codex|kimi|deepseek|antigravity|pi|omp|opencode]"));
    };
    if config.is_dispatcher && matches!(selected, Engine::Pi | Engine::Omp) {
        let text = match (selected == Engine::Omp, is_chinese_locale(locale)) {
            (true, false) => "omp is available for ordinary Bots, not Superagent Bots.",
            (true, true) => "omp 仅用于普通 Bot，不支持幕僚长。",
            (false, false) => "Pi is available for ordinary Bots, not Superagent Bots.",
            (false, true) => "Pi 仅用于普通 Bot，不支持幕僚长。",
        };
        return Ok(text.to_owned());
    }
    let folder = state_dir.to_owned();
    let persist = move || async move { update_instance_config(&folder, move |config| apply_engine_selection(config, selected)).await };
    let (selection, reset_session_bindings) = if config.engine != selected {
        let result = SessionStore::new(&join(&[state_dir, "session.json"])).clear_all_then(persist).await?;
        (result.result, result.removed_count > 0)
    } else {
        (persist().await?, false)
    };
    let details: Vec<String> = [(selection.cleared_model, "已清除先前的模型覆盖"), (reset_session_bindings, "已重置该实例的会话绑定")]
        .into_iter()
        .filter(|(happened, _)| *happened)
        .map(|(_, text)| host_t!(locale, text))
        .collect();
    let suffix = match locale {
        _ if details.is_empty() => String::new(),
        Locale::En => format!(" {}.", details.join("; ")),
        Locale::Ja => format!(" {}。", details.join("、")),
        Locale::Zh => format!(" {}。", details.join("，")),
    };
    Ok(host_t!(locale, "引擎已设为 {0}。{1}{2}", selected.as_str(), suffix, restart_note))
}

pub(crate) async fn handle_core_yolo_command(state_dir: &str, action: &str, locale: Locale) -> Res<String> {
    let engine = load_instance_config(state_dir).await.engine;
    Ok(match action {
        "" | "status" => {
            let raw = read_raw_core_config(state_dir).await;
            let (saved, acknowledged) = (raw.get("approvalMode"), raw.get("kimiAutoNeverAskAcknowledged") == Some(&Value::Bool(true)));
            let label = if engine == Engine::Kimi {
                render_approval_mode_status(engine.as_str(), saved, locale, acknowledged)
            } else {
                let mode = resolve_approval_mode_for_engine(engine.as_str(), saved, acknowledged);
                match mode.as_str() {
                    "bypass" => host_t!(locale, "YOLO UNSAFE（跳过审批和 sandbox）"),
                    "full-auto" => host_t!(locale, "YOLO（full-auto，sandboxed）"),
                    _ => host_t!(locale, "off（普通审批流程）"),
                }
            };
            host_t!(locale, "当前 YOLO: {0}", label)
        }
        "on" => match engine {
            Engine::Pi => host_t!(locale, "Pi 不提供带沙箱的 full-auto，权限未更改。普通审批请用 /yolo off；跳过审批请用 /yolo unsafe，这不会提供 OS 沙箱。"),
            Engine::Omp => host_t!(locale, "omp 不提供带沙箱的 full-auto，权限未更改。工具审批请用 /yolo off；原生访问请用 /yolo unsafe，这不会提供 OS 沙箱。"),
            Engine::Opencode => {
                host_t!(locale, "OpenCode 不提供带沙箱的 full-auto，权限未更改。工具审批请用 /yolo off；原生访问请用 /yolo unsafe，这不会提供 OS 沙箱。")
            }
            Engine::CustomAcp => {
                host_t!(
                    locale,
                    "自定义 ACP Agent 不提供带沙箱的 full-auto，权限未更改。逐项确认请用 /yolo off；自动同意工具请求请用 /yolo unsafe，这不会提供 OS 沙箱。"
                )
            }
            _ => match update_instance_approval_mode(state_dir, ApprovalMode::FullAuto).await? {
                Engine::Kimi => host_t!(locale, "Kimi YOLO 已开启。普通工具自动批准，敏感命令仍可能询问；这不是 OS 沙箱。"),
                engine => host_t!(locale, "YOLO mode ON（full-auto，sandboxed）。当前引擎：{0}。", engine.as_str()),
            },
        },
        "off" => {
            update_instance_approval_mode(state_dir, ApprovalMode::Normal).await?;
            host_t!(locale, "YOLO mode OFF。已恢复普通审批流程。")
        }
        "unsafe" => match update_instance_approval_mode(state_dir, ApprovalMode::Bypass).await? {
            Engine::Kimi => host_t!(locale, "Kimi Auto 完全无人值守模式已开启。高危及无法分析的命令也会直接执行，且没有 OS 沙箱。"),
            _ => host_t!(locale, "YOLO UNSAFE 已开启。将跳过审批和 sandbox，请只在可信机器和可信 workspace 使用。"),
        },
        _ => host_t!(locale, "用法: /yolo [on|off|unsafe|status]"),
    })
}
