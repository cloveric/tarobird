//! `src/state/board-store-schema.ts`
//!
//! Records that the original only passes through (`BoardTaskActor`) are thin
//! wrappers over the JSON object. Records that change are structs; keys they
//! do not know stay in `extra`, in the order the original would store them.
use tb_js::json::{Map, Value};
use tb_js::z::{self, Schema};
use tb_js::{names, number};

names! {
    BoardTaskStatus {
        Triage = "triage",
        Todo = "todo",
        Scheduled = "scheduled",
        Ready = "ready",
        Running = "running",
        Review = "review",
        Blocked = "blocked",
        Done = "done",
        Archived = "archived",
    }
    BoardTaskPriority { Low = "low", Normal = "normal", High = "high", Urgent = "urgent" }
    /// `Done` is retained as a read-compatible alias for pre-SQLite records.
    BoardTaskRunStatus {
        Running = "running",
        ReviewRequested = "review_requested",
        Succeeded = "succeeded",
        Done = "done",
        Failed = "failed",
        Blocked = "blocked",
        Cancelled = "cancelled",
        TimedOut = "timed_out",
    }
    BoardTaskWorkspaceMode { Default = "default", Dir = "dir", Worktree = "worktree", Scratch = "scratch" }
    BoardDispatcherPolicy { Manual = "manual", Automatic = "automatic" }
}

fn optional_text() -> Schema {
    z::string().optional()
}
fn optional_name() -> Schema {
    z::string().min(1).optional()
}
fn optional_count() -> Schema {
    z::number().int().nonnegative().optional()
}

tb_js::schema! {
    pub fn board_task_actor_schema() = z::object([
        ("chatId", z::number()),
        ("userId", z::number()),
        ("messageThreadId", z::number().optional()),
        ("conversationKey", z::string().min(1)),
    ]).passthrough();

    pub fn board_task_run_schema() = z::object([
        ("id", z::string().min(1)),
        ("status", BoardTaskRunStatus::schema()),
        ("startedAt", z::string()),
        ("lastHeartbeatAt", optional_text()),
        ("heartbeatNote", optional_text()),
        ("completedAt", optional_text()),
        ("summary", optional_text()),
        ("error", optional_text()),
        ("logText", optional_text()),
        ("inputTokens", optional_count()),
        ("outputTokens", optional_count()),
        ("costUsd", z::number().nonnegative().optional()),
        ("attempt", z::number().int().positive().optional()),
        ("engine", optional_name()),
        ("model", optional_name()),
        ("effort", optional_name()),
        ("dispatchTarget", optional_name()),
    ]).passthrough();

    pub fn board_checklist_item_schema() = z::object([
        ("id", z::string().min(1)),
        ("text", z::string().min(1)),
        ("done", z::boolean()),
        ("createdAt", z::string()),
        ("completedAt", optional_text()),
    ]).passthrough();

    pub fn board_artifact_schema() = z::object([
        ("kind", z::string().min(1)),
        ("value", z::string().min(1)),
        ("createdAt", optional_text()),
    ]).passthrough();

    pub fn board_review_gate_schema() = z::object([
        ("required", z::boolean()),
        ("reviewer", optional_text()),
    ]).passthrough();

    pub fn board_task_workspace_schema() = z::object([
        ("mode", BoardTaskWorkspaceMode::schema()),
        ("path", optional_name()),
        ("branch", optional_name()),
    ]).passthrough();

    pub fn board_task_execution_schema() = z::object([
        ("engine", optional_name()),
        ("model", optional_name()),
        ("effort", optional_name()),
        ("timeoutMs", optional_count()),
        ("maxRetries", optional_count()),
    ]).passthrough();

    pub fn board_task_record_schema() = z::object([
        ("id", z::string().min(1)),
        ("boardSlug", optional_name()),
        ("parentTaskId", optional_name()),
        ("title", z::string().min(1)),
        ("status", BoardTaskStatus::schema()),
        ("createdAt", z::string()),
        ("updatedAt", z::string()),
        ("completedAt", optional_text()),
        ("description", optional_text()),
        ("acceptanceCriteria", z::array(z::string()).optional()),
        ("priority", BoardTaskPriority::schema().optional()),
        ("labels", z::array(z::string()).optional()),
        ("checklist", z::array(board_checklist_item_schema()).optional()),
        ("artifacts", z::array(board_artifact_schema()).optional()),
        ("review", board_review_gate_schema().optional()),
        ("summary", optional_text()),
        ("blockedReason", optional_text()),
        ("assignee", optional_text()),
        ("dependencies", z::array(z::string()).optional()),
        ("runs", z::array(board_task_run_schema()).optional()),
        ("workspace", board_task_workspace_schema().optional()),
        ("scheduledAt", optional_text()),
        ("timezone", optional_name()),
        ("execution", board_task_execution_schema().optional()),
        ("revision", z::number().int().positive().optional()),
        ("archivedFromStatus", BoardTaskStatus::schema().optional()),
        ("retryCount", optional_count()),
        ("nextRetryAt", optional_text()),
        ("createdBy", board_task_actor_schema()),
    ]).passthrough();

    pub fn board_store_state_schema() = z::object([
        ("nextTaskId", z::number().optional()),
        ("nextRunId", z::number().optional()),
        ("limits", z::object([
            ("global", z::number().optional()),
            ("perAssignee", z::number().optional()),
            ("perConversation", z::number().optional()),
        ]).passthrough().optional()),
        ("tasks", z::array(board_task_record_schema()).optional()),
    ]).passthrough();
}

