//! `src/client-protocol/background-task-group.ts`
use tb_js::{schema, z};

/// Gateways add grouping only after the Hub negotiates this capability.
pub const BACKGROUND_TASK_GROUP_CAPABILITY: &str = "runs.scope-groups.v1";

schema! {
    fn id() = z::string().regex(r"^[\w-]{1,128}$", "");
    /// Optional presentation metadata on a bound background subagent report. The
    /// group ID is opaque and unique per originating callback, never a native,
    /// request or message ID. Each member keeps its own message and journal.
    /// Later v1 fields must be optional; readers ignore fields they do not know.
    pub fn background_task_group_schema() = z::object([("version", z::literal(1)), ("groupId", id()), ("scopeId", id()), ("runId", id())]);
    /// Producer shape before the Gateway binds it to the published scoped summary.
    pub fn background_task_group_source_schema() = background_task_group_schema().omit(&["runId"]);
}
