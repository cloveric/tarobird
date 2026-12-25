//! `src/client-protocol/engine-tasks.ts`
use tb_engine_api::TaskSnapshot;
use tb_js::{schema, z};

pub const SWARM_TASKS_CAPABILITY: &str = "conversations.tasks.swarm.v1";
pub const ENGINE_TASK_DETAILS_CAPABILITY: &str = "conversations.tasks.details.v1";

schema! {
    /// Display-only metadata on a saved scoped reply; never a control target.
    pub fn scoped_task_label_schema() = z::object([("version", z::literal(1)), ("label", z::string().min(1).max(500)), ("kind", z::choice(["subagent", "background"]))])
        .strict();
    fn id() = z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "");
    pub fn swarm_member_state_schema() = z::choice(["working", "waiting", "killed", "done", "paused", "unknown"]);
    pub fn swarm_member_schema() = z::object([
        ("name", z::string().min(1).max(128)),
        ("role", z::string().min(1).max(64).optional()),
        ("helper", z::boolean().optional()),
        ("state", swarm_member_state_schema()),
        ("model", z::string().min(1).max(160).optional()),
        ("latestActivity", z::string().max(2000).optional()),
        ("updatedAt", z::number().nonnegative().optional()),
    ])
    .strict();
    pub fn swarm_post_schema() = z::object([
        ("id", z::string().min(1).max(128)),
        ("author", z::string().min(1).max(128)),
        ("mentions", z::array(z::string().min(1).max(128)).max(32).optional()),
        ("title", z::string().max(300).optional()),
        ("content", z::string().max(16_000)),
        ("kind", z::string().max(64).optional()),
        ("createdAt", z::number().nonnegative()),
    ])
    .strict();
    pub fn swarm_snapshot_schema() = z::object([
        ("active", z::boolean()),
        ("title", z::string().max(300).optional()),
        ("statusText", z::string().max(500).optional()),
        ("source", z::choice(["acp", "files", "merged"])),
        ("formatUnknown", z::boolean().optional()),
        ("members", z::array(swarm_member_schema()).max(64)),
        ("posts", z::array(swarm_post_schema()).max(200)),
        ("updatedAt", z::number().nonnegative()),
    ])
    .strict();
    /// IDs are opaque live-worker handles, never paths or resumable native IDs.
    pub fn engine_task_schema() = z::object([
        ("id", id()),
        ("label", z::string().min(1).max(500)),
        ("kind", z::choice(["subagent", "shell", "unknown"])),
        ("mode", z::choice(["foreground", "background"])),
        ("status", z::choice(["running", "done", "error", "stopped", "unknown"])),
        ("canStop", z::boolean()),
        ("startedAt", z::number().nonnegative().optional()),
        ("updatedAt", z::number().nonnegative()),
        ("progress", z::string().max(2000).optional()),
        ("parentId", id().optional()),
        ("owner", z::choice(["bound", "unattributed"]).optional()),
        ("role", z::string().min(1).max(64).optional()),
        ("swarmState", swarm_member_state_schema().optional()),
        ("model", z::string().min(1).max(160).optional()),
        ("helper", z::boolean().optional()),
        ("taskKind", z::choice(["workflow", "subagent", "shell"]).optional()),
        ("phase", z::string().min(1).max(200).optional()),
        ("typeName", z::string().min(1).max(128).optional()),
        ("groupKey", z::string().min(1).max(128).optional()),
        ("inspectable", z::boolean().optional()),
    ])
    .strict();
    pub fn engine_task_detail_entry_schema() = z::object([
        ("id", z::string().min(1).max(128)),
        ("kind", z::choice(["thinking", "tool", "message", "system", "error"])),
        ("title", z::string().max(300).optional()),
        ("text", z::string().max(16_000).optional()),
        ("status", z::choice(["running", "done", "error", "unknown"]).optional()),
        ("toolName", z::string().max(128).optional()),
        ("output", z::string().max(16_000).optional()),
        ("createdAt", z::number().nonnegative().optional()),
    ])
    .strict();
    pub fn engine_task_detail_workflow_agent_schema() = z::object([
        ("taskId", id()),
        ("label", z::string().min(1).max(500)),
        ("role", z::string().min(1).max(64).optional()),
        ("typeName", z::string().min(1).max(128).optional()),
        ("model", z::string().min(1).max(160).optional()),
        ("status", z::choice(["running", "done", "error", "stopped", "unknown"])),
        ("currentStep", z::string().max(500).optional()),
        ("resultPreview", z::string().max(2000).optional()),
        ("inspectable", z::boolean().optional()),
    ])
    .strict();
    pub fn engine_task_detail_workflow_phase_schema() = z::object([
        ("name", z::string().min(1).max(200)),
        ("status", z::choice(["running", "done", "error", "stopped", "unknown"])),
        ("agents", z::array(engine_task_detail_workflow_agent_schema()).max(64)),
    ])
    .strict();
    pub fn engine_task_detail_usage_schema() = z::object([
        ("inputTokens", z::number().nonnegative().optional()),
        ("outputTokens", z::number().nonnegative().optional()),
        ("cachedTokens", z::number().nonnegative().optional()),
    ])
    .strict();
    pub fn engine_task_detail_schema() = z::object([
        ("id", id()),
        ("label", z::string().min(1).max(500)),
        ("kind", z::choice(["subagent", "workflow", "shell"])),
        ("status", z::choice(["running", "done", "error", "stopped", "unknown"])),
        ("role", z::string().min(1).max(64).optional()),
        ("typeName", z::string().min(1).max(128).optional()),
        ("model", z::string().min(1).max(160).optional()),
        ("phase", z::string().min(1).max(200).optional()),
        ("parentId", id().optional()),
        ("currentStep", z::string().max(500).optional()),
        ("startedAt", z::number().nonnegative().optional()),
        ("updatedAt", z::number().nonnegative()),
        ("commandLine", z::string().max(4000).optional()),
        ("script", z::string().max(32_000).optional()),
        ("logs", z::string().max(48_000).optional()),
        ("output", z::string().max(32_000).optional()),
        ("truncated", z::boolean().optional()),
        ("usage", engine_task_detail_usage_schema().optional()),
        ("phases", z::array(engine_task_detail_workflow_phase_schema()).max(32).optional()),
        ("entries", z::array(engine_task_detail_entry_schema()).max(120).optional()),
    ])
    .strict();
    pub fn engine_task_detail_response_schema() = z::object([("supported", z::boolean()), ("detail", engine_task_detail_schema().nullable())]).strict();
    pub fn engine_task_snapshot_schema() = z::object([
        ("supported", z::boolean()),
        ("tasks", z::array(engine_task_schema()).max(128)),
        ("foregroundStopScope", z::choice(["foreground", "subagents", "all"]).optional()),
        ("recovery", z::object([("token", id()), ("reason", z::literal("stop_unconfirmed"))]).strict().optional()),
        ("swarm", swarm_snapshot_schema().optional()),
    ])
    .strict();
    pub fn engine_task_control_result_schema() = z::object([
        ("outcome", z::choice(["accepted", "rejected", "unknown"])),
        ("reason", z::choice(["unsupported", "stale", "not_ready", "uncertain"]).optional()),
    ])
    .strict();
    pub fn engine_task_stop_schema() = z::object([("botId", id()), ("taskId", id()), ("requestId", id())]).strict();
    pub fn engine_session_recovery_schema() = z::object([("botId", id()), ("token", id()), ("requestId", id())]).strict();
}

/// Strip post-Swarm-v1 task detail fields so strict Swarm-v1 clients and Hubs accept the snapshot.
pub fn strip_task_detail_fields(snapshot: &TaskSnapshot) -> TaskSnapshot {
    let mut out = snapshot.clone();
    for task in &mut out.tasks {
        (task.task_kind, task.phase, task.type_name, task.group_key, task.inspectable) = (None, None, None, None, None);
    }
    out
}

/// Strip post-1.6.0 Swarm and task-detail fields so strict 1.6.0 clients and Hubs accept the snapshot.
pub fn strip_swarm_task_fields(snapshot: &TaskSnapshot) -> TaskSnapshot {
    let mut out = strip_task_detail_fields(snapshot);
    out.swarm = None;
    for task in &mut out.tasks {
        (task.role, task.swarm_state, task.model, task.helper) = (None, None, None, None);
    }
    out
}
