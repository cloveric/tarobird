//! `src/client-protocol/model.ts`
use tb_js::{re, schema, z};

use crate::effort::effort_value_schema;
use crate::{as_text, field};

pub const DEEPSEEK_SETTINGS_CAPABILITY: &str = "bot.deepseek-settings.v1";
pub const DEEPSEEK_SHORT_PREPARE_CAPABILITY: &str = "bot.deepseek-settings.short.v1";
pub const OPENCODE_MODEL_PROBE_CAPABILITY: &str = "bot.opencode-model-probe.v1";
pub const MODEL_REFRESH_CAPABILITY: &str = "bot.model-refresh.v1";
pub const CODEX_PICKER_CATALOG_CAPABILITY: &str = "codex.picker-catalog.v2";

schema! {
    /// Provider IDs may contain '/', ':' or '[1m]', but never whitespace or controls.
    pub fn model_value_schema() = z::string().trim().max(512).refine(|value| !re!(r"[\s\p{Cc}]", "u").test(as_text(value)));
    pub fn model_choice_schema() = z::object([
        ("id", z::string()),
        ("label", z::string().optional()),
        ("provider", z::string().optional()),
        ("modelId", z::string().optional()),
        ("efforts", z::array(effort_value_schema())),
    ])
    .strict();
    pub fn model_settings_schema() = z::object([
        ("scope", z::literal("bot")),
        ("revision", z::string().regex(r"^[a-f0-9]{64}$", "")),
        ("engine", z::choice(["codex", "claude", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode", "custom-acp"])),
        ("model", z::string()),
        ("effort", effort_value_schema()),
        ("choices", z::array(model_choice_schema())),
        ("customEfforts", z::array(effort_value_schema())),
        ("activeTurns", z::number().int().nonnegative()),
        ("catalogStatus", z::choice(["ready", "no-models", "unavailable"]).optional()),
        ("catalogNeedsRefresh", z::boolean().optional()),
    ])
    .strict();
    pub fn model_patch_schema() = z::object([
        ("revision", field(&model_settings_schema(), "revision")),
        ("model", model_value_schema()),
        ("effort", effort_value_schema().optional()),
    ])
    .strict();
    pub fn model_error_schema() = z::choice([
        "model_conflict",
        "model_effort_incompatible",
        "model_config_unreadable",
        "model_engine_changed",
        "model_id_invalid",
        "model_catalog_unavailable",
        "model_unavailable",
    ]);
}
