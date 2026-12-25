use tb_js::schema;
use tb_js::z::{self, Schema};

use crate::dates::iso_timestamp;

fn operation_id() -> Schema {
    z::string().min(1).max(128)
}

schema! {
    fn resume_state_schema() = z::object([
        ("sessionId", z::string()),
        ("dirName", z::string()),
        ("workspacePath", z::string()),
        ("symlinkPath", z::string().optional()),
    ]);
    fn suspended_conversation_state_schema() = z::object([
        ("sessionId", z::string().nullable()),
        ("resume", resume_state_schema().nullable()),
    ]);
    pub fn session_record_schema() = z::object([
        ("telegramChatId", z::number().int()),
        ("telegramThreadId", z::number().int().optional()),
        ("conversationKey", z::string().min(1).optional()),
        ("codexSessionId", z::string()),
        ("status", z::choice(["idle", "running", "queued", "blocked"])),
        ("updatedAt", iso_timestamp()),
        ("resume", resume_state_schema().nullable().optional()),
        ("suspendedPrevious", suspended_conversation_state_schema().optional()),
        ("historyGeneration", z::uuid().optional()),
        ("historyRevision", z::uuid().optional()),
        ("historyFence", z::strict([("operationId", operation_id()), ("sourceRevision", z::uuid())]).optional()),
        ("historyLastOperation", z::strict([("operationId", operation_id()), ("signature", z::string().length(64)), ("revision", z::uuid())]).optional()),
    ]);
    pub fn session_state_schema() = z::object([
        ("schemaVersion", z::number().int().optional()),
        ("chats", z::array(session_record_schema())),
    ]);
}
