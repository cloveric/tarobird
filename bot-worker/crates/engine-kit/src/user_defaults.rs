//! The model settings of the user's own Codex `config.toml`.
use tb_engine_api::Locale;
use tb_js::string::trim;
use tb_js::{Regex, json, re};

use crate::env::Env;
use crate::paths::HOST;
use crate::text::host_t;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexUserDefaults {
    pub config_path: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub service_tier: Option<String>,
    pub warning: Option<String>,
}

fn resolve_codex_home(env: &Env) -> String {
    match env.get("CODEX_HOME").map(trim).filter(|home| !home.is_empty()) {
        Some(home) => home.to_owned(),
        None => HOST.join(&[&tb_js::path::home(), ".codex"]),
    }
}

fn strip_inline_comment(value: &str) -> &str {
    let mut quote = None;
    let mut previous = '\0';
    for (index, char) in value.char_indices() {
        if (char == '"' || char == '\'') && previous != '\\' {
            quote = if quote == Some(char) { None } else { quote.or(Some(char)) };
        } else if char == '#' && quote.is_none() {
            return trim(&value[..index]);
        }
        previous = char;
    }
    trim(value)
}

fn parse_toml_string_literal(value: &str) -> Option<String> {
    let trimmed = strip_inline_comment(value);
    let present = |text: &str| Some(trim(text).to_owned()).filter(|text| !text.is_empty());
    if trimmed.starts_with('"') {
        return json::parse(trimmed).ok()?.as_str().and_then(present);
    }
    if trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        return present(trimmed.get(1..trimmed.len() - 1).unwrap_or_default());
    }
    present(trimmed)
}

fn read_top_level_toml_string(raw: &str, key: &str) -> Option<String> {
    let pattern = Regex::new(&format!(r"^\s*{key}\s*=\s*(.+)$"), "");
    for line in raw.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if re!(r"^\s*\[", "").test(line) {
            return None;
        }
        if let Some(found) = pattern.exec(line) {
            return parse_toml_string_literal(found.at(1));
        }
    }
    None
}

pub async fn load_codex_user_defaults(env: &Env) -> CodexUserDefaults {
    let config_path = HOST.join(&[&resolve_codex_home(env), "config.toml"]);
    match tb_js::fs::read_text(&config_path).await {
        Ok(raw) => CodexUserDefaults {
            config_path,
            model: read_top_level_toml_string(&raw, "model"),
            effort: read_top_level_toml_string(&raw, "model_reasoning_effort"),
            service_tier: read_top_level_toml_string(&raw, "service_tier"),
            warning: None,
        },
        Err(error) => CodexUserDefaults { config_path, warning: Some(error.message().to_owned()), ..CodexUserDefaults::default() },
    }
}

fn render_setting(explicit: Option<&str>, default: Option<&str>, locale: Locale) -> String {
    let set = |value: Option<&str>| value.filter(|value| !value.is_empty()).map(str::to_owned);
    match (set(explicit), set(default)) {
        (Some(explicit), _) => explicit,
        (None, Some(default)) => host_t(locale, "默认（Codex config: {0}）", &[&default]),
        (None, None) => host_t(locale, "默认", &[]),
    }
}

pub fn render_codex_model_setting(explicit_model: Option<&str>, defaults: Option<&CodexUserDefaults>, locale: Locale) -> String {
    render_setting(explicit_model, defaults.and_then(|defaults| defaults.model.as_deref()), locale)
}

pub fn render_codex_effort_setting(explicit_effort: Option<&str>, defaults: Option<&CodexUserDefaults>, locale: Locale) -> String {
    render_setting(explicit_effort, defaults.and_then(|defaults| defaults.effort.as_deref()), locale)
}
