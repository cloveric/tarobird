//! `src/client-protocol/conversation-history.ts`
use tb_js::json::{ValueExt, stringify};
use tb_js::string::len16;
use tb_js::{schema, z};

/// Host/worker history support. Native operations remain engine-specific.
pub const CONVERSATION_HISTORY_CAPABILITY: &str = "conversations.history.v1";
/// Only an opted-in worker can answer an App menu check without a native read.
pub const CLAUDE_HISTORY_PREVIEW: &str = "conversations.history.claude-preview.v1";
pub const BOUND_HISTORY_PREVIEW: &str = "conversations.history.bound-preview.v1";

/// What `historyReasonSchema` accepts.
pub const HISTORY_REASONS: [&str; 18] = [
    "unsupported",
    "wrong_scope",
    "not_ready",
    "busy",
    "queued",
    "goal_active",
    "background_work",
    "side_session",
    "shared_session",
    "binding_pending",
    "outcome_unknown",
    "source_changed",
    "source_missing",
    "anchor_unavailable",
    "request_conflict",
    "storage_unavailable",
    "uncertain",
    "cancelled",
];

schema! {
    fn id() = z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "");
    pub fn history_boundary_schema() = z::choice(["before-input", "after-turn"]);
    pub fn history_reason_schema() = z::choice(HISTORY_REASONS);
    pub fn history_capabilities_schema() = z::object([("rewind", z::boolean()), ("fork", z::boolean()), ("anchoredFork", z::boolean())]).strict();
    pub fn history_snapshot_schema() = z::object([
        // A menu hint only. Never carries an actionable revision.
        ("deferred", z::literal(true).optional()),
        ("supported", z::boolean()),
        ("revision", id().optional()),
        ("capabilities", history_capabilities_schema().optional()),
        ("blocked", history_reason_schema().optional()),
        ("pendingOperation", id().optional()),
    ])
    .strict();
    fn fork_title() = z::string().trim().min(1).max(256).optional();
    pub fn history_action_schema() = z::union([
        z::object([("kind", z::literal("rewind")), ("anchorId", id())]).strict(),
        z::object([("kind", z::literal("fork")), ("scope", z::literal("whole")), ("title", fork_title())]).strict(),
        z::object([("kind", z::literal("fork")), ("scope", z::literal("anchor")), ("anchorId", id()), ("title", fork_title())])
            .strict(),
    ]);
    /// Host-owned display metadata; clients cannot assign these fields.
    pub fn history_context_schema() = z::object([("excludedBy", id())]).strict();
    pub fn history_origin_schema() = z::object([
        ("operationId", id()),
        ("sourceConversationId", id()),
        ("sourceMessageId", id().optional()),
        ("sourceRevision", id()),
        ("boundary", z::choice(["whole", "before-input", "after-turn"])),
    ])
    .strict();
    /// Private Hub/Gateway result, never sent directly to an App.
    pub fn history_native_result_schema() = z::object([
        ("outcome", z::choice(["applied", "rejected", "unknown"])),
        ("reason", history_reason_schema().optional()),
        ("sourceSessionId", z::string().min(1).max(4096).optional()),
        ("destinationSessionId", z::string().min(1).max(4096).optional()),
        ("nativeHead", z::string().max(4096).optional()),
        ("excludedNativeInputIds", z::array(z::string().min(1).max(4096)).max(100000).optional()),
        ("forkBoundary", history_boundary_schema().optional()),
    ])
    .strict();
    pub fn history_internal_snapshot_schema() = history_snapshot_schema().extend([
        ("sourceSessionId", z::string().min(1).max(4096).optional()),
        ("bindingGeneration", id().optional()),
        // Private, opt-in only. Changes on a rewind even when the session id stays the same.
        ("bindingRevision", id().optional()),
    ]);
    pub fn history_native_anchor_schema() = z::object([
        ("sessionId", z::string().min(1).max(4096)),
        ("inputId", z::string().min(1).max(4096)),
        ("rewind", z::boolean()),
        ("fork", z::boolean()),
        ("forkBoundary", history_boundary_schema().optional()),
        ("data", z::record(z::string().max(128), z::union([z::string().max(4096), z::number(), z::null()])).optional()),
    ])
    .strict()
    .refine_with(&[], "history_fork_boundary_missing", |value| {
        value.bool_prop("fork") != Some(true) || value.prop("forkBoundary").is_some()
    });
    pub fn history_anchor_evidence_schema() = z::object([
        ("conversationId", id()),
        ("messageId", id()),
        ("sessionId", z::string().min(1).max(4096)),
        ("bindingGeneration", id()),
        ("revision", id()),
        ("nativeAnchor", history_native_anchor_schema()),
    ])
    .strict()
    .refine_with(&[], "history_anchor_too_large", |value| {
        value.prop("nativeAnchor").is_some_and(|anchor| len16(&stringify(anchor)) <= 16384)
    })
    .refine_with(&[], "history_anchor_session_mismatch", |value| {
        value.str_prop("sessionId") == value.prop("nativeAnchor").and_then(|anchor| anchor.str_prop("sessionId"))
    });
}
