use serde::{Deserialize, Serialize};
use tb_js::json::Value;

use crate::{HistoryAnchor, PlanItem, RunScope};

fn no(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Bound,
    Unattributed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub diff: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebSource {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_id: Option<String>,
}

/// Text from the model; `delta` says that it continues the text before it. The
/// original lets an engine leave `delta` out, and then an answer begins a new
/// paragraph while reasoning and the output of a tool continue: here the
/// adapter always says which.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TextEvent {
    pub text: String,
    #[serde(skip_serializing_if = "no")]
    pub delta: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolUse {
    pub tool_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_input: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
    #[serde(skip_serializing_if = "no")]
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<Vec<FileChange>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<WebSource>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolProgress {
    pub tool_use_id: String,
    pub text: String,
    #[serde(skip_serializing_if = "no")]
    pub delta: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResultEvent {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreground_task_ids: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskNotification {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    #[serde(skip_serializing_if = "no")]
    pub late_discussion_reply: bool,
    /// `command_output`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_kind: Option<String>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// `no_result` or `engine_exit`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// `review_timeout`, `review_failed`, `review_interrupted` or
    /// `artifact_delivery_unconfirmed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settles_current_turn: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewed_answer: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub teamwork_artifact_directives: Option<Vec<String>>,
    /// `BackgroundArtifactCall[]`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_artifacts: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collected_by_turn: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suppress_user_delivery: Option<bool>,
}

/// Work that belongs to a sub-agent or a background task.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scoped {
    pub scope: RunScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_scope: Option<RunScope>,
    pub origin: Origin,
    pub event: ScopedEvent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "no")]
    pub detached: bool,
    #[serde(default, skip_serializing_if = "no")]
    pub conversation_work: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScopedEvent {
    Thinking(TextEvent),
    AssistantText(TextEvent),
    ToolUse(ToolUse),
    ToolResult(ToolResult),
    ToolProgress(ToolProgress),
    PermissionRequest(ToolUse),
    Result(ResultEvent),
    ScopeStatus {
        /// `running`, `done`, `error`, `stopped` or `unknown`.
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
}

/// `EngineStreamEvent`, one JSON-compatible shape per `type`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum EngineStreamEvent {
    EngineRetry {
        /// `waiting`, `retrying`, `resumed`, `cancelled` or `failed`.
        status: String,
        attempt: u32,
        /// `capacity`, `connection` or `rate-limit`.
        reason: String,
        delay_ms: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    SubagentActivity {
        id: String,
        /// `started`, `interacted`, `interrupted` or `completed`.
        kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal: Option<bool>,
        agent_id: String,
        label: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    /// `status` is `started`, `finished` or `cancelled`.
    BackgroundReviewWait {
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        engine: Option<String>,
    },
    NativeInputWait {
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        engine: Option<String>,
    },
    PlanUpdate {
        todos: Vec<PlanItem>,
        #[serde(default, skip_serializing_if = "no")]
        continuation: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    ContextCompaction {
        id: String,
        /// `started`, `completed`, `failed`, `unknown` or `skipped`.
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkpoint: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        duration_ms: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    Session {
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    HistoryAnchor {
        anchor: HistoryAnchor,
    },
    AssistantText(TextEvent),
    Thinking(TextEvent),
    ToolUse(ToolUse),
    ToolResult(ToolResult),
    ToolProgress(ToolProgress),
    PermissionRequest(ToolUse),
    /// Always the tool `request_user_input_async`.
    UserInputRequest {
        tool_name: String,
        tool_input: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    Result(ResultEvent),
    BackgroundTaskStarted {
        #[serde(skip_serializing_if = "Option::is_none")]
        origin: Option<Origin>,
        task_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
    BackgroundTaskFinished {
        #[serde(skip_serializing_if = "Option::is_none")]
        origin: Option<Origin>,
        task_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output_file: Option<String>,
    },
    TaskNotification(Box<TaskNotification>),
    Scoped(Box<Scoped>),
}

impl EngineStreamEvent {
    /// `event.type`
    pub fn type_name(&self) -> &'static str {
        use EngineStreamEvent as Event;
        match self {
            Event::EngineRetry { .. } => "engine_retry",
            Event::SubagentActivity { .. } => "subagent_activity",
            Event::BackgroundReviewWait { .. } => "background_review_wait",
            Event::NativeInputWait { .. } => "native_input_wait",
            Event::PlanUpdate { .. } => "plan_update",
            Event::ContextCompaction { .. } => "context_compaction",
            Event::Session { .. } => "session",
            Event::HistoryAnchor { .. } => "history_anchor",
            Event::AssistantText(_) => "assistant_text",
            Event::Thinking(_) => "thinking",
            Event::ToolUse(_) => "tool_use",
            Event::ToolResult(_) => "tool_result",
            Event::ToolProgress(_) => "tool_progress",
            Event::PermissionRequest(_) => "permission_request",
            Event::UserInputRequest { .. } => "user_input_request",
            Event::Result(_) => "result",
            Event::BackgroundTaskStarted { .. } => "background_task_started",
            Event::BackgroundTaskFinished { .. } => "background_task_finished",
            Event::TaskNotification(_) => "task_notification",
            Event::Scoped(_) => "scoped",
        }
    }
}

/// For comparing events with recorded ones of the original: `delta` written out
/// where reasoning or the progress of a tool lacks it. The original means "goes
/// on" then, an event written by this crate means `false`.
#[doc(hidden)]
pub fn with_delta(value: &Value, recorded: bool) -> Value {
    match value {
        Value::Array(items) => items.iter().map(|item| with_delta(item, recorded)).collect(),
        Value::Object(fields) => {
            let mut fields: serde_json::Map<_, _> = fields.iter().map(|(key, value)| (key.clone(), with_delta(value, recorded))).collect();
            if matches!(fields.get("type").and_then(Value::as_str), Some("thinking" | "tool_progress")) && fields.contains_key("text") {
                fields.entry("delta").or_insert(recorded.into());
            }
            fields.into()
        }
        _ => value.clone(),
    }
}
