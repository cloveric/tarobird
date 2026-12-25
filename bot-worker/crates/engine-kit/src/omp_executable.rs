//! `src/runtime/omp-executable.ts`
use tb_js::{re, string::trim};

use crate::engine_process::{absolute_location, resolve_launch_command, scan_engine_executable, unquote};
use crate::env::{Env, Platform};
use crate::executable_scan::{Disk, Files};
use crate::paths::{self, HOST};
use crate::pi_executable::expand_pi_path;

/// `env[name]?.trim()`, where an empty value counts as none.
pub(crate) fn trimmed<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
    env.get(name).map(trim).filter(|value| !value.is_empty())
}

/// `~` and `file://` expanded, then made absolute from `cwd` or the process's
/// own directory.
pub(crate) fn resolve_dir(raw: &str, home_dir: &str, cwd: Option<&str>) -> String {
    let expanded = expand_pi_path(raw, home_dir);
    match cwd.filter(|cwd| !cwd.is_empty()) {
        Some(cwd) => HOST.resolve(&[cwd, &expanded]),
        None => HOST.resolve(&[&expanded]),
    }
}

/// Oh-my-pi's active agent directory, matching upstream `dirs.ts`:
/// - named profile (`OMP_PROFILE`): `<ompRoot>/profiles/<profile>/agent`, which
///   goes before `PI_CODING_AGENT_DIR`;
/// - default profile: `PI_CODING_AGENT_DIR` if set, else `<ompRoot>/agent`,
///   where `<ompRoot>` is `PI_CONFIG_DIR` / `OMP_CONFIG_DIR` or `~/.omp`.
///
/// `home_dir` is `tb_js::path::home()` unless a caller has its own.
pub fn omp_agent_dir(env: &Env, home_dir: &str, cwd: Option<&str>) -> String {
    let base = trimmed(env, "PI_CONFIG_DIR").or_else(|| trimmed(env, "OMP_CONFIG_DIR"));
    let base_root = base.map_or_else(|| HOST.join(&[home_dir, ".omp"]), |raw| resolve_dir(raw, home_dir, cwd));
    if let Some(profile) = trimmed(env, "OMP_PROFILE")
        && re!(r"^[A-Za-z0-9._-]{1,64}$").test(profile)
        && !profile.contains("..")
    {
        return HOST.join(&[&base_root, "profiles", profile, "agent"]);
    }
    if let Some(agent) = trimmed(env, "PI_CODING_AGENT_DIR") {
        return resolve_dir(agent, home_dir, cwd);
    }
    HOST.join(&[&base_root, "agent"])
}

/// The files omp reads its models, sign-ins and settings from, for one workspace.
pub fn omp_state_files(env: &Env, home_dir: &str, cwd: Option<&str>) -> Vec<String> {
    let agent = omp_agent_dir(env, home_dir, cwd);
    let own = ["auth.json", "settings.json", "models.json", "models.yml", "config.yml"].map(|name| HOST.join(&[&agent, name]));
    let project = cwd.into_iter().flat_map(|cwd| ["settings.json", "models.yml", "config.yml"].map(|name| HOST.join(&[cwd, ".omp", name])));
    own.into_iter().chain(project).collect()
}

/// `<ompAgentDir>/sessions`
pub fn omp_native_sessions_dir(env: &Env, home_dir: &str, cwd: Option<&str>) -> String {
    HOST.join(&[&omp_agent_dir(env, home_dir, cwd), "sessions"])
}

/// The file an `omp` launch runs, found like Pi's.
pub fn resolve_omp_launch_command(command: &str, env: &Env, platform: Platform) -> Option<String> {
    resolve_launch_command(&Disk, command, env, platform)
}

/// The places package managers link programs to on each system.
pub(crate) fn system_bin_dirs(platform: Platform) -> &'static [&'static str] {
    match platform {
        Platform::Darwin => &["/opt/homebrew/bin", "/usr/local/bin"],
        Platform::Linux => &[concat!("/home", "/linuxbrew/.linuxbrew/bin"), "/usr/local/bin", "/snap/bin", "/var/lib/snapd/snap/bin"],
        Platform::Win32 => &[],
        Platform::Other => &["/usr/local/bin"],
    }
}

/// Shared by launch, Doctor, Host engine settings and availability checks.
/// Covers oh-my-pi's official install paths: the `OMP_EXECUTABLE` override,
/// `PATH`, bun's global installs, omp.sh, Homebrew and npm on Windows.
pub fn resolve_omp_executable(env: &Env, platform: Platform) -> String {
    resolve_omp_executable_in(&Disk, env, platform)
}

pub fn resolve_omp_executable_in(files: &dyn Files, env: &Env, platform: Platform) -> String {
    let (windows, p) = (platform.is_windows(), paths::of(platform));
    if let Some(explicit) = env.lookup("OMP_EXECUTABLE", platform).filter(|value| !value.is_empty()) {
        return unquote(explicit);
    }
    let runs = |command: &str| scan_engine_executable(files, command, env, platform).is_some();
    if runs("omp") {
        return "omp".to_owned();
    }
    let place = |key: &str| absolute_location(env.lookup(key, platform), platform);
    let home = place(if windows { "USERPROFILE" } else { "HOME" });
    let mut dirs = Vec::new();
    if let Some(bun) = place("BUN_INSTALL") {
        dirs.push(p.join(&[bun, "bin"]));
    }
    if let Some(home) = home {
        dirs.extend([".bun", ".local", ".omp"].map(|folder| p.join(&[home, folder, "bin"])));
    }
    dirs.extend(system_bin_dirs(platform).iter().map(|dir| (*dir).to_owned()));
    if windows && let Some(roaming) = place("APPDATA").map(str::to_owned).or_else(|| Some(p.join(&[home?, "AppData", "Roaming"]))) {
        dirs.push(p.join(&[&roaming, "npm"]));
    }
    let names: &[&str] = if windows { &["omp.exe", "omp.cmd", "omp.ps1"] } else { &["omp"] };
    dirs.iter().flat_map(|dir| names.iter().map(|name| p.join(&[dir, name]))).find(|candidate| runs(candidate)).unwrap_or_else(|| "omp".to_owned())
}
