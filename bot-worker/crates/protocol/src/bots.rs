//! `src/client-protocol/bots.ts`
use tb_js::json::ValueExt;
use tb_js::string::len16;
use tb_js::{schema, z};

use crate::config_file_schema::EFFORT_LEVELS;
use crate::custom_agents::custom_agent_id_schema;
use crate::deepseek_config_source::deepseek_config_source_schema;
use crate::dispatch::{bot_role_schema, dispatcher_settings_schema};
use crate::index::id_schema;
use crate::permissions::permission_choice_schema;

schema! {
    /// Shared HTTP contract. Keep host process, database and filesystem imports out
    /// of this module so clients can build with only their own dependencies.
    pub fn create_bot_schema() = z::object([
        ("requestId", id_schema()),
        ("name", z::string().trim().min(1).max(100)),
        ("engine", z::choice(["codex", "claude", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode", "custom-acp"])),
        ("customAgentId", custom_agent_id_schema().optional()),
        ("model", z::string().trim().max(512)),
        ("effort", z::choice([""].into_iter().chain(EFFORT_LEVELS))),
        ("permission", permission_choice_schema().optional()),
        ("deepseekConfigSource", deepseek_config_source_schema().optional()),
        ("workspace", z::string().trim().max(4096).default("")),
        // Optional and omitted for ordinary Bots: the stored specification of an
        // existing Bot must stay byte-identical for idempotent retries.
        ("role", bot_role_schema().optional()),
        ("dispatcher", dispatcher_settings_schema().optional()),
    ])
    .strict()
    .refine_with(&["model"], "model_id_too_long", |input| {
        matches!(input.str_prop("engine"), Some("pi" | "omp" | "opencode" | "deepseek"))
            || len16(input.str_prop("model").unwrap_or("")) <= 128
    })
    .refine_with(&["role"], "pi_dispatcher_unsupported", |input| {
        !matches!(input.str_prop("engine"), Some("pi" | "omp" | "custom-acp")) || input.str_prop("role") != Some("dispatcher")
    })
    .refine_with(&["customAgentId"], "custom_agent_id_mismatch", |input| {
        (input.str_prop("engine") == Some("custom-acp")) == input.str_prop("customAgentId").is_some_and(|id| !id.is_empty())
    })
    .refine_with(&["deepseekConfigSource"], "deepseek_source_requires_deepseek", |input| {
        input.str_prop("deepseekConfigSource").is_none() || input.str_prop("engine") == Some("deepseek")
    })
    .refine_with(&["dispatcher"], "dispatcher_settings_require_role", |input| {
        input.prop("dispatcher").is_none() || input.str_prop("role") == Some("dispatcher")
    });
    pub fn deepseek_source_settings_schema() = z::object([
        ("source", deepseek_config_source_schema()),
        ("revision", z::string().regex(r"^[a-f0-9]{64}$", "")),
        ("available", z::boolean()),
    ])
    .strict();
    pub fn deepseek_source_patch_schema() = deepseek_source_settings_schema().pick(&["source", "revision"]);
    pub fn deepseek_source_error_schema() = z::choice([
        "deepseek_source_config_unreadable",
        "deepseek_source_wrong_engine",
        "deepseek_source_conflict",
        "deepseek_desktop_source_unavailable",
        "deepseek_web_source_unavailable",
    ]);
    pub fn deepseek_source_result_schema() = z::tagged(
        "ok",
        [
            z::object([("ok", z::literal(true)), ("settings", deepseek_source_settings_schema())]).strict(),
            z::object([("ok", z::literal(false)), ("error", deepseek_source_error_schema())]).strict(),
        ],
    );
}
