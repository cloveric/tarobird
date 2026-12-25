//! Whether this Bot has its own web search, and with which keys.
use std::fs::OpenOptions;
use std::io::Read;

use tb_js::string::trim;
use tb_js::{Map, Value, path};

use tb_engine_kit::env::Env;
use tb_engine_kit::toml_text::parse_toml;

pub const SEARCH_CREDENTIAL_KEYS: [&str; 3] = ["BRAVE_API_KEY", "BRAVE_SEARCH_API_KEY", "TAVILY_API_KEY"];
pub const SEARCH_CREDENTIAL_FALLBACK: &str = "TAROBOT_SEARCH_CREDENTIAL_FALLBACK";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchRoutingSource {
    Env,
    CodexFallback,
    None,
}

impl SearchRoutingSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::CodexFallback => "codex-fallback",
            Self::None => "none",
        }
    }
}

#[derive(Clone, Debug)]
pub struct SearchRouting {
    pub enabled: bool,
    pub brave: bool,
    pub tavily: bool,
    pub source: SearchRoutingSource,
    /// Private child-process environment. Never serialize this into
    /// diagnostics or arguments.
    pub env: Env,
}

fn filled<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
    env.get(name).filter(|value| !value.is_empty())
}

/// Legacy native registrations remain a credential source, but disabled
/// servers and malformed, oversized or non-regular files must never enable
/// managed search.
fn codex_credentials(env: &Env) -> Option<[Option<String>; 3]> {
    const MAX_BYTES: u64 = 2 * 1024 * 1024;
    let home = match filled(env, "CODEX_HOME") {
        Some(home) => home.to_owned(),
        None => path::join(&[filled(env, "HOME").or_else(|| filled(env, "USERPROFILE"))?, ".codex"]),
    };
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let mut file = options.open(path::join(&[&home, "config.toml"])).ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file() || info.len() > MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let config = parse_toml(&String::from_utf8_lossy(&bytes)).ok()?;
    let table = |parent: &Map<String, Value>, key: &str| parent.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
    let mut found = [const { None }; 3];
    for server in table(&config, "mcp_servers").values().filter_map(Value::as_object) {
        if server.get("enabled") == Some(&Value::Bool(false)) || server.get("disabled") == Some(&Value::Bool(true)) {
            continue;
        }
        let values = table(server, "env");
        for (slot, key) in found.iter_mut().zip(SEARCH_CREDENTIAL_KEYS) {
            let value = values.get(key).and_then(Value::as_str).map(trim).filter(|value| !value.is_empty());
            *slot = slot.take().or_else(|| value.map(str::to_owned));
        }
    }
    Some(found)
}

/// `input` is the worker's merged environment. An explicit blank disables that
/// provider's legacy fallback, including Brave's alternate key name.
pub fn resolve_search_routing(input: &Env) -> SearchRouting {
    let mut env = input.clone();
    let brave_missing = input.get("BRAVE_API_KEY").is_none() && input.get("BRAVE_SEARCH_API_KEY").is_none();
    let tavily_missing = input.get("TAVILY_API_KEY").is_none();
    let mut used_fallback = false;
    if input.get(SEARCH_CREDENTIAL_FALLBACK) != Some("0") && (brave_missing || tavily_missing) {
        let fallback = codex_credentials(input).unwrap_or_default();
        for (key, value) in SEARCH_CREDENTIAL_KEYS.into_iter().zip(fallback) {
            let missing = if key == "TAVILY_API_KEY" { tavily_missing } else { brave_missing };
            if let Some(value) = value.filter(|_| missing) {
                env.set(key, value);
                used_fallback = true;
            }
        }
    }
    let configured = |key: &str| env.get(key).is_some_and(|value| !trim(value).is_empty());
    let brave = configured("BRAVE_API_KEY") || configured("BRAVE_SEARCH_API_KEY");
    let tavily = configured("TAVILY_API_KEY");
    let enabled = brave || tavily;
    let source = match (used_fallback, enabled) {
        (true, _) => SearchRoutingSource::CodexFallback,
        (false, true) => SearchRoutingSource::Env,
        (false, false) => SearchRoutingSource::None,
    };
    // DSH serializes absent keys as blanks. Resolve once before that boundary;
    // the MCP must not independently resurrect disabled credentials.
    env.set(SEARCH_CREDENTIAL_FALLBACK, "0");
    SearchRouting { enabled, brave, tavily, source, env }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Temp;

    fn fixture(text: &str) -> (Temp, Env) {
        let home = Temp::new();
        home.write(".codex/config.toml", text);
        let env = [("HOME", home.0.as_str())].into_iter().collect();
        (home, env)
    }
    const BOTH: &str = "[mcp_servers.\"web-search\".env]\nBRAVE_API_KEY=\"fixture-brave\"\nTAVILY_API_KEY=\" fixture-tavily \"";

    #[test]
    fn uses_direct_keys_first_and_keeps_explicit_blanks() {
        let env: Env = [("BRAVE_SEARCH_API_KEY", "fixture-direct"), ("TAVILY_API_KEY", "")].into_iter().collect();
        let routing = resolve_search_routing(&env);
        assert_eq!((routing.enabled, routing.brave, routing.tavily, routing.source.as_str()), (true, true, false, "env"));
        assert_eq!((routing.env.get(SEARCH_CREDENTIAL_FALLBACK), env.get(SEARCH_CREDENTIAL_FALLBACK)), (Some("0"), None));
        for key in ["BRAVE_API_KEY", "BRAVE_SEARCH_API_KEY"] {
            let (_home, mut env) = fixture(BOTH);
            env.set(key, " ");
            env.set("TAVILY_API_KEY", "");
            let routing = resolve_search_routing(&env);
            assert_eq!((routing.enabled, routing.source.as_str()), (false, "none"));
        }
    }

    #[test]
    fn missing_keys_come_from_enabled_codex_registrations_only() {
        let (_home, mut env) = fixture(BOTH);
        let routing = resolve_search_routing(&env);
        assert_eq!((routing.brave, routing.tavily, routing.source.as_str()), (true, true, "codex-fallback"));
        assert_eq!((routing.env.get("BRAVE_API_KEY"), routing.env.get("TAVILY_API_KEY")), (Some("fixture-brave"), Some("fixture-tavily")));
        env.set(SEARCH_CREDENTIAL_FALLBACK, "0");
        assert!(!resolve_search_routing(&env).enabled);
        let ignored = [
            "",
            "not valid TOML!",
            "[mcp_servers.\"web.search\"]\nenabled=false\n[mcp_servers.\"web.search\".env]\nBRAVE_API_KEY=\"disabled\"",
            "[mcp_servers.x]\ndisabled=true\nenv={BRAVE_API_KEY=\"disabled\"}",
            "[mcp_servers.x]\nenv={BRAVE_API_KEY=7, TAVILY_API_KEY=\"  \"}",
            "mcp_servers=3",
        ];
        for text in ignored {
            let (_home, env) = fixture(text);
            assert!(!resolve_search_routing(&env).enabled, "{text}");
        }
        assert!(!resolve_search_routing(&Env::new()).enabled);
    }

    #[test]
    fn debug_output_has_no_keys() {
        let env: Env = [("BRAVE_API_KEY", "fixture-secret")].into_iter().collect();
        assert!(!format!("{:?}", resolve_search_routing(&env)).contains("fixture-secret"));
    }
}
