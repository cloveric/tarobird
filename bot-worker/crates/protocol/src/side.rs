//! `src/client-protocol/side.ts`
use tb_js::z::Schema;
use tb_js::{schema, z};

pub const SIDE_QUESTION_LIMIT: usize = 16_000;
pub const SIDE_ANSWER_LIMIT: usize = 96_000;
pub const SIDE_HISTORY_LIMIT: usize = 200_000;
pub const SIDE_LEASE_MS: u64 = 90_000;
pub const SIDE_ATTACHMENT_COUNT_LIMIT: usize = 8;
pub const SIDE_ATTACHMENT_FILE_BYTES: usize = 64 * 1024 * 1024;
pub const SIDE_ATTACHMENT_IMAGE_BYTES: usize = 20 * 1024 * 1024;
pub const SIDE_ATTACHMENT_TOTAL_BYTES: usize = 128 * 1024 * 1024;

schema! {
    fn id() = z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "");
    pub fn side_error_schema() = z::choice([
        "unsupported",
        "no_main_session",
        "busy",
        "limit_reached",
        "budget_exhausted",
        "expired",
        "cancelled",
        "failed",
        "attachment_unavailable",
        "attachment_unsupported",
        "attachment_too_large",
    ]);
    /// Returned only to status requests that opt in with `attachments=1`: older
    /// strict clients must never receive a key they cannot parse. `audio` likewise
    /// needs `audio=1`: the Gateway transcribes audio with the host ASR before the
    /// model sees it; it never means the engine itself can listen.
    pub fn side_attachment_capability_schema() = z::object([
        ("images", z::boolean()),
        ("files", z::choice(["any", "text"])),
        ("maxCount", z::number().int().positive()),
        ("maxFileBytes", z::number().int().positive()),
        ("maxImageBytes", z::number().int().positive()),
        ("maxTotalBytes", z::number().int().positive()),
        ("audio", z::literal(true).optional()),
    ])
    .strict();
    /// `inherited` is opt-in via tools=1 on status and tools:"inherited" on open.
    /// Legacy callers retain their read-only capability and native handle.
    pub fn side_capability_schema() = z::object([
        ("supported", z::boolean()),
        ("concurrent", z::boolean()),
        ("liveContext", z::boolean()),
        ("tools", z::choice(["read-only", "none", "inherited"])),
        ("delivery", z::literal(true).optional()),
        ("usage", z::literal("unavailable").optional()),
        ("attachments", side_attachment_capability_schema().optional()),
        ("reason", side_error_schema().optional()),
    ])
    .strict();
    pub fn side_scope_schema() = z::object([("conversationId", id()), ("userId", id()), ("deviceId", id())]).strict();
    /// Hub-resolved metadata the Gateway uses to fetch and verify each file.
    pub fn side_attachment_ref_schema() = z::object([
        ("id", id()),
        ("name", z::string().min(1).max(1024)),
        ("mime", z::string().min(1).max(255)),
        ("size", z::number().int().nonnegative()),
        ("sha256", z::string().regex(r"^[0-9a-f]{64}$", "")),
        ("recording", z::boolean().optional()),
    ])
    .strict();
    /// Display metadata, shaped like the message image/file blocks.
    pub fn side_exchange_attachment_schema() = z::tagged("type", [side_image_schema(), side_file_schema()]);
    fn side_image_schema() = z::object([("type", z::literal("image")), ("attachmentId", id()), ("title", z::string().max(1024))]).strict();
    fn side_file_schema() = z::object([
        ("type", z::literal("file")),
        ("attachmentId", id()),
        ("name", z::string().max(1024)),
        ("size", z::number().int().nonnegative()),
        ("mime", z::string().max(255)),
    ])
    .strict();
}

/// Only handles opened with delivery:true may return these ephemeral outputs.
fn output_caption() -> [(&'static str, Schema); 1] {
    [("caption", z::string().max(12_000).optional())]
}

schema! {
    fn side_delivery_attachment_schema() = z::tagged("type", [side_image_schema().extend(output_caption()), side_file_schema().extend(output_caption())]);
    pub fn side_delivery_schema() = z::object([
        ("id", id()),
        ("caption", z::string().max(12_000).optional()),
        ("attachments", z::array(side_delivery_attachment_schema()).min(1).max(50)),
    ])
    .strict();
    pub fn side_exchange_schema() = z::object([
        ("id", id()),
        ("question", z::string().max(SIDE_QUESTION_LIMIT as f64)),
        ("answer", z::string().max(SIDE_ANSWER_LIMIT as f64)),
        ("status", z::choice(["running", "complete", "stopped", "error"])),
        ("error", side_error_schema().optional()),
        ("truncated", z::boolean().optional()),
        ("attachments", z::array(side_exchange_attachment_schema()).max(SIDE_ATTACHMENT_COUNT_LIMIT as f64).optional()),
        ("deliveries", z::array(side_delivery_schema()).max(50).optional()),
        ("partialAttachments", z::array(id()).max(SIDE_ATTACHMENT_COUNT_LIMIT as f64).optional()),
    ])
    .strict();
    pub fn side_view_schema() = z::object([
        ("id", id()),
        ("conversationId", id()),
        ("revision", z::number().int().nonnegative()),
        ("openedAt", z::number()),
        ("phase", z::choice(["preparing", "idle", "thinking", "stopping", "error"])),
        ("capability", side_capability_schema()),
        ("exchanges", z::array(side_exchange_schema()).max(40)),
        ("omitted", z::number().int().nonnegative()),
        ("error", side_error_schema().optional()),
    ])
    .strict();
    pub fn side_reply_schema() = z::union([
        z::object([
            ("ok", z::literal(true)),
            ("view", side_view_schema().optional()),
            ("revision", z::number().int().nonnegative().optional()),
            ("capability", side_capability_schema().optional()),
        ])
        .strict(),
        z::object([("ok", z::literal(false)), ("error", side_error_schema())]).strict(),
    ]);
}
