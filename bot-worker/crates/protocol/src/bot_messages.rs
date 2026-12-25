//! `src/client-protocol/bot-messages.ts`
use tb_js::{re, schema, z};

schema! {
    fn id() = z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "");
    pub fn bot_source_schema() = z::object([
        ("hostId", id()),
        ("hostName", z::string().max(256)),
        ("botId", id()),
        ("botName", z::string().max(256)),
        ("requestId", id()),
        ("hops", z::number().int().min(1).max(3)),
    ])
    .strict();
    /// Authoritative delivery-bound terminal outcome persisted on the input delivery
    /// record so `messages wait` remains accurate even across 200+ reply truncation or
    /// when a run card fails to publish and falls back to plain text.
    pub fn delivery_turn_outcome_schema() = z::object([
        ("outcome", z::choice(["completed", "runtime_limit", "inactivity_timeout", "cancelled", "failed", "incomplete"])),
        ("limitMinutes", z::number().int().positive().max(10080).optional()),
        ("cancellationUnconfirmed", z::literal(true).optional()),
    ])
    .strict();
}

/// A slash command. Bots may talk to each other but never control each other.
pub fn is_bot_control(text: &str) -> bool {
    re!(r"^\s*\/[a-z][\w.-]*(?:@[\w-]+)?(?=\s|$)", "iu").test(text)
}
