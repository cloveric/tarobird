//! `src/client-protocol/plugin-agent.ts`
use tb_js::{schema, z};

/// Host-brokered bidirectional live Plugin ↔ Bot RPC / MCP capability.
/// Keeps plugins 100% sandboxed (opaque origin, connect-src 'none', zero tokens)
/// while letting user-authorized plugins expose typed live tools to the active
/// conversation's Bot via the TaroBird Hub.
pub const PLUGIN_AGENT_HOST_CAPABILITY: &str = "plugin.agent.v1";
pub const MAX_PLUGIN_AGENT_TOOLS: usize = 24;

schema! {
    pub fn plugin_agent_id_schema() = z::string().min(3).max(80).regex(r"^[a-z0-9][a-z0-9._-]{1,78}[a-z0-9]$", "");
    pub fn plugin_agent_tool_name_schema() = z::string().min(1).max(64).regex(r"^[a-z][a-z0-9_.-]{0,63}$", "");
    fn wire_id_schema() = z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "");
    pub fn plugin_agent_turn_summary_schema() = z::object([
        ("pluginId", plugin_agent_id_schema()),
        ("tabId", wire_id_schema()),
        ("title", z::string().max(120).optional()),
        ("tools", z::array(plugin_agent_tool_name_schema()).max(MAX_PLUGIN_AGENT_TOOLS as f64)),
    ])
    .strict();
}
