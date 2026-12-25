//! `src/client-protocol/effort.ts`
use tb_js::{schema, z};

use crate::field;

schema! {
    pub fn effort_value_schema() = z::choice(["", "off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"]);
    pub fn effort_settings_schema() = z::object([
        ("scope", z::literal("bot")),
        ("revision", z::string().regex(r"^[a-f0-9]{64}$", "")),
        ("engine", z::choice(["codex", "claude", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode", "custom-acp"])),
        ("model", z::string()),
        ("effort", effort_value_schema()),
        ("choices", z::array(effort_value_schema())),
        ("activeTurns", z::number().int().nonnegative()),
        ("catalogStatus", z::choice(["ready", "no-models", "unavailable"]).optional()),
    ])
    .strict();
    pub fn effort_patch_schema() = z::object([("revision", field(&effort_settings_schema(), "revision")), ("effort", effort_value_schema())]).strict();
    pub fn effort_error_schema() = z::choice([
        "effort_conflict",
        "effort_incompatible",
        "effort_config_unreadable",
        "effort_engine_changed",
        "effort_catalog_unavailable",
        "effort_model_unavailable",
    ]);
}
