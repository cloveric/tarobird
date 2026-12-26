//! `src/client-protocol/steering.ts`
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{schema, z};

use crate::as_text;
use crate::bot_messages::bot_source_schema;
use crate::index::{id_schema, text_schema};
use crate::native_input::native_input_action_schema;
use crate::workbench::workbench_context_schema;

schema! {
    /// `control_forbidden`: a Bot steer whose text is a control command (issue #62); the Hub refuses those first.
    pub fn steer_reason_schema() = z::choice(["unsupported", "idle", "stale", "binding_changed", "queued", "not_ready", "uncertain", "control_forbidden"]);
}

schema! {
    /// `workbench`: opener-only context for native inputs (`mode: "message"`), or
    /// either opener-only or an open Workbench panel context (never `imageEdit`)
    /// for explicit in-turn steering. Opener-only contexts never reach a Gateway.
    fn steer_base_schema() = z::object([
        ("botId", id_schema()),
        ("requestId", id_schema()),
        ("targetId", id_schema()),
        ("mode", z::literal("message").optional()),
        ("text", text_schema()),
        ("workbench", workbench_context_schema().optional()),
    ])
    .strict();
    pub fn steer_request_schema() = steer_base_schema().extend([
        ("attachments", z::array(id_schema()).min(1).max(64).optional()),
        ("receiptOnly", z::literal(true).optional()),
    ]).strict().refine_with(&[], "empty_message", |call| call.arr_prop("attachments").is_some()
        || call.prop("receiptOnly").is_none() && !trim(call.str_prop("text").unwrap_or("")).is_empty());
    /// Hub → Gateway. The Hub adds `backgroundReview` only for a client that asked
    /// for review targets and a worker advertising NATIVE_REVIEW_INPUT_CAPABILITY.
    pub fn steer_status_call_schema() = z::object([("conversationId", id_schema()), ("backgroundReview", z::literal(true).optional())]).strict();
    /// Hub → Gateway. `messageId` (the Hub steering record) is sent only to a
    /// worker advertising NATIVE_REVIEW_INPUT_CAPABILITY; `workbench` (non-opener
    /// open panel context) is sent only to a worker advertising STEERING_WORKBENCH_CAPABILITY.
    pub fn steer_call_schema() = steer_base_schema()
        .omit(&["botId"])
        .extend([
            ("conversationId", id_schema()),
            ("userId", id_schema()),
            ("media", z::array(z::object([
                ("mime", z::choice(["image/png", "image/jpeg", "image/webp", "image/gif", "application/pdf"])),
                ("data", z::string().min(4).max(5_592_408)),
            ]).strict()).min(1).max(64).optional()),
            ("queueAttemptId", id_schema().optional()),
            ("messageId", id_schema().optional()),
        ])
        .strict().refine_with(&[], "empty_message", |call| call.arr_prop("media").is_some() || !trim(call.str_prop("text").unwrap_or("")).is_empty());
    /// `sourceMessageId`: the source of the live run that admitted (or may have
    /// admitted) the input. `replyToMessageId`: display anchor for a card-triggered
    /// turn that has no source input. Only the former can bind a Workbench input.
    pub fn steer_result_schema() = z::object([
        ("outcome", z::choice(["accepted", "rejected", "unknown"])),
        ("reason", steer_reason_schema().optional()),
        ("sourceMessageId", id_schema().optional()),
        ("replyToMessageId", id_schema().optional()),
    ]);
    pub fn native_input_control_request_schema() = z::object([("requestId", id_schema()), ("action", native_input_action_schema())]).strict();
    /// Hub → Gateway, `bot-messages.steer.v1` workers only (issue #62). Read-only:
    /// the live run of exactly this conversation, never a background-review target.
    pub fn bot_steer_status_call_schema() = z::object([("conversationId", id_schema())]).strict();
    /// Hub → Gateway. Plain text append only: no native-input mode, attachments,
    /// stop, card answer or approval. `requestId` is the Hub record's client ID.
    pub fn bot_steer_call_schema() = z::object([
        ("conversationId", id_schema()),
        ("userId", id_schema()),
        ("requestId", id_schema()),
        ("targetId", id_schema()),
        ("sourceMessageId", id_schema()),
        ("text", text_schema().refine_with(&[], "empty_message", |text| !trim(as_text(text)).is_empty())),
        ("source", bot_source_schema()),
    ])
    .strict();
    /// Hub → Gateway reconciliation of an unknown Bot steer by its request ID.
    /// It never steers: a recorded outcome is returned; a request that never
    /// started is fenced with a recorded refusal, so a late original call cannot
    /// run either; one still running (or interrupted) stays unknown.
    pub fn bot_steer_reconcile_call_schema() = z::object([
        ("conversationId", id_schema()),
        ("requestId", id_schema()),
        ("targetId", id_schema()),
        ("sourceMessageId", id_schema()),
        ("receiptEpoch", id_schema()),
    ])
    .strict();
}
