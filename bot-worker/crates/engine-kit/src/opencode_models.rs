//! Helpers for OpenCode `provider/model` identifiers and effort values.
use tb_js::re;
use tb_js::string::{len16, trim};

pub const OPENCODE_EFFORT_LEVELS: [&str; 8] = ["off", "minimal", "low", "medium", "high", "xhigh", "max", "persistent"];

pub fn is_valid_opencode_model_id(value: &str) -> bool {
    parse_opencode_model_id(value).is_some()
}

/// `(provider, model)`
pub fn parse_opencode_model_id(value: &str) -> Option<(&str, &str)> {
    let trimmed = trim(value);
    if trimmed.is_empty() || len16(trimmed) > 512 || trimmed.starts_with('-') || re!(r"[\x00-\x1f\x7f\s]", "u").test(trimmed) {
        return None;
    }
    trimmed.split_once('/').filter(|(provider, model)| !provider.is_empty() && !model.is_empty())
}