/// Who did something: `chatId`, `userId`, `messageThreadId?` and
/// `conversationKey`, plus whatever else the caller stored with it.
#[derive(Clone, Debug, PartialEq)]
pub struct BoardTaskActor(pub Map<String, Value>);

impl BoardTaskActor {
    pub fn new(chat_id: i64, user_id: i64, message_thread_id: Option<i64>, conversation_key: &str) -> Self {
        let mut map = Map::new();
        map.insert("chatId".into(), chat_id.into());
        map.insert("userId".into(), user_id.into());
        if let Some(thread) = message_thread_id {
            map.insert("messageThreadId".into(), thread.into());
        }
        map.insert("conversationKey".into(), conversation_key.into());
        Self(map)
    }

    pub fn conversation_key(&self) -> &str {
        self.0.get("conversationKey").and_then(Value::as_str).unwrap_or("")
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.0.clone())
    }
}

/// Takes known keys out of a validated object; what is left is `extra`.
struct Fields(Map<String, Value>);

impl Fields {
    fn new(value: Value) -> Self {
        match value {
            Value::Object(map) => Self(map),
            _ => Self(Map::new()),
        }
    }
    fn take(&mut self, key: &str) -> Option<Value> {
        // `remove` would move the last key into the gap.
        self.0.shift_remove(key)
    }
    fn text(&mut self, key: &str) -> String {
        self.opt(key).unwrap_or_default()
    }
    fn opt(&mut self, key: &str) -> Option<String> {
        match self.take(key) {
            Some(Value::String(text)) => Some(text),
            _ => None,
        }
    }
    fn int(&mut self, key: &str) -> Option<i64> {
        tb_js::json::safe_integer(&self.take(key)?)
    }
    fn list(&mut self, key: &str) -> Vec<Value> {
        match self.take(key) {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        }
    }
    fn texts(&mut self, key: &str) -> Vec<String> {
        self.list(key)
            .into_iter()
            .filter_map(|value| match value {
                Value::String(text) => Some(text),
                _ => None,
            })
            .collect()
    }
}

