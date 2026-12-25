//! `src/client-protocol/chrome.ts`
use tb_js::{schema, z};

use crate::field;

schema! {
    pub fn chrome_settings_schema() = z::object([
        ("scope", z::literal("bot")),
        ("engine", z::literal("claude")),
        ("revision", z::string().regex(r"^[a-f0-9]{64}$", "")),
        ("enabled", z::boolean()),
        ("activeTurns", z::number().int().nonnegative()),
    ])
    .strict();
    pub fn chrome_patch_schema() = z::object([("revision", field(&chrome_settings_schema(), "revision")), ("enabled", z::boolean())]).strict();
    pub fn chrome_error_schema() = z::choice(["chrome_conflict", "chrome_unsupported", "chrome_config_unreadable", "chrome_engine_changed"]);
}
