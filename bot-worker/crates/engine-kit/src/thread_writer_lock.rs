//! `src/codex/thread-writer-lock.ts`: names the process that holds a thread's
//! writer lock when Codex says "thread <id> already has an active writer".
//!
//! Codex takes an advisory lock on `<CODEX_HOME>/thread-writer-locks/<id>.lock`.
//! It lives in the holding process, not on disk, so a conflict with another
//! application (the ChatGPT desktop app keeps the lock of every recently viewed
//! thread) survives any number of worker restarts. Everything here is
//! best-effort and read-only: it never takes the lock, and a failed probe
//! becomes "unknown holder".
use tb_js::{re, string::trim};

use crate::child::{ExecFn, ExecOptions, exec_fn};
use crate::env::Env;
use crate::paths::HOST;

const LOCK_DIR: &str = "thread-writer-locks";
const PROBE_TIMEOUT_MS: u64 = 3000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadWriterLockHolder {
    pub pid: u32,
    /// Command line of the holding process, when readable.
    pub command: Option<String>,
    /// Whether the holder is this worker's own app-server.
    pub is_own_child: bool,
    pub app_label: Option<&'static str>,
}

pub fn resolve_thread_writer_lock_path(codex_home: &str, thread_id: &str) -> String {
    HOST.join(&[codex_home, LOCK_DIR, &format!("{thread_id}.lock")])
}

pub fn resolve_codex_home(engine_home_path: Option<&str>, env: &Env) -> String {
    engine_home_path
        .filter(|path| !path.is_empty())
        .or_else(|| env.get("CODEX_HOME").filter(|path| !path.is_empty()))
        .map_or_else(|| HOST.join(&[&tb_js::path::home(), ".codex"]), str::to_owned)
}

/// Name of a known lock holder for people.
pub fn describe_lock_holder_app(command: &str) -> Option<&'static str> {
    if re!(r"ChatGPT\.app", "i").test(command) {
        Some("ChatGPT 桌面应用")
    } else if re!(r"Codex\.app|Codex \(Service\)", "i").test(command) {
        Some("Codex 桌面应用")
    } else if re!(r"\bcodex\b.*\bapp-server\b", "i").test(command) {
        Some("另一个 Codex app-server")
    } else if re!(r"\bcodex\b", "i").test(command) {
        Some("另一个 Codex 进程")
    } else {
        None
    }
}

/// `None` when there is no lock file, nothing holds it, or it cannot be asked
/// (`lsof` missing, Windows, no permission). `exec` replaces the real tools in
/// tests.
pub async fn find_thread_writer_lock_holder(codex_home: &str, thread_id: &str, own_pid: Option<u32>, exec: Option<ExecFn>) -> Option<ThreadWriterLockHolder> {
    if cfg!(windows) {
        return None;
    }
    let exec = exec.unwrap_or_else(exec_fn);
    let run = async |file: &str, args: &[&str]| exec(file, args, ExecOptions { timeout_ms: Some(PROBE_TIMEOUT_MS), ..Default::default() }).result.await.ok();
    // -t: process ids only, one per line. Exit code 1 simply means "no holder".
    let listed = run("lsof", &["-t", &resolve_thread_writer_lock_path(codex_home, thread_id)]).await?.stdout;
    let pids: Vec<u32> = listed.split('\n').filter_map(leading_number).collect();
    // Prefer a holder that is not our own child: that is the actionable one.
    let pid = *pids.iter().find(|pid| Some(**pid) != own_pid).or(pids.first())?;
    let command = run("ps", &["-p", &pid.to_string(), "-o", "args="]).await.map(|output| trim(&output.stdout).to_owned()).filter(|args| !args.is_empty());
    Some(ThreadWriterLockHolder { pid, is_own_child: Some(pid) == own_pid, app_label: command.as_deref().and_then(describe_lock_holder_app), command })
}

/// `Number.parseInt(line, 10)` where it gives a process id.
fn leading_number(line: &str) -> Option<u32> {
    let line = trim(line);
    let line = line.strip_prefix('+').unwrap_or(line);
    let end = line.find(|ch: char| !ch.is_ascii_digit()).unwrap_or(line.len());
    line[..end].parse().ok().filter(|pid| *pid > 0)
}

/// Explanation for the operator, added to the writer conflict.
pub fn render_thread_writer_lock_diagnosis(holder: Option<&ThreadWriterLockHolder>) -> String {
    let Some(holder) = holder else {
        return "该会话线程被占用，但未能查到占用方（锁可能刚被释放）。稍后重试，或用 /reset 换一条新线程。".to_owned();
    };
    let pid = holder.pid;
    if holder.is_own_child {
        return format!("该会话线程仍被本 bot 自己的引擎进程（pid {pid}）占用，通常是上一轮尚未结束。稍等片刻重试，或 /stop 后再发。");
    }
    let who = holder.app_label.map_or_else(|| format!("另一个进程（pid {pid}）"), str::to_owned);
    format!(
        "该会话线程的写入权被{who}占用（pid {pid}），重启本 bot 无效。\
         退出该应用即可恢复；或用 /reset 换一条新线程（会丢失该会话的 Codex 上下文）。"
    )
}
