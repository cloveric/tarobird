//! `src/runtime/pi-executable.ts`, with `expandPiPath` of
//! `src/codex/pi-session-store.ts`.
use tb_js::{re, string::decode_uri_component};

use crate::engine_process::{absolute_location, resolve_launch_command, scan_engine_executable, unquote};
use crate::env::{Env, Platform};
use crate::executable_scan::{Disk, Files};
use crate::paths;

/// The file a Pi launch runs. A bare name is resolved through absolute `PATH`
/// directories only, or not at all; it is never left to the platform search,
/// which on Windows looks in the workspace first. An explicit path is the
/// owner's setting and is returned unchanged.
pub fn resolve_pi_launch_command(command: &str, env: &Env, platform: Platform) -> Option<String> {
    resolve_launch_command(&Disk, command, env, platform)
}

/// Shared by launch, Doctor, settings and availability. Prefers the user's
/// selection; only looks at known installer paths, never runs candidates.
pub fn resolve_pi_executable(env: &Env, platform: Platform) -> String {
    resolve_pi_executable_in(&Disk, env, platform)
}

pub fn resolve_pi_executable_in(files: &dyn Files, env: &Env, platform: Platform) -> String {
    let (windows, p) = (platform.is_windows(), paths::of(platform));
    if let Some(explicit) = env.lookup("PI_EXECUTABLE", platform).filter(|value| !value.is_empty()) {
        return unquote(explicit);
    }
    let runs = |command: &str| scan_engine_executable(files, command, env, platform).is_some();
    if runs("pi") {
        return "pi".to_owned();
    }
    let place = |key: &str| absolute_location(env.lookup(key, platform), platform).map(str::to_owned);
    let home = place(if windows { "USERPROFILE" } else { "HOME" });
    let under_home = |parts: [&str; 2]| home.as_deref().map(|home| p.join(&[home, parts[0], parts[1]]));
    let mut candidates = Vec::new();
    if windows && let Some(roaming) = place("APPDATA").or_else(|| under_home(["AppData", "Roaming"])) {
        candidates.push(p.join(&[&roaming, "npm", "pi.cmd"]));
    }
    if let Some(agent) = place("PI_CODING_AGENT_DIR").or_else(|| under_home([".pi", "agent"])) {
        candidates.push(p.join(&[&agent, "bin", if windows { "pi.cmd" } else { "pi" }]));
    }
    candidates.into_iter().find(|file| runs(file)).unwrap_or_else(|| "pi".to_owned())
}

/// Pi's `normalizePath` for a configured directory: `~`, `~/…` (and `~\…` on
/// Windows) and `file://` URLs. Anything else, relative paths included, is
/// left as written.
pub fn expand_pi_path(value: &str, home_dir: &str) -> String {
    expand_pi_path_on(value, home_dir, Platform::current())
}

pub fn expand_pi_path_on(value: &str, home_dir: &str, platform: Platform) -> String {
    let windows = platform.is_windows();
    // Pi also accepts Git Bash, Cygwin and WSL drive paths on Windows.
    if windows
        && value.starts_with('/')
        && !value.starts_with("//")
        && !value.contains('\\')
        && let Some(path) = shell_drive_path(value)
    {
        return path;
    }
    if value == "~" {
        return home_dir.to_owned();
    }
    if let Some(rest) = value.strip_prefix("~/").or_else(|| value.strip_prefix("~\\").filter(|_| windows)) {
        return paths::of(platform).join(&[home_dir, rest]);
    }
    if value.starts_with("file://")
        && let Some(path) = file_url_to_path(value, windows)
    {
        return path;
    }
    value.to_owned()
}

/// `/c/x`, `/mnt/c/x` or `/cygdrive/c/x` as `C:\x`.
fn shell_drive_path(value: &str) -> Option<String> {
    let found = re!(r"^/(?:mnt/|cygdrive/)?([a-z])(?:/(.*))?$", "i").exec(value)?;
    Some(format!("{}:\\{}", found.at(1).to_ascii_uppercase(), found.at(2).replace('/', "\\")))
}

/// Node's `fileURLToPath`, `None` where it throws.
fn file_url_to_path(value: &str, windows: bool) -> Option<String> {
    let url = url::Url::parse(value).ok()?;
    let host = url.host_str().unwrap_or("");
    let raw = url.path();
    let encoded = raw.to_ascii_lowercase();
    if encoded.contains("%2f") || (windows && encoded.contains("%5c")) {
        return None;
    }
    if !windows {
        return if host.is_empty() { decode_uri_component(raw) } else { None };
    }
    let path = decode_uri_component(&raw.replace('/', "\\"))?;
    if !host.is_empty() {
        return Some(format!("\\\\{host}{path}"));
    }
    let bytes = path.as_bytes();
    let drive = bytes.get(1).is_some_and(u8::is_ascii_alphabetic) && bytes.get(2) == Some(&b':');
    drive.then(|| path[1..].to_owned())
}
