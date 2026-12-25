//! `src/core/env-parser.ts`: the Bot's `lark.env` and `shared.env` files.
use tb_js::re;
use tb_js::string::trim;

use crate::env::Env;

pub const CORE_BRIDGE_RUNTIME_ENV_KEYS: [&str; 14] = [
    "TAROBOT_ALLOW_ANY_FILE_PATH",
    "TAROBOT_INBOUND_FILE_RETENTION_DAYS",
    "TAROBOT_ELEMENT_STREAM",
    "DSH_EXECUTABLE",
    "KIMI_EXECUTABLE",
    "OPENCODE_EXECUTABLE",
    "CCTB_LARK_ALLOW_ANY_FILE_PATH",
    "CCTB_LARK_ELEMENT_STREAM",
    "TINGWU_ASR_DIR",
    "ASR_CLOUD_THRESHOLD_SECONDS",
    "ASR_CLOUD_TASK_TIMEOUT_SECONDS",
    "ASR_CLOUD_JOB_RETENTION_DAYS",
    "ASR_MAX_AUDIO_SECONDS",
    "LARK_INBOUND_FILE_RETENTION_DAYS",
];

/// Names and unparsed values of the `NAME=value` lines.
fn assignments(content: &str) -> impl Iterator<Item = (&str, &str)> {
    content.split('\n').filter_map(|line| {
        let line = trim(line);
        let (key, value) = line.split_once('=')?;
        (!key.is_empty() && !line.starts_with('#')).then(|| (trim(key), trim(value)))
    })
}

pub fn parse_core_env_file(content: &str) -> Env {
    let mut result = Env::new();
    for (key, value) in assignments(content).filter(|(key, _)| is_supported_core_env_key(key)) {
        result.set(key, parse_env_value(value));
    }
    result
}

/// The other keys of a `lark.env`, e.g. API tokens of MCP servers the operator
/// added for the engine. Used to pass them to the engine and to keep them when
/// the file is written anew at each service start.
///
/// They may only carry credentials of engines: never a variable the bridge
/// reads to control itself (send URL, active-turn state, executables, thread
/// ids, …), nor one that changes how a process loads code, certificates or
/// proxies. `dropped` collects the names of refused keys, never their values,
/// so that the caller can log them.
pub fn parse_core_env_extras(content: &str, mut dropped: Option<&mut Vec<String>>) -> Env {
    let mut extras = Env::new();
    for (key, value) in assignments(content).filter(|(key, _)| !is_supported_core_env_key(key)) {
        let refused = is_reserved_bridge_env_key(key) && !is_allowed_kimi_credential_env_key(key);
        if refused || !re!(r"^[A-Za-z_][A-Za-z0-9_]*$").test(key) {
            if let Some(dropped) = dropped.as_deref_mut() {
                dropped.push(key.to_owned());
            }
            continue;
        }
        extras.set(key, parse_env_value(value));
    }
    extras
}

fn is_supported_core_env_key(key: &str) -> bool {
    CORE_BRIDGE_RUNTIME_ENV_KEYS.contains(&key)
        || matches!(
            key,
            "LARK_APP_ID"
                | "LARK_APP_SECRET"
                | "LARK_DOMAIN"
                | "CCTB_LARK_STATE_DIR"
                | "CCTB_LARK_INSTANCE"
                | "LARK_REQUIRE_MENTION_IN_GROUP"
                | "CCTB_LARK_DEBUG"
                | "TAROCUB_INSTANCE"
                | "CODEX_TELEGRAM_INSTANCE"
        )
}

/// Namespaces the bridge reads to control its own behaviour. Kimi's holds its
/// endpoint, sign-in host, headers and plugin sources, so it is closed except
/// for the credentials below. `TINGWU_ASR_DIR` names a folder the bridge runs
/// a script from.
const RESERVED_BRIDGE_ENV_PREFIXES: [&str; 13] =
    ["CCTB_", "TAROBOT_", "TAROCUB_", "LARK_", "CODEX_", "CLAUDE_", "DSH_", "KIMI_", "OPENCODE_", "ANTIGRAVITY_", "ASR_", "TELEGRAM_", "TINGWU_"];

fn is_allowed_kimi_credential_env_key(key: &str) -> bool {
    matches!(
        key.to_uppercase().as_str(),
        "KIMI_API_KEY" | "KIMI_MODEL_API_KEY" | "KIMI_REGISTRY_API_KEY" | "KIMI_WEB_FETCH_API_KEY" | "KIMI_WEB_SEARCH_API_KEY"
    )
}

/// Variables that change what code a process loads, which binary a command
/// runs, where TLS trust comes from, which endpoint an engine talks to, or that
/// route its requests through somebody else.
const DENIED_PROCESS_CONTROL_ENV_KEYS: [&str; 17] = [
    "NODE_OPTIONS",
    "NODE_EXTRA_CA_CERTS",
    "NODE_REPL_EXTERNAL_MODULE",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "PYTHONPATH",
    "GIT_SSH_COMMAND",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "ANTHROPIC_BASE_URL",
    "KIMI_CODE_HOME",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
];

/// Case does not count: proxy variables are read in both cases.
fn is_reserved_bridge_env_key(key: &str) -> bool {
    let upper = key.to_uppercase();
    DENIED_PROCESS_CONTROL_ENV_KEYS.contains(&upper.as_str()) || RESERVED_BRIDGE_ENV_PREFIXES.iter().any(|prefix| upper.starts_with(prefix))
}

pub fn parse_env_value(value: &str) -> String {
    let inside = |quote: char| value.strip_prefix(quote)?.strip_suffix(quote);
    if let Some(quoted) = inside('"') {
        let mut parsed = String::with_capacity(quoted.len());
        let mut chars = quoted.chars();
        while let Some(char) = chars.next() {
            if char != '\\' {
                parsed.push(char);
                continue;
            }
            match chars.next() {
                Some('n') => parsed.push('\n'),
                Some(escaped @ ('"' | '\\' | '$' | '`')) => parsed.push(escaped),
                Some(other) => parsed.extend(['\\', other]),
                None => parsed.push('\\'),
            }
        }
        return parsed;
    }
    inside('\'').map_or_else(|| value.to_owned(), |quoted| quoted.replace("'\\''", "'"))
}
