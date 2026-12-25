//! `src/client-protocol/queue-notice.ts`
use tb_js::{schema, z};

use crate::index::id_schema;

schema! {
    /// Waiting for Core execution is not an engine run. Keep runs.v1 unchanged and
    /// retain readable card content for clients without this additive presentation.
    pub fn queue_notice_schema() = z::object([
        ("version", z::literal(1)),
        ("taskId", id_schema()),
        ("conversationKey", z::string().min(1).max(512)),
        ("state", z::choice(["queued", "started", "cancelled", "skipped", "interrupted", "failed", "expired"])),
        ("at", z::number().int().nonnegative()),
    ])
    .strict();
}
