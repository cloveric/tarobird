//! `src/runtime/background-task-header.ts`
use crate::{LocaleArg, host_t};

/// Header for an out-of-band background-task notification.
///
/// It must follow the reported status: a stopped or failed task announced as
/// finished contradicts its own body and reads as a wrong answer to whatever
/// the user last asked.
pub fn render_background_task_header(locale: impl LocaleArg, status: Option<&str>) -> String {
    let key = match status.map(|status| tb_js::string::trim(status).to_lowercase()).as_deref() {
        Some("failed" | "error") => "后台任务失败",
        Some("interrupted") => "后台任务已中断",
        Some("stopped" | "cancelled" | "canceled" | "aborted") => "后台任务已停止",
        Some("done" | "completed" | "success" | "succeeded") => "后台任务完成",
        Some("running" | "in_progress") => "后台任务执行中",
        _ => "后台任务更新",
    };
    host_t(locale, key, &[])
}
