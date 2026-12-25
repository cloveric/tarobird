//! `src/client-protocol/engine-settings.ts`
use tb_js::{schema, z};

schema! {
    pub fn host_engine_schema() = z::choice(["codex", "claude", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode"]);
    pub fn discovery_rule_schema() = z::choice([
        "setting",
        "environment",
        "auto-discovered",
        "login-shell",
        "package-manager",
        "windows-registry",
        "path",
        "known-directory",
    ]);
}
