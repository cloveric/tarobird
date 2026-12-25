//! `src/client-protocol/teamwork-stop.ts`
use tb_js::{json, schema, z};

schema! {
    fn id() = z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "");
}

pub const TEAMWORK_STOP_CAPABILITY: &str = "teamwork.stop.v1";

schema! {
    pub fn teamwork_stop_input_schema() = z::object([("conversationId", id()), ("messageId", id())]).strict();
    pub fn teamwork_work_outcome_schema() = z::choice(["cancelled", "pending", "unsupported", "unattributed", "settled"]);
    pub fn teamwork_task_stop_receipt_schema() = z::object([("taskId", id()), ("outcome", teamwork_work_outcome_schema())]).strict();
    pub fn teamwork_worker_stop_schema() = z::object([
        ("foreground", teamwork_work_outcome_schema()),
        ("background", z::array(teamwork_task_stop_receipt_schema()).max(128).default(json!([]))),
        ("backgroundUnknown", z::choice(["pending", "unsupported", "unattributed"]).optional()),
    ])
    .strict();
}
