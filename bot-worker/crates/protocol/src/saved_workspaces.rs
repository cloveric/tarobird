//! `src/client-protocol/saved-workspaces.ts`
use tb_js::{schema, z};

schema! {
    pub fn bot_workspace_settings_schema() = z::object([
        ("scope", z::literal("bot")),
        ("revision", z::string().min(1).max(128)),
        ("workspacePath", z::string().max(4096)),
        ("defaultWorkspacePath", z::string().max(4096)),
        ("activeTurns", z::number().int().nonnegative()),
    ])
    .strict();
    pub fn bot_workspace_patch_schema() = z::object([("revision", z::string().min(1).max(128)), ("workspacePath", z::string().max(4096))]).strict();
    pub fn bot_workspace_error_schema() = z::choice(["workspace_conflict", "workspace_unavailable", "workspace_config_unreadable"]);
    pub fn bot_workspace_result_schema() = z::tagged(
        "ok",
        [
            z::object([("ok", z::literal(true)), ("settings", bot_workspace_settings_schema())]).strict(),
            z::object([("ok", z::literal(false)), ("error", bot_workspace_error_schema())]).strict(),
        ],
    );
}
