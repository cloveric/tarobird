//! The words for `/timeout`.
use tb_engine_api::{Engine, Locale};

use crate::text::host_t;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeTimeoutAction {
    Status,
    On,
    Off,
}

pub fn render_runtime_timeout_message(engine: Option<Engine>, enabled: bool, action: RuntimeTimeoutAction, locale: Locale) -> String {
    let message = render_engine_timeout_message(engine, enabled, action, locale);
    if enabled {
        return message;
    }
    message + &host_t(locale, " Agent Bus 委托仍受独立的请求时限约束（默认 30 分钟；crew 分阶段设置），此开关不会更改请求时限。", &[])
}

fn render_engine_timeout_message(engine: Option<Engine>, enabled: bool, action: RuntimeTimeoutAction, locale: Locale) -> String {
    let custom = host_t(locale, "自定义 ACP Agent", &[]);
    let name = match engine {
        Some(Engine::Opencode) => "OpenCode",
        Some(Engine::Omp) => "oh-my-pi (omp)",
        Some(Engine::Pi) => "Pi",
        Some(Engine::Deepseek) => "DeepSeek Harness",
        Some(Engine::Claude) => "Claude",
        Some(Engine::Kimi) => "Kimi ACP",
        Some(Engine::Antigravity) => "Antigravity",
        Some(Engine::CustomAcp) => &custom,
        Some(Engine::Codex) | None => "Codex",
    };
    let safeguards = match engine {
        Some(Engine::Claude | Engine::Pi | Engine::Omp) => "30 分钟静默看门狗（本身无硬上限）",
        Some(Engine::Antigravity) => "30 分钟静默看门狗（活跃普通回合无 6 小时硬上限；Swarm 保留独立 6 小时生命周期上限，agy 保留 7 天原生安全上限）",
        Some(Engine::Deepseek) => "6 小时硬上限和 30 分钟静默看门狗",
        Some(Engine::Kimi) => "60 分钟硬上限和 30 分钟静默看门狗",
        Some(Engine::CustomAcp) => "60 分钟硬上限",
        _ => "运行时硬上限和 30 分钟静默看门狗",
    };
    let safeguards = host_t(locale, safeguards, &[]);
    let (key, values): (_, &[&str]) = match (action, enabled, engine) {
        (RuntimeTimeoutAction::Status, false, Some(Engine::Antigravity)) => (
            "{0} bridge 运行时保护当前已放开；30 分钟静默看门狗已关闭（真卡死的任务不会自动恢复），但 agy 仍保留 7 天原生安全上限。用 /timeout on 恢复。",
            &[name],
        ),
        (RuntimeTimeoutAction::Status, false, Some(Engine::CustomAcp)) => {
            ("{0} 运行时保护当前已放开（60 分钟硬上限已关闭）。用 /timeout on 或 /timeout off 调整。", &[name])
        }
        (RuntimeTimeoutAction::Status, true, _) => ("{0} 运行时保护当前已启用：{1}。用 /timeout on 或 /timeout off 调整。", &[name, &safeguards]),
        (RuntimeTimeoutAction::Status, false, _) => ("{0} 运行时保护当前已放开（硬上限和静默看门狗均已关闭）。用 /timeout on 或 /timeout off 调整。", &[name]),
        (_, true, _) => ("已恢复 {0} 运行时保护：{1}。下一轮生效。", &[name, &safeguards]),
        (_, false, Some(Engine::Claude)) => {
            ("已放开 Claude 运行时限制，已关闭 30 分钟静默看门狗（Claude 本身无硬上限）；真卡死的任务不会自动恢复。下一轮生效。", &[])
        }
        (_, false, Some(Engine::Antigravity)) => (
            "已关闭 Antigravity 的 30 分钟静默看门狗（活跃普通回合原本就无 6 小时硬上限）；真卡死的任务不会自动恢复，agy 仍保留 7 天原生安全上限。下一轮生效。",
            &[],
        ),
        (_, false, Some(Engine::CustomAcp)) => ("已放开 {0} 运行时限制，已关闭 60 分钟硬上限；真卡死的任务不会自动恢复。下一轮生效。", &[name]),
        (_, false, _) => ("已放开 {0} 运行时限制，已关闭硬上限和静默看门狗；真卡死的任务不会自动恢复。下一轮生效。", &[name]),
    };
    host_t(locale, key, values)
}
