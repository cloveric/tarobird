//! `src/core/shared/antigravity-commands.ts`
use tb_engine_api::Locale;
use tb_js::re;
use tb_js::string::trim;
use tb_locale::is_chinese_locale;

/// The request behind `/automation`. The command exists only in the Antigravity
/// desktop app (a sidecar scheduler; it maps to TaroBird `/cron`) and cannot run
/// natively over headless ACP/print.
///
/// `/swarm` and `/swarm board` are handled directly by the Antigravity ACP
/// runtime and TaroBird's in-App Swarm Board, so they are NOT intercepted here.
pub fn parse_antigravity_local_command(text: &str) -> Option<String> {
    let pattern = re!(r"^\/automation(?:@[a-z0-9_.-]+)?(?:\s+([\s\S]*))?$", "i");
    pattern.exec(trim(text)).map(|found| trim(found.at(1)).to_owned())
}

/// The command name and the answer.
pub fn render_antigravity_local_command_reply(request: &str, locale: Locale) -> (&'static str, String) {
    let chinese = is_chinese_locale(locale);
    let sample = match request {
        "" if chinese => "汇总今日待办与进展",
        "" => "Summarize unread updates",
        request => request,
    };
    let markdown = if chinese {
        [
            "**定时自动化（`/automation`）**",
            "",
            "Antigravity 内置的 `/automation` 侧车调度仅在 Antigravity 桌面端应用中运行，ACP 协议未对外开放该命令。",
            "",
            "在 TaroBird 中可直接使用原生持久化定时任务（由 Host 自动按时执行，无需保持对话打开）：",
            &format!("- **TaroBird 定时任务（推荐）**：发送 `/cron add 0 9 * * * {sample}`（查看现有任务用 `/cron list`），或直接在 App 的「定时任务」面板创建与启停。"),
            &format!("- **当前会话内定时**：发送 `/schedule {sample}` 使用 Antigravity 原生会话内定时器。"),
        ]
        .join("\n")
    } else {
        [
            "**Scheduled Automations (`/automation`)**",
            "",
            "Antigravity's built-in `/automation` sidecar runs only inside the Antigravity desktop app and is not exposed over ACP.",
            "",
            "In TaroBird, use native durable schedules instead (each run executes automatically on the Host without keeping a chat open):",
            &format!("- **TaroBird recurring schedule**: send `/cron add 0 9 * * * {sample}` (or `/cron list` to view existing jobs), or open the App's **Schedules** panel."),
            &format!("- **In-session Antigravity timer**: send `/schedule {sample}` for a timer inside this active session."),
        ]
        .join("\n")
    };
    ("/automation", markdown)
}
