//! `src/gateway/control.ts`: messages between the worker and the Hub process
//! that started it. The optional request ID keeps older supervisors working;
//! newer callers wait for the matching receipt.
use tb_js::{Value, obj, schema, z};
use tb_protocol::index::id_schema;

schema! {
    pub fn restart_request_schema() = z::strict([
        ("type", z::choice(["restart.whenIdle", "drain.whenIdle"])),
        ("requestId", id_schema().optional()),
    ]);
}
schema! {
    pub fn cancel_drain_request_schema() = z::strict([("type", z::literal("drain.cancel")), ("requestId", id_schema().optional())]);
}
schema! {
    pub fn drain_status_request_schema() = z::strict([("type", z::literal("drain.status")), ("requestId", id_schema()), ("drainId", id_schema())]);
}
schema! {
    pub fn drain_commit_schema() = z::strict([("type", z::literal("drain.commit")), ("drainId", id_schema())]);
}
schema! {
    pub fn manual_restart_request_schema() = z::strict([
        ("type", z::choice(["restart.manual.start", "restart.manual.status", "restart.manual.cancel"])),
        ("generation", id_schema()),
        ("requestId", id_schema()),
    ]);
}
schema! {
    pub fn shutdown_request_schema() = z::strict([("type", z::literal("shutdown.now"))]);
}

/// Work that keeps the worker from going quiet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrainBlocker {
    pub bot_id: String,
    pub conversation_key: Option<String>,
    pub kind: &'static str,
    pub count: usize,
}

impl DrainBlocker {
    pub fn value(&self) -> Value {
        obj! {
            "botId": self.bot_id.as_str(), "type": self.kind, "count": self.count,
            "conversationKey" ?: self.conversation_key.as_deref()
        }
    }
}

/// `ManagedRestartReceipt["phase"]`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartPhase {
    Waiting,
    Retiring,
    Required,
    Draining,
    Cancelled,
    Absent,
    Unavailable,
}

impl RestartPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Retiring => "retiring",
            Self::Required => "required",
            Self::Draining => "draining",
            Self::Cancelled => "cancelled",
            Self::Absent => "absent",
            Self::Unavailable => "unavailable",
        }
    }
}
