//! `src/client-protocol/run.ts`
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tb_engine_api::{FileChange, RunScope};
use tb_js::json::ValueExt;
use tb_js::z::Schema;
use tb_js::{Value, names, schema, z};

use crate::{field, js_number, js_option};

/// Details are a bounded, separately fetched journal, never a repeated message payload.
pub const RUN_CAPABILITY: &str = "runs.v1";
pub const RUN_RECOVERY_CAPABILITY: &str = "runs.recovery.v1";
pub const RUN_SCOPES_CAPABILITY: &str = "runs.scopes.v1";
pub const RUN_FINAL_ANSWER_ELEMENT: &str = "run_final_answer";
/// The answer is visible, but completing delivery is a separate operation.
pub const RUN_DELIVERY_ANSWER_ELEMENT: &str = "run_delivery_answer";
pub const RUN_ENTRY_LIMIT: usize = 2000;
pub const RUN_BYTE_LIMIT: usize = 8 * 1024 * 1024;

names! {
    EntryKind { Text = "text", Thinking = "thinking", Tool = "tool", Plan = "plan", Question = "question" }
    EntryStatus {
        Running = "running", Waiting = "waiting", Done = "done", Error = "error", Unknown = "unknown", Stopped = "stopped",
    }
    RunPhase {
        Thinking = "thinking", Working = "working", Answering = "answering", WaitingApproval = "waiting_approval",
        WaitingAnswer = "waiting_answer", Stopping = "stopping", Delivering = "delivering", Done = "done",
        Partial = "partial", Error = "error", Stopped = "stopped", Interrupted = "interrupted",
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunSource {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// One line of a run's journal; `run_entry_schema` checks its limits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunEntry {
    pub seq: i64,
    pub revision: i64,
    pub kind: EntryKind,
    pub status: EntryStatus,
    #[serde(serialize_with = "js_number")]
    pub at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none", serialize_with = "js_option")]
    pub ended_at: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<RunScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none", serialize_with = "js_option")]
    pub duration_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<Vec<FileChange>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<RunSource>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
}

impl RunEntry {
    pub fn new(seq: i64, revision: i64, kind: EntryKind, status: EntryStatus, at: f64) -> Self {
        Self {
            seq,
            revision,
            kind,
            status,
            at,
            ended_at: None,
            call_id: None,
            name: None,
            scope: None,
            text: None,
            input: None,
            output: None,
            exit_code: None,
            duration_ms: None,
            changes: None,
            sources: None,
            truncated: None,
        }
    }
}

/// The state of a run as cards show it; `run_summary_schema` checks its limits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSummary {
    /// Always 1.
    pub version: u8,
    pub id: String,
    pub revision: i64,
    pub phase: RunPhase,
    #[serde(serialize_with = "js_number")]
    pub started_at: f64,
    #[serde(serialize_with = "js_number")]
    pub updated_at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none", serialize_with = "js_option")]
    pub ended_at: Option<f64>,
    pub count: i64,
    pub completed: i64,
    pub failed: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<RunEntry>,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details_unavailable: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopedJournal {
    pub run_id: String,
    pub revision: i64,
    pub pending: bool,
}

/// `{ kind, name }` of a journal entry that reports context upkeep.
pub fn is_context_maintenance(kind: EntryKind, name: Option<&str>) -> bool {
    kind == EntryKind::Text && matches!(name, Some("context_compaction" | "context_checkpoint"))
}

schema! {
    fn short() = z::string().max(512);
    pub fn run_scope_schema() = z::object([
        ("id", z::string().min(1).max(128)),
        ("kind", z::choice(["subagent", "background"])),
        ("parentId", z::string().min(1).max(128).optional()),
        ("parentCallId", short().optional()),
        ("label", short().optional()),
    ])
    .strict();
    pub fn run_entry_schema() = z::object([
        ("seq", z::number().int().positive()),
        ("revision", z::number().int().positive()),
        ("kind", z::choice(["text", "thinking", "tool", "plan", "question"])),
        ("status", z::choice(["running", "waiting", "done", "error", "unknown", "stopped"])),
        ("at", z::number().nonnegative()),
        ("endedAt", z::number().nonnegative().optional()),
        ("callId", short().optional()),
        ("name", short().optional()),
        ("scope", run_scope_schema().optional()),
        ("text", z::string().max(32768).optional()),
        ("input", z::string().max(32768).optional()),
        ("output", z::string().max(65536).optional()),
        ("exitCode", z::number().int().optional()),
        ("durationMs", z::number().nonnegative().optional()),
        (
            "changes",
            z::array(z::object([("path", z::string().max(2048)), ("diff", z::string().max(32768))]).strict()).max(20).optional(),
        ),
        ("sources", z::array(z::object([("url", z::string().max(4096)), ("title", short().optional())]).strict()).max(30).optional()),
        ("truncated", z::boolean().optional()),
    ])
    .strict();
    pub fn run_summary_schema() = z::object([
        ("version", z::literal(1)),
        ("id", z::string().regex(r"^[\w-]{1,128}$", "")),
        ("revision", z::number().int().nonnegative()),
        (
            "phase",
            z::choice([
                "thinking",
                "working",
                "answering",
                "waiting_approval",
                "waiting_answer",
                "stopping",
                "delivering",
                "done",
                "partial",
                "error",
                "stopped",
                "interrupted",
            ]),
        ),
        ("startedAt", z::number().nonnegative()),
        ("updatedAt", z::number().nonnegative()),
        ("endedAt", z::number().nonnegative().optional()),
        ("count", z::number().int().nonnegative()),
        ("completed", z::number().int().nonnegative()),
        ("failed", z::number().int().nonnegative()),
        ("current", run_entry_schema().optional()),
        ("truncated", z::boolean()),
        ("model", short().optional()),
        ("effort", short().optional()),
        ("detailsUnavailable", z::boolean().optional()),
    ])
    .strict();
}

pub fn is_run_active(phase: RunPhase) -> bool {
    !matches!(phase, RunPhase::Done | RunPhase::Partial | RunPhase::Error | RunPhase::Stopped | RunPhase::Interrupted)
}

/// `block.extra?.[key]` when it fits the schema.
fn hint<T: DeserializeOwned>(block: &Value, key: &str, schema: &Schema) -> Option<T> {
    serde_json::from_value(schema.ok(block.prop("extra")?.prop(key)?)?).ok()
}

/// Foreground runs only: callers may use these to control the current turn.
pub fn native_run(block: &Value) -> Option<RunSummary> {
    hint(block, "nativeRun", &run_summary_schema())
}

schema! {
    /// Structured terminal stop reason kept outside strict v1 nativeRun so older clients
    /// still parse the run summary while current clients and wait callers can distinguish
    /// elapsed runtime limits, inactivity stops, and manual cancellations without parsing prose.
    pub fn run_stop_reason_schema() = z::choice(["runtime_limit", "inactivity_timeout", "cancelled"]);
    pub fn run_outcome_hint_schema() = z::object([
        ("runId", field(&run_summary_schema(), "id")),
        ("revision", field(&run_summary_schema(), "revision")),
        ("reason", run_stop_reason_schema()),
        ("limitMinutes", z::number().int().positive().max(100_000).optional()),
    ])
    .strict();
}

/// Explicitly opt in to read-only scoped reports for rendering and lifecycle.
pub fn any_run(block: &Value) -> Option<RunSummary> {
    native_run(block).or_else(|| hint(block, "scopedRun", &run_summary_schema()))
}

schema! {
    /// Kept outside the strict v1 summary so old clients can still parse nativeRun.
    pub fn scoped_journal_schema() = z::object([("runId", field(&run_summary_schema(), "id")), ("revision", z::number().int().nonnegative()), ("pending", z::boolean())])
        .strict();
}

pub fn scoped_journal(block: &Value, run: &RunSummary) -> Option<ScopedJournal> {
    let journal: ScopedJournal = hint(block, "scopedJournal", &scoped_journal_schema())?;
    (journal.run_id == run.id && journal.revision == run.revision).then_some(journal)
}
