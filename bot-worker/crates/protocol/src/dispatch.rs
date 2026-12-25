//! `src/client-protocol/dispatch.ts`
use tb_js::{schema, z};

schema! {
    /// Imported by index.ts for its capability list; keep it independent of index.ts
    /// to avoid an initialization cycle.
    fn id() = z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "");
    fn effort() = z::choice(["", "off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"]);
    /// `dispatcher` is chosen only when the Bot is created; an ordinary Bot has no
    /// role. `worker` Bots are created by the Host as a dispatcher's hidden channel
    /// to one installed engine CLI; clients never create or list them.
    pub fn bot_role_schema() = z::choice(["dispatcher", "worker"]);
}

pub const DISPATCH_ENGINES: [&str; 6] = ["codex", "claude", "kimi", "deepseek", "antigravity", "opencode"];

schema! {
    pub fn dispatch_engine_schema() = z::choice(DISPATCH_ENGINES);
    /// `ask`: confirm with the owner before dispatching; `auto`: dispatch, then report.
    pub fn dispatch_mode_schema() = z::choice(["ask", "auto"]);
}

pub const DISPATCH_MAX_CONCURRENT: usize = 8;

schema! {
    /// Host scheduling preference aligned with #88.
    pub fn host_dispatch_preference_schema() = z::choice(["normal", "prefer", "less_often", "manual_only"]);
    pub fn dispatcher_node_settings_schema() = z::object([
        ("hostId", id()),
        ("enabled", z::boolean().default(true)),
        ("allowedEngines", z::array(dispatch_engine_schema()).min(1).max(DISPATCH_ENGINES.len() as f64).optional()),
        ("maxConcurrent", z::number().int().min(1).max(DISPATCH_MAX_CONCURRENT as f64).default(2)),
        ("preference", host_dispatch_preference_schema().default("normal")),
    ])
    .strict();
    pub fn dispatcher_settings_schema() = z::object([
        // Engine CLIs the dispatcher may use. Absent: every installed one.
        ("allowedEngines", z::array(dispatch_engine_schema()).min(1).max(DISPATCH_ENGINES.len() as f64).optional()),
        ("mode", dispatch_mode_schema().default("ask")),
        ("maxConcurrent", z::number().int().min(1).max(DISPATCH_MAX_CONCURRENT as f64).default(2)),
        // Optional per-Host node configuration for cross-host dispatch.
        ("nodes", z::array(dispatcher_node_settings_schema()).max(32).optional()),
    ])
    .strict();
    /// Conversation marker for a hidden worker conversation (dispatch.v1 clients only).
    pub fn conversation_ticket_schema() = z::object([
        ("id", id()),
        ("dispatcherBotId", id()),
        ("model", z::string().max(512).optional()),
        ("effort", effort().optional()),
        // The ticket's own directory, inside the dispatcher's workspace.
        ("workspace", z::string().max(4096).optional()),
    ])
    .strict();
}
