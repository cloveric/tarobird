//! `src/codex/antigravity-acp-support.ts`: which `agy` is installed, and what
//! this version can do.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_kit::child::{SpawnOptions, Stdio};
use tb_engine_kit::engine_process::spawn_engine;
use tb_engine_kit::env::{Env, Platform};
use tb_engine_kit::paths::HOST;
use tb_engine_kit::{Signal, TextTail};
use tb_js::string::trim;
use tb_js::{Deferred, re, timer};

const VERSION_PROBE_TIMEOUT_MS: u64 = 3_000;

/// Resolves the configured `agy` executable from `ANTIGRAVITY_EXECUTABLE` (stripping surrounding quotes) or default locations.
pub fn resolve_antigravity_executable(env: &Env) -> String {
    let platform = Platform::current();
    if let Some(configured) = env.lookup("ANTIGRAVITY_EXECUTABLE", platform).map(trim).filter(|configured| !configured.is_empty()) {
        let inner = configured.strip_prefix('"').and_then(|rest| rest.strip_suffix('"'));
        return inner.unwrap_or(configured).to_owned();
    }
    if platform.is_windows() {
        let profile = || env.lookup("USERPROFILE", platform).filter(|profile| !profile.is_empty()).map(|profile| HOST.join(&[profile, "AppData", "Roaming"]));
        let app_data = env.lookup("APPDATA", platform).map(str::to_owned).or_else(profile).filter(|path| !path.is_empty());
        let shims = app_data.into_iter().flat_map(|root| ["agy.cmd", "agy.ps1"].map(|name| HOST.join(&[&root, "npm", name])));
        if let Some(shim) = shims.into_iter().find(|file| std::path::Path::new(file).exists()) {
            return shim;
        }
    }
    "agy".to_owned()
}

fn parse_antigravity_version(output: &str) -> Option<(u64, u64, u64)> {
    let found = re!(r"\bv?(\d+)\.(\d+)\.(\d+)(?:[-+][^\s]*)?\b").exec(trim(output))?;
    let part = |index: usize| found.at(index).parse::<u64>().ok().filter(|part| *part < 1 << 53);
    Some((part(1)?, part(2)?, part(3)?))
}

/// Whether this version of `agy` can run a Bot through `agy acp`. The server exists since 1.5.0; the adapter
/// relies on two fixes of 1.5.10: what the agent does after a turn has ended reaches the client, and closing a
/// session ends its background work.
pub fn antigravity_version_supports_acp(version_output: &str) -> bool {
    parse_antigravity_version(version_output).is_some_and(|version| version >= (1, 5, 10))
}

/// Whether this version of `agy` includes `/swarm` mode (added in 1.5.5).
pub fn antigravity_version_supports_swarm(version_output: &str) -> bool {
    parse_antigravity_version(version_output).is_some_and(|version| version >= (1, 5, 5))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionProbeStatus {
    Supported,
    TimedOut,
    Unavailable,
    Unsupported,
}

/// Apply TaroBird's default Antigravity child environment without overriding
/// explicit user settings. On Windows, agy's internal background auto-updater
/// (`agy --bg-updater` -> `agy --version`) launches console children without
/// CREATE_NO_WINDOW and flashes a console window even when TaroBird spawns
/// `agy` with `windowsHide: true`. agy only honours the exact value "true"
/// (checked on agy 1.5.29: "1", "TRUE", "yes" and "on" still start
/// `--bg-updater`).
pub fn apply_antigravity_child_env(env: &Env, platform: Platform) -> Env {
    let mut next = env.clone();
    next.remove("TELEGRAM_BOT_TOKEN");
    if !next.has("AGY_CLI_HIDE_ACCOUNT_INFO") {
        next.set("AGY_CLI_HIDE_ACCOUNT_INFO", "1");
    }
    if platform.is_windows() && !next.has("AGY_CLI_DISABLE_AUTO_UPDATE") {
        next.set("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    }
    next
}

async fn probe_antigravity_version(executable: &str, env: &Env, check: fn(&str) -> bool) -> VersionProbeStatus {
    let options = SpawnOptions {
        stdio: vec![Stdio::Ignore, Stdio::Pipe, Stdio::Pipe],
        env: Some(apply_antigravity_child_env(env, Platform::current())),
        windows_hide: true,
        ..SpawnOptions::default()
    };
    let Ok(child) = spawn_engine(executable, &["--version"], options) else { return VersionProbeStatus::Unavailable };
    let done: Deferred<VersionProbeStatus> = Deferred::new();
    let (slow, expired) = (child.clone(), done.clone());
    let _timer = timer::set_timeout(VERSION_PROBE_TIMEOUT_MS, move || {
        slow.kill(Signal::SIGKILL);
        expired.resolve(VersionProbeStatus::TimedOut);
    });
    let output = Rc::new(RefCell::new(TextTail::new(4_096)));
    let (failed, closed, printed) = (done.clone(), done.clone(), output.clone());
    child.stdout().on_data(move |chunk| output.borrow_mut().push(chunk));
    child.on_error(move |_| _ = failed.resolve(VersionProbeStatus::Unavailable));
    child.on_close(move |exit| {
        closed.resolve(match exit.code {
            Some(0) if check(printed.borrow().text()) => VersionProbeStatus::Supported,
            Some(0) => VersionProbeStatus::Unsupported,
            _ => VersionProbeStatus::Unavailable,
        });
    });
    done.promise().await.unwrap_or(VersionProbeStatus::Unavailable)
}

pub async fn probe_antigravity_acp_version(executable: &str, env: &Env) -> VersionProbeStatus {
    probe_antigravity_version(executable, env, antigravity_version_supports_acp).await
}

/// Checks whether the installed `agy` CLI version supports `/swarm` (>= 1.5.5).
pub async fn antigravity_supports_swarm(executable: &str, env: &Env) -> bool {
    probe_antigravity_version(executable, env, antigravity_version_supports_swarm).await == VersionProbeStatus::Supported
}
