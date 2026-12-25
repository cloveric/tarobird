//! `src/state/config-file-schema.ts`
use tb_js::z::Issue;
use tb_js::{schema, z};
use tb_locale::locale::locale_schema;

use crate::deepseek_config_source::deepseek_config_source_schema;

/// `persistent` is a model-specific mode for long-running tasks, not a rank above ultra.
pub const EFFORT_LEVELS: [&str; 9] = ["off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"];

schema! {
    pub fn resume_state_file_schema() = z::object([
        ("sessionId", z::string()),
        ("dirName", z::string()),
        ("workspacePath", z::string()),
        ("symlinkPath", z::string().optional()),
    ])
    .passthrough();
    pub fn group_mode_file_schema() = z::object([
        ("enabled", z::boolean().optional()),
        ("allowedChatIds", z::array(z::number()).optional()),
        ("listenAllChatIds", z::array(z::number()).optional()),
    ])
    .passthrough();
    pub fn workspace_profile_file_schema() = z::object([("name", z::string()), ("path", z::string()), ("updatedAt", z::string().optional())]).passthrough();
    /// Feishu VC bot-in-meeting config. Every field is optional and the feature is
    /// OFF unless `enabled` is explicitly true, so this section is inert on every
    /// existing instance. It also requires Feishu beta (灰度) scopes the app may not
    /// have — see src/lark/vc/preflight.ts.
    pub fn meeting_config_file_schema() = z::object([
        ("enabled", z::boolean().optional()),
        ("autoJoinOnInvite", z::boolean().optional()),
        ("trigger", z::string().optional()),
        ("transcriptKeep", z::number().int().min(10).max(2000).optional()),
        ("respondIn", z::choice(["meeting", "im", "both"]).optional()),
        ("pollIntervalMs", z::number().int().min(1000).max(60000).optional()),
        ("summaryOnEnd", z::boolean().optional()),
    ])
    .passthrough();
    pub fn config_file_schema() = z::object([
        ("engine", z::choice(["codex", "claude", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode", "custom-acp"]).optional()),
        ("customAgentId", z::string().min(1).max(48).optional()),
        // Set once by the Hub when a dispatcher Bot is created.
        ("role", z::choice(["dispatcher"]).optional()),
        ("approvalMode", z::choice(["normal", "full-auto", "bypass"]).optional()),
        ("claudePermissionMode", z::choice(["manual", "auto", "acceptEdits"]).optional()),
        ("kimiAutoNeverAskAcknowledged", z::literal(true).optional()),
        ("codexRuntime", z::choice(["app-server", "process"]).optional()),
        // Antigravity transport; absent means the print-mode adapter. Applied when the Bot restarts.
        ("antigravityRuntime", z::choice(["print", "acp"]).optional()),
        // Retains whole-turn approval and the terminal sandbox for migrated Normal Bots.
        ("antigravityAcpLegacyTurnApproval", z::literal(true).optional()),
        ("locale", locale_schema().optional()),
        ("verbosity", z::union([z::literal(0), z::literal(1), z::literal(2)]).optional()),
        ("budgetUsd", z::number().positive().optional()),
        ("effort", z::choice(EFFORT_LEVELS).optional()),
        ("deepseekConfigSource", deepseek_config_source_schema().optional()),
        ("model", z::string().optional()),
        ("claudeChrome", z::boolean().optional()),
        ("_clientChromeRevision", z::string().uuid().optional()),
        ("codexServiceTier", z::choice(["fast", "priority", "ultrafast", "flex", "default"]).optional()),
        ("claudeFastMode", z::boolean().optional()),
        ("ompServiceTier", z::choice(["default", "priority", "ultrafast", "flex"]).optional()),
        ("_clientSpeedRevision", z::string().uuid().optional()),
        ("elementStream", z::boolean().optional()),
        ("disableRuntimeTimeout", z::boolean().optional()),
        ("steerEnabled", z::boolean().optional()),
        ("steerWindowSeconds", z::number().int().nonnegative().optional()),
        ("timezone", z::string().optional()),
        ("resume", resume_state_file_schema().optional()),
        ("workspacePath", z::string().optional()),
        ("workspaceProfiles", z::array(workspace_profile_file_schema()).optional()),
        ("groupMode", group_mode_file_schema().optional()),
        ("meeting", meeting_config_file_schema().optional()),
        ("bus", z::unknown().optional()),
    ])
    .passthrough();
}

/// The first problem as `path: message`.
pub fn format_schema_error(issues: &[Issue]) -> String {
    let Some(issue) = issues.first() else { return "invalid config shape".to_owned() };
    let path = if issue.path.is_empty() { "root".to_owned() } else { issue.path_text() };
    format!("{path}: {}", issue.message)
}