fn put(map: &mut Map<String, Value>, key: &str, value: Option<impl Into<Value>>) {
    if let Some(value) = value {
        map.insert(key.to_owned(), value.into());
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoardTaskRun {
    pub id: String,
    pub status: BoardTaskRunStatus,
    pub started_at: String,
    pub last_heartbeat_at: Option<String>,
    pub heartbeat_note: Option<String>,
    pub completed_at: Option<String>,
    pub summary: Option<String>,
    pub error: Option<String>,
    pub log_text: Option<String>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cost_usd: Option<f64>,
    /// `attempt`, `engine`, `model`, `effort`, `dispatchTarget` and unknown keys.
    pub extra: Map<String, Value>,
}

impl BoardTaskRun {
    pub fn started(id: String, started_at: String) -> Self {
        Self {
            id,
            status: BoardTaskRunStatus::Running,
            started_at,
            last_heartbeat_at: None,
            heartbeat_note: None,
            completed_at: None,
            summary: None,
            error: None,
            log_text: None,
            input_tokens: None,
            output_tokens: None,
            cost_usd: None,
            extra: Map::new(),
        }
    }

    pub fn attempt(&self) -> Option<i64> {
        self.extra.get("attempt").and_then(tb_js::json::safe_integer)
    }

    fn from_value(value: Value) -> Self {
        let mut fields = Fields::new(value);
        Self {
            id: fields.text("id"),
            status: BoardTaskRunStatus::from_name(&fields.text("status")).unwrap_or(BoardTaskRunStatus::Running),
            started_at: fields.text("startedAt"),
            last_heartbeat_at: fields.opt("lastHeartbeatAt"),
            heartbeat_note: fields.opt("heartbeatNote"),
            completed_at: fields.opt("completedAt"),
            summary: fields.opt("summary"),
            error: fields.opt("error"),
            log_text: fields.opt("logText"),
            input_tokens: fields.int("inputTokens"),
            output_tokens: fields.int("outputTokens"),
            cost_usd: fields.take("costUsd").and_then(|cost| cost.as_f64()),
            extra: fields.0,
        }
    }

    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        put(&mut map, "id", Some(self.id.as_str()));
        put(&mut map, "status", Some(self.status));
        put(&mut map, "startedAt", Some(self.started_at.as_str()));
        put(&mut map, "lastHeartbeatAt", self.last_heartbeat_at.as_deref());
        put(&mut map, "heartbeatNote", self.heartbeat_note.as_deref());
        put(&mut map, "completedAt", self.completed_at.as_deref());
        put(&mut map, "summary", self.summary.as_deref());
        put(&mut map, "error", self.error.as_deref());
        put(&mut map, "logText", self.log_text.as_deref());
        put(&mut map, "inputTokens", self.input_tokens);
        put(&mut map, "outputTokens", self.output_tokens);
        put(&mut map, "costUsd", self.cost_usd);
        map.extend(self.extra.clone());
        Value::Object(map)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoardChecklistItem {
    pub id: String,
    pub text: String,
    pub done: bool,
    pub created_at: String,
    pub completed_at: Option<String>,
    pub extra: Map<String, Value>,
}

impl BoardChecklistItem {
    fn from_value(value: Value) -> Self {
        let mut fields = Fields::new(value);
        Self {
            id: fields.text("id"),
            text: fields.text("text"),
            done: fields.take("done") == Some(Value::Bool(true)),
            created_at: fields.text("createdAt"),
            completed_at: fields.opt("completedAt"),
            extra: fields.0,
        }
    }

    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        put(&mut map, "id", Some(self.id.as_str()));
        put(&mut map, "text", Some(self.text.as_str()));
        put(&mut map, "done", Some(self.done));
        put(&mut map, "createdAt", Some(self.created_at.as_str()));
        put(&mut map, "completedAt", self.completed_at.as_deref());
        map.extend(self.extra.clone());
        Value::Object(map)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoardArtifact {
    pub kind: String,
    pub value: String,
    pub created_at: Option<String>,
    pub extra: Map<String, Value>,
}

impl BoardArtifact {
    fn from_value(value: Value) -> Self {
        let mut fields = Fields::new(value);
        Self { kind: fields.text("kind"), value: fields.text("value"), created_at: fields.opt("createdAt"), extra: fields.0 }
    }

    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        put(&mut map, "kind", Some(self.kind.as_str()));
        put(&mut map, "value", Some(self.value.as_str()));
        put(&mut map, "createdAt", self.created_at.as_deref());
        map.extend(self.extra.clone());
        Value::Object(map)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoardReviewGate {
    pub required: bool,
    pub reviewer: Option<String>,
}

impl BoardReviewGate {
    pub fn to_value(&self) -> Value {
        tb_js::obj! { "required": self.required, "reviewer" ?: self.reviewer.as_deref() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoardTaskWorkspace {
    pub mode: BoardTaskWorkspaceMode,
    pub path: Option<String>,
    pub branch: Option<String>,
}

impl BoardTaskWorkspace {
    fn from_value(value: Value) -> Self {
        let mut fields = Fields::new(value);
        Self {
            mode: BoardTaskWorkspaceMode::from_name(&fields.text("mode")).unwrap_or(BoardTaskWorkspaceMode::Default),
            path: fields.opt("path"),
            branch: fields.opt("branch"),
        }
    }

    pub fn to_value(&self) -> Value {
        tb_js::obj! { "mode": self.mode.as_str(), "path" ?: self.path.as_deref(), "branch" ?: self.branch.as_deref() }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoardTaskExecution {
    pub engine: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub timeout_ms: Option<i64>,
    pub max_retries: Option<i64>,
}

impl BoardTaskExecution {
    fn from_value(value: Value) -> Self {
        let mut fields = Fields::new(value);
        Self {
            engine: fields.opt("engine"),
            model: fields.opt("model"),
            effort: fields.opt("effort"),
            timeout_ms: fields.int("timeoutMs"),
            max_retries: fields.int("maxRetries"),
        }
    }

    pub fn to_value(&self) -> Value {
        tb_js::obj! {
            "engine" ?: self.engine.as_deref(),
            "model" ?: self.model.as_deref(),
            "effort" ?: self.effort.as_deref(),
            "timeoutMs" ?: self.timeout_ms,
            "maxRetries" ?: self.max_retries,
        }
    }
}

/// JavaScript numbers: whole, but as large as a hand-edited file says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoardWipLimits {
    pub global: f64,
    pub per_assignee: f64,
    pub per_conversation: f64,
}

impl BoardWipLimits {
    pub fn to_value(&self) -> Value {
        tb_js::obj! { "global": number::to_value(self.global), "perAssignee": number::to_value(self.per_assignee), "perConversation": number::to_value(self.per_conversation) }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoardTaskRecord {
    pub id: String,
    pub board_slug: String,
    pub parent_task_id: Option<String>,
    pub title: String,
    pub status: BoardTaskStatus,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
    pub description: Option<String>,
    pub acceptance_criteria: Vec<String>,
    pub priority: BoardTaskPriority,
    pub labels: Vec<String>,
    pub checklist: Vec<BoardChecklistItem>,
    pub artifacts: Vec<BoardArtifact>,
    pub review: BoardReviewGate,
    pub summary: Option<String>,
    pub blocked_reason: Option<String>,
    pub assignee: Option<String>,
    pub dependencies: Vec<String>,
    pub runs: Vec<BoardTaskRun>,
    pub workspace: Option<BoardTaskWorkspace>,
    pub scheduled_at: Option<String>,
    pub timezone: Option<String>,
    pub execution: BoardTaskExecution,
    pub revision: i64,
    pub created_by: BoardTaskActor,
    /// `archivedFromStatus`, `retryCount`, `nextRetryAt` and unknown keys: the
    /// content of the column `extensions_json`.
    pub extra: Map<String, Value>,
}

impl BoardTaskRecord {
    /// From an object the schema accepted; missing keys get their defaults.
    pub(crate) fn from_value(value: Value) -> Self {
        let mut fields = Fields::new(value);
        let review = fields.take("review").unwrap_or_default();
        Self {
            id: fields.text("id"),
            board_slug: fields.text("boardSlug"),
            parent_task_id: fields.opt("parentTaskId"),
            title: fields.text("title"),
            status: BoardTaskStatus::from_name(&fields.text("status")).unwrap_or(BoardTaskStatus::Todo),
            created_at: fields.text("createdAt"),
            updated_at: fields.text("updatedAt"),
            completed_at: fields.opt("completedAt"),
            description: fields.opt("description"),
            acceptance_criteria: fields.texts("acceptanceCriteria"),
            priority: BoardTaskPriority::from_name(&fields.text("priority")).unwrap_or(BoardTaskPriority::Normal),
            labels: fields.texts("labels"),
            checklist: fields.list("checklist").into_iter().map(BoardChecklistItem::from_value).collect(),
            artifacts: fields.list("artifacts").into_iter().map(BoardArtifact::from_value).collect(),
            review: BoardReviewGate {
                required: review.get("required") == Some(&Value::Bool(true)),
                reviewer: review.get("reviewer").and_then(Value::as_str).map(str::to_owned),
            },
            summary: fields.opt("summary"),
            blocked_reason: fields.opt("blockedReason"),
            assignee: fields.opt("assignee"),
            dependencies: fields.texts("dependencies"),
            runs: fields.list("runs").into_iter().map(BoardTaskRun::from_value).collect(),
            workspace: fields.take("workspace").map(BoardTaskWorkspace::from_value),
            scheduled_at: fields.opt("scheduledAt"),
            timezone: fields.opt("timezone"),
            execution: fields.take("execution").map(BoardTaskExecution::from_value).unwrap_or_default(),
            revision: fields.int("revision").unwrap_or(0),
            created_by: BoardTaskActor(Fields::new(fields.take("createdBy").unwrap_or_default()).0),
            extra: fields.0,
        }
    }

    pub fn retry_count(&self) -> i64 {
        self.extra.get("retryCount").and_then(tb_js::json::safe_integer).unwrap_or(0)
    }

    pub fn next_retry_at(&self) -> Option<&str> {
        self.extra.get("nextRetryAt").and_then(Value::as_str)
    }

    /// The run a worker is on, `[...runs].reverse().find(running)`.
    pub fn active_run(&self) -> Option<&BoardTaskRun> {
        self.runs.iter().rev().find(|run| run.status == BoardTaskRunStatus::Running)
    }

    pub fn active_run_mut(&mut self) -> Option<&mut BoardTaskRun> {
        self.runs.iter_mut().rev().find(|run| run.status == BoardTaskRunStatus::Running)
    }

    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        put(&mut map, "id", Some(self.id.as_str()));
        put(&mut map, "boardSlug", Some(self.board_slug.as_str()));
        put(&mut map, "parentTaskId", self.parent_task_id.as_deref());
        put(&mut map, "title", Some(self.title.as_str()));
        put(&mut map, "status", Some(self.status));
        put(&mut map, "createdAt", Some(self.created_at.as_str()));
        put(&mut map, "updatedAt", Some(self.updated_at.as_str()));
        put(&mut map, "completedAt", self.completed_at.as_deref());
        put(&mut map, "description", self.description.as_deref());
        put(&mut map, "acceptanceCriteria", Some(self.acceptance_criteria.clone()));
        put(&mut map, "priority", Some(self.priority));
        put(&mut map, "labels", Some(self.labels.clone()));
        put(&mut map, "checklist", Some(self.checklist.iter().map(BoardChecklistItem::to_value).collect::<Vec<_>>()));
        put(&mut map, "artifacts", Some(self.artifacts.iter().map(BoardArtifact::to_value).collect::<Vec<_>>()));
        put(&mut map, "review", Some(self.review.to_value()));
        put(&mut map, "summary", self.summary.as_deref());
        put(&mut map, "blockedReason", self.blocked_reason.as_deref());
        put(&mut map, "assignee", self.assignee.as_deref());
        put(&mut map, "dependencies", Some(self.dependencies.clone()));
        put(&mut map, "runs", Some(self.runs.iter().map(BoardTaskRun::to_value).collect::<Vec<_>>()));
        put(&mut map, "workspace", self.workspace.as_ref().map(BoardTaskWorkspace::to_value));
        put(&mut map, "scheduledAt", self.scheduled_at.as_deref());
        put(&mut map, "timezone", self.timezone.as_deref());
        put(&mut map, "execution", Some(self.execution.to_value()));
        put(&mut map, "revision", Some(self.revision));
        put(&mut map, "createdBy", Some(self.created_by.to_value()));
        map.extend(self.extra.clone());
        Value::Object(map)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoardStoreState {
    pub next_task_id: f64,
    pub next_run_id: f64,
    pub limits: BoardWipLimits,
    pub tasks: Vec<BoardTaskRecord>,
}

impl BoardStoreState {
    pub fn to_value(&self) -> Value {
        tb_js::obj! {
            "nextTaskId": number::to_value(self.next_task_id),
            "nextRunId": number::to_value(self.next_run_id),
            "limits": self.limits.to_value(),
            "tasks": self.tasks.iter().map(BoardTaskRecord::to_value).collect::<Vec<_>>(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoardSettings {
    pub limits: BoardWipLimits,
    pub lease_duration_ms: f64,
    pub default_timeout_ms: f64,
    pub default_max_retries: f64,
    pub retry_base_delay_ms: f64,
    pub circuit_breaker_threshold: f64,
    pub circuit_breaker_cooldown_ms: f64,
    pub consecutive_infrastructure_failures: f64,
    pub circuit_open_until: Option<String>,
    pub automatic_review: bool,
}

/// The parts of a board row that the worker looks at.
#[derive(Clone, Debug, PartialEq)]
pub struct BoardRecord {
    pub id: i64,
    pub slug: String,
    pub settings: BoardSettings,
    pub revision: i64,
}

/// The parts of a stored event that replaying an idempotent call looks at.
#[derive(Clone, Debug, PartialEq)]
pub struct BoardEvent {
    pub board_slug: String,
    pub task_id: Option<String>,
    pub run_id: Option<String>,
    pub event_type: String,
    pub payload: Map<String, Value>,
}
