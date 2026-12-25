//! `/bg`: the processes of this Bot.
use std::rc::Rc;

use tb_engine_api::Locale;
use tb_engine_kit::background_processes::{
    InstanceGroupProcess, KillOutcome, ProcessRole, kill_instance_group_orphans, kill_instance_group_process, list_instance_process_group,
};
use tb_js::Res;
use tb_js::promise::LocalFuture;
use tb_js::string::{head16, len16};
use tb_locale::host_t;

use super::parse::{BgCommand, parse_core_bg_command, pid_text};

/// The process group, so that tests need no real processes.
pub(super) trait ProcessGroup {
    fn list(&self) -> LocalFuture<'static, Res<Option<Vec<InstanceGroupProcess>>>>;
    fn kill(&self, pid: u32) -> LocalFuture<'static, Res<KillOutcome>>;
    fn kill_orphans(&self) -> LocalFuture<'static, Res<Option<Vec<u32>>>>;
}

struct OwnGroup;

impl ProcessGroup for OwnGroup {
    fn list(&self) -> LocalFuture<'static, Res<Option<Vec<InstanceGroupProcess>>>> {
        Box::pin(list_instance_process_group())
    }
    fn kill(&self, pid: u32) -> LocalFuture<'static, Res<KillOutcome>> {
        Box::pin(kill_instance_group_process(pid))
    }
    fn kill_orphans(&self) -> LocalFuture<'static, Res<Option<Vec<u32>>>> {
        Box::pin(kill_instance_group_orphans())
    }
}

/// Pre-queue `/bg` entrypoint: instance-scoped background-process control that must
/// run independently of the conversation session (like /stop), so it is dispatched
/// ahead of the chat queue rather than inside the queued-turn path. Returns the reply
/// text, or `None` when the text is not a `/bg` command.
pub async fn handle_core_bg_command_text(text: &str, locale: Locale) -> Res<Option<String>> {
    answer(text, locale, Rc::new(OwnGroup)).await
}

pub(super) async fn answer(text: &str, locale: Locale, group: Rc<dyn ProcessGroup>) -> Res<Option<String>> {
    let unsupported = || host_t!(locale, "当前平台暂不支持 /bg。");
    let answer = match parse_core_bg_command(text) {
        None => return Ok(None),
        Some(BgCommand::Usage) => {
            host_t!(locale, "用法：`/bg`（列出本实例的引擎/后台进程）· `/bg kill <pid>` 停掉指定进程树 · `/bg killall` 清掉所有孤儿后台进程")
        }
        Some(BgCommand::Kill(pid)) => {
            let outcome = match pid_in_range(pid) {
                Some(pid) => group.kill(pid).await?,
                None if cfg!(windows) => KillOutcome::Unsupported,
                None => KillOutcome::NotInGroup,
            };
            match outcome {
                KillOutcome::Killed => host_t!(locale, "已停止进程树 pid={0} ✓", pid_text(pid)),
                KillOutcome::NotInGroup => host_t!(locale, "pid={0} 不在本实例的进程组里（可能已退出）。先用 /bg 看列表。", pid_text(pid)),
                KillOutcome::IsService => host_t!(locale, "那是服务进程本体，不能从这里杀。"),
                KillOutcome::Unsupported => unsupported(),
            }
        }
        Some(BgCommand::KillAll) => match group.kill_orphans().await? {
            None => unsupported(),
            Some(killed) if killed.is_empty() => host_t!(locale, "没有孤儿后台进程，干净的 ✨"),
            Some(killed) => {
                let pids: Vec<String> = killed.iter().map(u32::to_string).collect();
                host_t!(locale, "已清理 {0} 个孤儿进程树：{1}", killed.len(), pids.join(", "))
            }
        },
        Some(BgCommand::List) => match group.list().await? {
            None => unsupported(),
            Some(group) if group.is_empty() => host_t!(locale, "本实例没有任何引擎/后台进程在跑。"),
            Some(group) => render_group(&group, locale),
        },
    };
    Ok(Some(answer))
}

/// No process has a number outside this range.
fn pid_in_range(pid: f64) -> Option<u32> {
    (pid <= f64::from(u32::MAX)).then_some(pid as u32)
}

fn render_group(group: &[InstanceGroupProcess], locale: Locale) -> String {
    let mut lines = vec![host_t!(locale, "**本实例进程组**（服务本体除外，按内存排序）")];
    lines.extend(group.iter().take(15).map(|process| {
        let command = if len16(&process.command) > 70 { format!("{}...", head16(&process.command, 67)) } else { process.command.clone() };
        let line = match process.role {
            ProcessRole::Engine => "- `{0}` · 引擎 · {1}MB · {2} · {3}",
            ProcessRole::Child => "- `{0}` · 子进程 · {1}MB · {2} · {3}",
            ProcessRole::Orphan => "- `{0}` · 孤儿 · {1}MB · {2} · {3}",
        };
        host_t!(locale, line, process.pid, process.rss_mb, &process.etime, command)
    }));
    if group.len() > 15 {
        lines.push(host_t!(locale, "…共 {0} 个，仅显示前 15", group.len()));
    }
    lines.push(String::new());
    lines.push(host_t!(locale, "停止：`/bg kill <pid>` · 清理孤儿：`/bg killall`（孤儿 = 任务结束后仍残留的后台进程）"));
    lines.join("\n")
}
