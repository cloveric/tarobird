//! `src/client-protocol/pi-session.ts`
use tb_js::{schema, z};

use crate::pi_commands::pi_session_command_schema;

/// Live conversation controls; these do not alter the Bot's defaults.
pub const PI_SESSION_CAPABILITY: &str = "pi.session.v1";

schema! {
    fn id() = z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "");
    pub fn pi_session_thinking_schema() = z::choice(["off", "minimal", "low", "medium", "high", "xhigh", "max"]);
    pub fn pi_session_ui_schema() = z::object([
        (
            "status",
            z::record(z::string().max(80), z::string().max(1000))
                .refine(|value| value.as_object().is_some_and(|entries| entries.len() <= 20)),
        ),
        (
            "widgets",
            z::record(
                z::string().max(80),
                z::object([
                    ("lines", z::array(z::string().max(1000)).max(20)),
                    ("placement", z::choice(["aboveEditor", "belowEditor"])),
                ])
                .strict(),
            )
            .refine(|value| value.as_object().is_some_and(|entries| entries.len() <= 10)),
        ),
        ("title", z::string().max(200).optional()),
    ])
    .strict();
    pub fn pi_session_state_schema() = z::object([
        // Opaque identity of this conversation's current live native worker, not a resumable session id.
        ("token", id()),
        ("model", z::string().min(1).max(512).optional()),
        ("modelSource", z::choice(["ticket", "session", "bot-default", "native"])),
        ("thinking", pi_session_thinking_schema()),
        ("thinkingLevels", z::array(pi_session_thinking_schema()).max(7)),
        (
            "choices",
            z::array(
                z::object([
                    ("id", z::string().min(1).max(512)),
                    ("label", z::string().max(700)),
                    ("provider", z::string().max(512)),
                    ("modelId", z::string().max(512)),
                    ("efforts", z::array(z::union([z::literal(""), pi_session_thinking_schema()])).max(8)),
                ])
                .strict(),
            )
            .max(5000),
        ),
        ("commands", z::array(pi_session_command_schema()).max(2000).optional()),
        ("busy", z::boolean()),
        ("bridge", z::choice(["connected", "unavailable"])),
        ("ui", pi_session_ui_schema()),
    ])
    .strict();
    pub fn pi_session_snapshot_schema() = z::object([("supported", z::boolean()), ("session", pi_session_state_schema().optional())]).strict();
    pub fn pi_session_change_schema() = z::object([
        ("botId", id()),
        ("requestId", id()),
        ("expectedSession", id()),
        ("action", z::choice(["model", "thinking"])),
        ("value", z::string().min(1).max(512).nullable()),
    ])
    .strict();
    /// * Why an `invalid` change was refused. Sent only to a client that asks for it (`?detail=1`):
    /// the result schema is strict, so an older App would otherwise fail to read the answer.
    pub fn pi_session_rejection_schema() = z::object([
        (
            "kind",
            z::choice([
                "model_invalid",
                "model_not_found",
                "provider_unavailable",
                "model_unavailable",
                "default_unavailable",
                "thinking_invalid",
                "thinking_unsupported",
            ]),
        ),
        ("allowed", z::array(pi_session_thinking_schema()).max(7).optional()),
    ])
    .strict();
    pub fn pi_session_result_schema() = z::object([
        ("outcome", z::choice(["accepted", "rejected", "unknown"])),
        ("reason", z::choice(["unsupported", "stale", "not_ready", "invalid", "uncertain"]).optional()),
        ("detail", pi_session_rejection_schema().optional()),
    ])
    .strict();
}
