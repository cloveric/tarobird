//! The texts of `src/core/restart-command.ts`. The command itself stops the
//! conversation and asks through `card-actions.ts` and is with those.
use tb_core_api::RestartResult;
use tb_engine_api::{EngineTask, Locale};
use tb_js::re;
use tb_js::string::{head16, trim};
use tb_locale::host_t;

/// Asks whether the background tasks may be stopped with the engine.
pub fn restart_question(tasks: &[EngineTask], locale: Locale) -> String {
    let label = |task: &EngineTask| {
        let line = re!(r"[\u0000-\u001f\u007f]", "g").replace_all(&task.label, " ");
        re!(r"[\\`*_\[\]<>]", "g").replace_all(head16(trim(&line), 120), r"\$&")
    };
    let labels: Vec<String> = tasks.iter().take(10).map(label).collect();
    let remaining = tasks.len() - labels.len();
    let more = if remaining > 0 { host_t!(locale, "，另有 {0} 项，可在任务列表查看", remaining) } else { String::new() };
    host_t!(locale, "重启将中断以下后台任务：{0}{1}。是否继续？", labels.join(&host_t!(locale, "、")), more)
}

pub fn restart_reply(outcome: RestartResult, locale: Locale, stop_requested: bool) -> String {
    match outcome {
        RestartResult::Closed => host_t!(locale, "旧进程已结束，会话已保留，下次发消息时启动。"),
        RestartResult::NotRunning => host_t!(locale, "当前没有在运行的引擎进程。会话已保留，下次发消息时启动。"),
        RestartResult::NoSession => host_t!(locale, "这个对话还没有已保存的引擎会话，无需重启。"),
        RestartResult::Unsupported => host_t!(locale, "当前引擎或运行模式暂不支持 /restart。"),
        RestartResult::BindingChanged => host_t!(locale, "会话选择已变更或尚未生效。请在选择生效后重试 /restart。"),
        RestartResult::SharedSession => host_t!(locale, "这个引擎会话由多个对话使用，无法在这里单独重启。"),
        RestartResult::Busy => host_t!(locale, "当前会话有另一项会话操作，请等它结束后再试。"),
        RestartResult::Cancelled => host_t!(locale, "已取消重启。"),
        RestartResult::Failed if !stop_requested => host_t!(locale, "暂时无法核对会话或后台任务，本次未开始关闭引擎。可重试 /restart。"),
        // An unexpected failure after the stop started has the same uncertain outcome.
        RestartResult::Failed | RestartResult::ExitUnconfirmed => {
            host_t!(locale, "未能确认旧引擎进程已退出。会话已保留，可重试 /restart。")
        }
    }
}
