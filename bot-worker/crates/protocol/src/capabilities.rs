//! `src/client-protocol/capabilities.ts`
use tb_js::{schema, z};

schema! {
    pub fn bot_capabilities_schema() = z::object([
        ("generatedAt", z::iso_datetime()),
        ("engine", z::choice(["codex", "claude", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode"]).nullable()),
        ("workspace", z::string().nullable()),
        ("runtime", z::literal("unverified")),
        ("coverage", z::literal("partial")),
        (
            "entries",
            z::array(z::object([
                ("id", z::string()),
                ("kind", z::choice(["skill", "mcp"])),
                ("name", z::string()),
                ("description", z::string()),
                ("scope", z::choice(["user", "workspace", "plugin", "bridge", "system", "bot"])),
                ("source", z::string()),
                ("status", z::choice(["discovered", "configured", "disabled"])),
                ("transport", z::choice(["stdio", "http", "sse", "ws", "sdk", "unknown"]).optional()),
            ]))
            .max(1000),
        ),
        (
            "sources",
            z::array(z::object([
                ("source", z::string()),
                ("kind", z::choice(["skill", "mcp", "config"])),
                ("status", z::choice(["read", "missing", "unreadable", "limited"])),
            ]))
            .max(200),
        ),
        (
            "warnings",
            z::array(z::choice([
                "runtime_unverified",
                "partial_catalog",
                "offline_workspace_only",
                "config_unreadable",
                "workspace_unknown",
                "scan_limited",
                "deepseek_dynamic_config",
            ])),
        ),
    ]);
}
