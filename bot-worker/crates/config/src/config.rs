//! `src/config.ts`: where a Bot instance keeps its files, and the default
//! programs of the engines.
use tb_engine_kit::env::{Env, Platform};
use tb_engine_kit::paths::HOST;
use tb_js::string::trim;
use tb_js::{Res, bail};

use crate::instance::normalize_instance_name;
use tb_engine_kit::deepseek_executable::resolve_deepseek_executable;
use tb_engine_kit::omp_executable::resolve_omp_executable;
use tb_engine_kit::opencode_executable::resolve_opencode_executable;
use tb_engine_kit::pi_executable::resolve_pi_executable;

/// `AppConfig` of `src/types.ts`
#[derive(Clone, Debug, PartialEq)]
pub struct AppConfig {
    pub instance_name: String,
    pub telegram_bot_token: String,
    pub state_dir: String,
    pub inbox_dir: String,
    pub access_state_path: String,
    pub session_state_path: String,
    pub runtime_log_path: String,
    pub codex_executable: String,
    pub deepseek_executable: String,
    pub deepseek_home: String,
    pub kimi_executable: String,
    pub pi_executable: String,
    pub omp_executable: String,
    pub opencode_executable: String,
    pub antigravity_executable: String,
}

const HOME_REQUIRED: &str = if cfg!(windows) { "USERPROFILE or HOME is required" } else { "HOME or USERPROFILE is required" };

/// A variable of the environment; Windows finds it under any spelling.
fn variable<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
    env.lookup(name, Platform::current())
}

/// An empty first variable hides the second one, as in the original.
fn resolve_home_dir(env: &Env) -> Option<&str> {
    let (first, second) = if cfg!(windows) { ("USERPROFILE", "HOME") } else { ("HOME", "USERPROFILE") };
    variable(env, first).or_else(|| variable(env, second)).filter(|home| !home.is_empty())
}

fn normalize_executable_path(value: &str) -> String {
    let trimmed = trim(value);
    let inner = trimmed.strip_prefix('"').and_then(|rest| rest.strip_suffix('"'));
    inner.unwrap_or(trimmed).to_owned()
}

fn set<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
    variable(env, name).filter(|value| !value.is_empty())
}

fn exists(file: &str) -> bool {
    std::path::Path::new(file).exists()
}

/// The override, npm's launcher on Windows, or the bare name.
fn npm_program(env: &Env, override_name: &str, name: &str) -> String {
    if let Some(configured) = set(env, override_name) {
        return normalize_executable_path(configured);
    }
    if cfg!(windows) {
        let profile = || set(env, "USERPROFILE").map(|profile| HOST.join(&[profile, "AppData", "Roaming"]));
        if let Some(app_data) = variable(env, "APPDATA").map(str::to_owned).or_else(profile).filter(|path| !path.is_empty()) {
            let shims = [".cmd", ".ps1"].map(|extension| HOST.join(&[&app_data, "npm", &format!("{name}{extension}")]));
            if let Some(shim) = shims.into_iter().find(|file| exists(file)) {
                return shim;
            }
        }
    }
    name.to_owned()
}

pub fn resolve_default_codex_executable(env: &Env) -> String {
    npm_program(env, "CODEX_EXECUTABLE", "codex")
}

pub fn resolve_default_antigravity_executable(env: &Env) -> String {
    npm_program(env, "ANTIGRAVITY_EXECUTABLE", "agy")
}

pub fn resolve_default_kimi_executable(env: &Env) -> String {
    if let Some(configured) = set(env, "KIMI_EXECUTABLE") {
        return normalize_executable_path(configured);
    }
    let installed = resolve_home_dir(env).map(|home| HOST.join(&[home, ".kimi-code", "bin", if cfg!(windows) { "kimi.exe" } else { "kimi" }]));
    installed.filter(|file| exists(file)).unwrap_or_else(|| "kimi".to_owned())
}

pub fn resolve_deep_seek_home(env: &Env) -> Res<String> {
    if let Some(home) = variable(env, "DSH_HOME").filter(|home| !trim(home).is_empty()) {
        return Ok(normalize_executable_path(home));
    }
    // `resolveHomeDir(env) ?? os.homedir()`: only a missing variable falls back.
    let home = match (variable(env, "HOME"), variable(env, "USERPROFILE")) {
        (None, None) => tb_js::path::home(),
        _ => resolve_home_dir(env).unwrap_or_default().to_owned(),
    };
    if home.is_empty() {
        bail!("{HOME_REQUIRED}");
    }
    Ok(HOST.join(&[&home, ".dsh"]))
}

pub fn join_state_path(base: &str, segment: &str) -> String {
    HOST.join(&[base, segment])
}

pub fn resolve_instance_state_dir(env: &Env) -> Res<String> {
    let instance_name = resolve_instance_name(env, "default")?;
    if let Some(dir) = set(env, "TAROBOT_STATE_DIR").or_else(|| set(env, "CODEX_TELEGRAM_STATE_DIR")) {
        return Ok(dir.to_owned());
    }
    match resolve_home_dir(env) {
        Some(home) => Ok(HOST.join(&[home, ".cctb", &instance_name])),
        None => bail!("{HOME_REQUIRED}"),
    }
}

pub fn resolve_instance_name(env: &Env, fallback: &str) -> Res<String> {
    let named = ["TAROBOT_INSTANCE", "TAROCUB_INSTANCE", "CODEX_TELEGRAM_INSTANCE"].iter().find_map(|name| variable(env, name));
    normalize_instance_name(Some(named.unwrap_or(fallback)))
}

pub fn resolve_config(env: &Env) -> Res<AppConfig> {
    match set(env, "TELEGRAM_BOT_TOKEN") {
        Some(token) => resolve_base_config(env, token),
        None => bail!("TELEGRAM_BOT_TOKEN is required"),
    }
}

pub fn resolve_bridge_config(env: &Env) -> Res<AppConfig> {
    resolve_base_config(env, variable(env, "TELEGRAM_BOT_TOKEN").unwrap_or(""))
}

fn resolve_base_config(env: &Env, telegram_bot_token: &str) -> Res<AppConfig> {
    let platform = Platform::current();
    let instance_name = resolve_instance_name(env, "default")?;
    let state_dir = resolve_instance_state_dir(env)?;
    Ok(AppConfig {
        instance_name,
        telegram_bot_token: telegram_bot_token.to_owned(),
        inbox_dir: join_state_path(&state_dir, "inbox"),
        access_state_path: join_state_path(&state_dir, "access.json"),
        session_state_path: join_state_path(&state_dir, "session.json"),
        runtime_log_path: join_state_path(&state_dir, "runtime.log"),
        state_dir,
        codex_executable: resolve_default_codex_executable(env),
        deepseek_executable: resolve_deepseek_executable(env, platform),
        deepseek_home: resolve_deep_seek_home(env)?,
        kimi_executable: resolve_default_kimi_executable(env),
        pi_executable: resolve_pi_executable(env, platform),
        omp_executable: resolve_omp_executable(env, platform),
        opencode_executable: resolve_opencode_executable(env, platform),
        antigravity_executable: resolve_default_antigravity_executable(env),
    })
}
