//! `src/client-protocol/permissions.ts`
use tb_js::{schema, z};

use crate::field;
use crate::permission_options::PERMISSION_CHOICES;

schema! {
    pub fn permission_choice_schema() = z::choice(PERMISSION_CHOICES);
    pub fn permission_option_schema() = z::object([("id", permission_choice_schema()), ("label", z::string()), ("description", z::string())]).strict();
    pub fn permission_settings_schema() = z::object([
        ("scope", z::literal("bot")),
        ("revision", z::string().regex(r"^[a-f0-9]{64}$", "")),
        ("engine", z::choice(["codex", "claude", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode", "custom-acp"])),
        ("choice", permission_choice_schema()),
        ("defaultChoice", permission_choice_schema()),
        ("choices", z::array(permission_option_schema())),
        ("activeTurns", z::number().int().nonnegative()),
    ])
    .strict();
    pub fn permission_patch_schema() = z::object([("revision", field(&permission_settings_schema(), "revision")), ("choice", permission_choice_schema())]).strict();
    pub fn permission_error_schema() = z::choice([
        "permissions_conflict",
        "permissions_incompatible",
        "permissions_config_unreadable",
        "permissions_engine_changed",
        "permissions_busy",
    ]);
}
