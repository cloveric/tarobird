//! `src/client-protocol/background-task.ts`
use tb_js::{schema, z};

schema! {
    /// Additive card metadata; older clients retain the readable fallback. No
    /// native session/tool IDs or cross-conversation navigation targets are stored.
    pub fn background_task_schema() = z::object([
        ("version", z::literal(1)),
        ("origin", z::choice(["bound", "unattributed"])),
        ("status", z::choice(["running", "done", "error", "stopped", "unknown"]).optional()),
        ("delivery", z::literal("unconfirmed").optional()),
        ("contentKind", z::literal("command_output").optional()),
        ("conversationWork", z::literal(true).optional()),
    ]);
}
