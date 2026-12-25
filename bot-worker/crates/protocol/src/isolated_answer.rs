//! `src/client-protocol/isolated-answer.ts`
use tb_js::json::stringify;
use tb_js::{Value, schema, z};

/// Hub to Bot worker only: one answer to outside text by the Bot's model, with
/// no tools, memory, instructions, workspace or conversation. The model can only
/// name listed files and hand back text; reading and saving stay with the Hub.
pub const ISOLATED_ANSWER_CAPABILITY: &str = "isolated-answer.v1";
pub const ISOLATED_ANSWER_METHOD: &str = "isolated.answer";
pub const ISOLATED_ANSWER_CANCEL_METHOD: &str = "isolated.cancel";
pub const ISOLATED_MESSAGE_CHARS: usize = 8_000;
pub const ISOLATED_REPLY_CHARS: usize = 20_000;
pub const ISOLATED_DOCUMENT_CHARS: usize = 200_000;
pub const ISOLATED_OPEN_LIMIT: usize = 5;
/// Serialized size of a request or result, well inside one WebSocket frame.
pub const ISOLATED_PAYLOAD_BYTES: usize = 800 * 1024;

schema! {
    fn request_id_schema() = z::uuid();
    fn file_id_schema() = z::string().regex(r"^f\d{1,3}$", "");
    fn file_name_schema() = z::string().min(1).max(255);
    pub fn isolated_exchange_schema() = z::object([("message", z::string().max(ISOLATED_MESSAGE_CHARS as f64)), ("reply", z::string().max(ISOLATED_REPLY_CHARS as f64))])
        .strict();
    pub fn isolated_unread_reason_schema() = z::choice(["too_large", "not_text", "unavailable", "over_limit"]);
    pub fn isolated_answer_request_schema() = z::object([
        ("requestId", request_id_schema()),
        ("message", z::string().min(1).max(ISOLATED_MESSAGE_CHARS as f64)),
        // The message replies to another one, whose words are not passed on.
        ("quotes", z::boolean().optional()),
        ("earlier", z::array(isolated_exchange_schema()).max(20)),
        (
            "files",
            z::array(
                z::object([("id", file_id_schema()), ("name", file_name_schema()), ("bytes", z::number().int().nonnegative())])
                    .strict(),
            )
            .max(200)
            .optional(),
        ),
        (
            "opened",
            z::array(z::object([("id", file_id_schema()), ("name", file_name_schema()), ("text", z::string())]).strict())
                .max(ISOLATED_OPEN_LIMIT as f64)
                .optional(),
        ),
        (
            "unread",
            z::array(z::object([("name", file_name_schema()), ("reason", isolated_unread_reason_schema())]).strict())
                .max(ISOLATED_OPEN_LIMIT as f64)
                .optional(),
        ),
        ("canSave", z::boolean()),
    ])
    .strict();
    pub fn isolated_cancel_request_schema() = z::object([("requestId", request_id_schema())]).strict();
    pub fn isolated_result_schema() = z::tagged(
        "type",
        [
            z::object([("type", z::literal("reply")), ("text", z::string().trim().min(1).max(ISOLATED_REPLY_CHARS as f64))]).strict(),
            z::object([("type", z::literal("open")), ("files", z::array(file_id_schema()).min(1).max(ISOLATED_OPEN_LIMIT as f64))])
                .strict(),
            z::object([
                ("type", z::literal("document")),
                ("title", z::string().trim().min(1).max(200)),
                ("summary", z::string().trim().min(1).max(ISOLATED_REPLY_CHARS as f64)),
                ("body", z::string().trim().min(1).max(ISOLATED_DOCUMENT_CHARS as f64)),
            ])
            .strict(),
            z::object([("type", z::literal("outside"))]).strict(),
        ],
    );
    pub fn isolated_answer_error_schema() = z::choice([
        "unsupported",
        "engine_outdated",
        "isolation_failed",
        "auth",
        "limit",
        "budget",
        "busy",
        "unavailable",
        "timeout",
        "cancelled",
        "failed",
    ]);
    pub fn isolated_answer_reply_schema() = z::tagged(
        "ok",
        [
            z::object([("ok", z::literal(true)), ("result", isolated_result_schema())]).strict(),
            z::object([("ok", z::literal(false)), ("error", isolated_answer_error_schema())]).strict(),
        ],
    );
}

pub fn isolated_payload_bytes(value: &Value) -> usize {
    stringify(value).len()
}
