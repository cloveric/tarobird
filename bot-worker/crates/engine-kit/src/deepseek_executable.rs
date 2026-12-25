//! `src/runtime/deepseek-executable.ts`
use crate::engine_process::{absolute_location, scan_engine_executable, unquote};
use crate::env::{Env, Platform};
use crate::executable_scan::{Disk, Files};
use crate::paths::WIN32;

/// An explicitly configured but missing program must not select another CLI.
pub fn deepseek_executable_override(env: &Env, platform: Platform) -> Option<String> {
    env.lookup("DSH_EXECUTABLE", platform).filter(|value| !value.is_empty()).map(unquote)
}

/// Shared default selection for launch, availability, settings and Doctor.
/// Only inspects files; never runs a candidate, modifies `PATH` or stores an
/// override. Discovery on Unix belongs to the existing `PATH`/manager setup.
pub fn resolve_deepseek_executable(env: &Env, platform: Platform) -> String {
    resolve_deepseek_executable_in(&Disk, env, platform)
}

pub fn resolve_deepseek_executable_in(files: &dyn Files, env: &Env, platform: Platform) -> String {
    if let Some(explicit) = deepseek_executable_override(env, platform) {
        return explicit;
    }
    if !platform.is_windows() {
        return "dsh".to_owned();
    }
    // A root-relative path (\foo) depends on the current drive; an invalid
    // installation root never becomes a candidate in the working directory.
    let root = |key: &str, suffix: &str| match env.lookup(key, platform) {
        Some(configured) => absolute_location(Some(configured), platform).map(str::to_owned),
        None => absolute_location(env.lookup("USERPROFILE", platform), platform).map(|profile| WIN32.join(&[profile, "AppData", suffix])),
    };
    let find = |command: &str| scan_engine_executable(files, command, env, platform);
    if let Some(npm) = root("APPDATA", "Roaming").and_then(|roaming| find(&WIN32.join(&[&roaming, "npm", "dsh.cmd"]))) {
        return npm;
    }
    // A new Desktop install must not replace an already selected PATH command.
    // Consumers resolve the command when they check or start it; a relative
    // PATH result here would append its directory a second time.
    if find("dsh").is_some() {
        return "dsh".to_owned();
    }
    root("LOCALAPPDATA", "Local")
        .and_then(|local| find(&WIN32.join(&[&local, "Programs", "DeepSeek Harness", "resources", "runtime", "cli", "bin", "dsh.cmd"])))
        .unwrap_or_else(|| "dsh".to_owned())
}
