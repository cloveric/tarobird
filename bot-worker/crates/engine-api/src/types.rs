use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use tb_js::json::{Map, Value};
use tb_js::promise::LocalFuture;
use tb_js::{AbortSignal, JsError, Promise, Res, names};

use crate::EngineStreamEvent;

names! {
    Engine {
        Codex = "codex", Claude = "claude", Antigravity = "antigravity", Kimi = "kimi", Deepseek = "deepseek",
        Pi = "pi", Omp = "omp", Opencode = "opencode", CustomAcp = "custom-acp",
    }
    Effort {
        Off = "off", Minimal = "minimal", Low = "low", Medium = "medium", High = "high", Xhigh = "xhigh",
        Max = "max", Ultra = "ultra", Persistent = "persistent",
    }
    Locale { En = "en", Zh = "zh", Ja = "ja" }
    ScopeKind { Subagent = "subagent", Background = "background" }
    PlanStatus { Pending = "pending", InProgress = "in_progress", Completed = "completed" }
    SpeedTier {
        /// Follow the engine's own default.
        Follow = "", Default = "default", Priority = "priority", Ultrafast = "ultrafast", Flex = "flex", Fast = "fast",
    }
    NativeInputState {
        Queued = "queued", Dequeued = "dequeued", Received = "received", Cancelled = "cancelled",
        Dropped = "dropped", Unknown = "unknown",
    }
    NativeInputAction { SendNow = "send-now", Cancel = "cancel" }
    ControlOutcome { Accepted = "accepted", Rejected = "rejected", Unknown = "unknown" }
    TaskStatus { Running = "running", Done = "done", Error = "error", Stopped = "stopped", Unknown = "unknown" }
    HistoryBoundary { BeforeInput = "before-input", AfterTurn = "after-turn", Whole = "whole" }
    HistoryBlocked {
        Busy = "busy", GoalActive = "goal_active", BackgroundWork = "background_work", NotReady = "not_ready",
        SourceMissing = "source_missing",
    }
    HistoryRejection {
        Unsupported = "unsupported", Busy = "busy", GoalActive = "goal_active", BackgroundWork = "background_work",
        NotReady = "not_ready", SourceMissing = "source_missing", SourceChanged = "source_changed",
        AnchorUnavailable = "anchor_unavailable", Cancelled = "cancelled",
    }
    GoalStatus {
        Active = "active", Paused = "paused", Blocked = "blocked", UsageLimited = "usageLimited",
        BudgetLimited = "budgetLimited", Complete = "complete",
    }
    AnswerPhase {
        Sent = "sent", Thinking = "thinking", Working = "working", Replying = "replying", Finished = "finished",
        Interrupted = "interrupted", Unknown = "unknown", WaitingInput = "waiting_input",
    }
    RestartOutcome { Closed = "closed", NotRunning = "not_running", ExitUnconfirmed = "exit_unconfirmed", Busy = "busy" }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunScope {
    pub id: String,
    pub kind: ScopeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanItem {
    pub content: String,
    pub status: PlanStatus,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Reference API value only. Never feed this into `cost_usd` or budget
    /// checks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
    /// Some of these tokens have neither a reported nor an estimated amount, so
    /// the amounts above are incomplete.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unpriced: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pressure_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projected_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compact_tokens: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AdapterResponse {
    pub text: String,
    /// `finalTextScope: "segment"`; the default is the whole turn.
    pub segment: bool,
    pub session_id: Option<String>,
    pub usage: Option<AdapterUsage>,
    /// `ClaudeNativeGoalReceipt`
    pub native_goal: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSession {
    pub session_id: String,
    pub cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideReadOnly {
    Enforced,
    NoTools,
    Advisory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideResidue {
    None,
    DeletedOnClose,
    Residual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SideAttachments {
    pub images: bool,
    pub any_file: bool,
    pub paths: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SideCapability {
    /// `context: "native"`
    pub native_context: bool,
    pub concurrent: bool,
    pub read_only: SideReadOnly,
    pub inherits_tools: bool,
    pub delivery: bool,
    pub residue: SideResidue,
    pub sees_in_progress_turn: bool,
    pub attachments: Option<SideAttachments>,
}

impl SideCapability {
    pub const NONE: Self = Self {
        native_context: false,
        concurrent: false,
        read_only: SideReadOnly::NoTools,
        inherits_tools: false,
        delivery: false,
        residue: SideResidue::None,
        sees_in_progress_turn: false,
        attachments: None,
    };
}

#[derive(Clone, Debug, PartialEq)]
pub struct SideAttachment {
    pub attachment_id: String,
    pub path: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    /// `image`, `text` or `binary`.
    pub kind: &'static str,
    pub text: Option<String>,
    pub partial: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadGoal {
    pub thread_id: String,
    pub objective: String,
    pub status: GoalStatus,
    pub token_budget: Option<u64>,
    pub tokens_used: u64,
    /// `nativeGoalTurns` or `unavailable`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_scope: Option<String>,
    pub time_used_seconds: f64,
    pub created_at: f64,
    pub updated_at: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThreadGoalResponse {
    pub goal: Option<ThreadGoal>,
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryAnchor {
    pub session_id: String,
    pub input_id: String,
    pub rewind: bool,
    pub fork: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork_boundary: Option<HistoryBoundary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HistoryState {
    /// `(whole, anchored)`
    pub fork: Option<(bool, bool)>,
    pub rewind: Option<bool>,
    pub head: Option<String>,
    pub blocked: Option<HistoryBlocked>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HistoryResult {
    Applied { session_id: String, head: Option<String>, boundary: HistoryBoundary, excluded_input_ids: Option<Vec<String>> },
    Rejected { reason: HistoryRejection, detail: Option<String> },
    Unknown { detail: Option<String>, candidate_session_id: Option<String> },
}

impl HistoryResult {
    pub fn rejected(reason: HistoryRejection) -> Self {
        Self::Rejected { reason, detail: None }
    }

    /// Rejected with an explanation; an empty one is left out.
    pub fn refused(reason: HistoryRejection, detail: impl Into<String>) -> Self {
        Self::Rejected { reason, detail: Some(detail.into()).filter(|detail| !detail.is_empty()) }
    }

    pub fn unknown(detail: impl Into<String>, candidate_session_id: Option<String>) -> Self {
        Self::Unknown { detail: Some(detail.into()), candidate_session_id }
    }
}

impl From<HistoryBlocked> for HistoryRejection {
    fn from(blocked: HistoryBlocked) -> Self {
        match blocked {
            HistoryBlocked::Busy => Self::Busy,
            HistoryBlocked::GoalActive => Self::GoalActive,
            HistoryBlocked::BackgroundWork => Self::BackgroundWork,
            HistoryBlocked::NotReady => Self::NotReady,
            HistoryBlocked::SourceMissing => Self::SourceMissing,
        }
    }
}

/// What the engine's own approval buttons mean.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ApprovalScopes {
    /// `once` or `turn`.
    pub once: Option<&'static str>,
    /// `turn`, `session` or `always`.
    pub session: Option<&'static str>,
}

#[derive(Clone)]
pub struct ApprovalRequest {
    pub engine: Engine,
    pub tool_name: String,
    pub tool_input: Value,
    pub worker_name: Option<String>,
    pub cwd: Option<String>,
    pub session_id: Option<String>,
    pub abort_signal: Option<AbortSignal>,
    pub permission_suggestions: Option<Vec<Value>>,
    pub approval_scopes: Option<ApprovalScopes>,
    pub supports_answer_progress: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnswerProgress {
    pub phase: AnswerPhase,
    pub tool_name: Option<String>,
}

#[derive(Clone)]
pub enum ApprovalDecision {
    Allow {
        /// `scope: "session"`; otherwise once.
        session: bool,
        updated_input: Option<Value>,
        on_answer_progress: Option<Rc<dyn Fn(AnswerProgress)>>,
    },
    Deny,
    /// `Deny` with words for the model, where the engine takes them: who or what denied, and why.
    DenyWith(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NativeInputProgress {
    pub state: NativeInputState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone)]
pub struct NativeInputObserver {
    pub id: String,
    pub on_progress: Rc<dyn Fn(NativeInputProgress)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeInputCapability {
    pub send_now: bool,
    pub cancel: bool,
    pub model_receipt: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NativeInputControlResult {
    pub outcome: ControlOutcome,
    /// `delivering`, `stopped`, `nothing_waiting`, `cancelled` or `not_queued`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// `unsupported`, `stale`, `uncertain` or `binding_changed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Whether the engine really took a message sent into a running turn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum SteeringApplication {
    /// `via` is `fold` or `continuation`.
    Applied {
        via: String,
    },
    Absorbed,
    /// `reason` is `stopped`, `turn_failed`, `not_started` or `engine_exit`.
    Dropped {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskControlResult {
    pub outcome: ControlOutcome,
    /// `unsupported`, `stale`, `not_ready` or `uncertain`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One row of the task list; `engineTaskSchema` in the client protocol.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineTask {
    pub id: String,
    pub label: String,
    /// `subagent`, `shell` or `unknown`.
    pub kind: String,
    /// `foreground` or `background`.
    pub mode: String,
    pub status: TaskStatus,
    pub can_stop: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<f64>,
    pub updated_at: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swarm_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub helper: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspectable: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSnapshot {
    pub supported: bool,
    pub tasks: Vec<EngineTask>,
    /// `foreground`, `subagents` or `all`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreground_stop_scope: Option<String>,
    /// `{ token, reason: "stop_unconfirmed" }`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Value>,
    /// `swarmSnapshotSchema`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swarm: Option<Value>,
}

/// `appPlatformTools.definitions[n]`. Key order inside `input_schema` is part
/// of the registration digest and must survive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Map<String, Value>,
}

pub struct ToolCall {
    pub name: String,
    pub arguments: Value,
    pub call_id: String,
    pub session_id: String,
    pub abort_signal: AbortSignal,
    pub on_activity: Option<Rc<dyn Fn()>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolCallResult {
    pub text: String,
    pub is_error: bool,
}

pub type ToolCaller = Rc<dyn Fn(ToolCall) -> LocalFuture<'static, Res<ToolCallResult>>>;

/// The App's own tools, offered to an engine for one turn.
#[derive(Clone)]
pub struct AppPlatformTools {
    /// Authority to publish artifacts proven during a background review.
    pub background_artifact_signal: Option<AbortSignal>,
    /// Codex: publication that may outlive the foreground turn.
    pub codex_background_artifacts: Option<(AbortSignal, ToolCaller)>,
    pub definitions: Rc<Vec<ToolDefinition>>,
    pub instructions: String,
    pub turn_instructions: Option<String>,
    pub execution_instructions: Option<String>,
    pub is_registered: Rc<dyn Fn(String) -> LocalFuture<'static, Res<bool>>>,
    /// The exact definitions an existing session was registered with.
    pub for_session: Option<Rc<dyn Fn(String) -> LocalFuture<'static, Res<Option<AppPlatformTools>>>>>,
    pub register: Rc<dyn Fn(String) -> LocalFuture<'static, Res>>,
    pub call: ToolCaller,
}

/// Model and effort for one conversation, without changing the Bot's settings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// Ordinary Antigravity conversation effort picks a preset of its family.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub antigravity_conversation: bool,
}

/// Receives stream events in order. The returned promise settles when the
/// receiver has handled the event; the synchronous part has already run.
pub type EventSink = Rc<dyn Fn(EngineStreamEvent) -> Promise<()>>;

/// A native slash command can keep running after its initial reply. Only
/// controls bound to that exact turn may bypass its conversation queue.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LiveGoalAction {
    Status,
    Pause,
    Clear,
}
pub type LiveGoalControl = Rc<dyn Fn(LiveGoalAction) -> Option<Promise<String>>>;
pub type LiveGoalObserver = Rc<dyn Fn(&str, LiveGoalControl)>;

pub type ApprovalHandler = Rc<dyn Fn(ApprovalRequest) -> LocalFuture<'static, Res<ApprovalDecision>>>;

/// One user message. Every field keeps the meaning documented in
/// `CodexUserMessageInput`.
#[derive(Clone, Default)]
pub struct UserMessageInput {
    pub input_owner_key: Option<String>,
    pub teamwork_background_artifact_signal: Option<AbortSignal>,
    /// `reviewAdmission: "native"`
    pub native_review_admission: bool,
    pub native_input: Option<NativeInputObserver>,
    pub text: String,
    pub authored_text: Option<String>,
    pub files: Vec<String>,
    pub locale: Option<Locale>,
    pub instructions: Option<String>,
    pub turn_instructions: Option<String>,
    pub await_background_answer: bool,
    pub app_platform_tools: Option<AppPlatformTools>,
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
    pub on_approval_request: Option<ApprovalHandler>,
    pub on_engine_event: Option<EventSink>,
    /// Receives a `ClaudeNativeGoalUpdate`.
    pub on_native_goal: Option<Rc<dyn Fn(Value)>>,
    pub on_live_goal: Option<LiveGoalObserver>,
    pub request_output_dir: Option<String>,
    pub workspace_override: Option<String>,
    pub extra_workspaces: Vec<String>,
    pub extra_env: Option<Vec<(String, String)>>,
    pub abort_signal: Option<AbortSignal>,
    pub disable_runtime_timeout: bool,
    pub engine_recovery_continuation: bool,
    pub assert_before_child_spawn: Option<Rc<dyn Fn() -> Res>>,
    pub assert_before_input_commit: Option<Rc<dyn Fn() -> Res>>,
    /// An error it returns is thrown instead of the startup failure.
    pub on_pre_input_startup_failure: Option<Rc<dyn Fn(&JsError) -> Res>>,
    pub on_engine_input_committed: Option<Rc<dyn Fn()>>,
    pub engine_override: Option<EngineOverride>,
    /// `(model, effort)` the turn was committed with.
    pub committed_config: Option<(Option<String>, Option<String>)>,
    pub on_turn_config_captured: Option<Rc<dyn Fn()>>,
    pub conversation_key: Option<String>,
}

#[derive(Clone)]
pub struct SteerInput {
    pub media: Vec<Value>,
    pub text: String,
    pub throw_on_error: bool,
    /// The flag says whether the report arrived while the turn was live.
    pub on_outcome: Option<Rc<dyn Fn(SteeringApplication, Option<bool>)>>,
    pub native_input: Option<NativeInputObserver>,
}

#[derive(Clone)]
pub struct SideMessage {
    pub text: String,
    pub attachments: Vec<SideAttachment>,
    pub app_platform_tools: Option<AppPlatformTools>,
    pub turn_instructions: Option<String>,
    pub on_engine_event: EventSink,
    pub abort_signal: AbortSignal,
}

#[derive(Clone, Default)]
pub struct OpenSideInput {
    pub source_session_id: String,
    pub inherit_tools: bool,
    pub workspace_override: Option<String>,
    pub locale: Option<Locale>,
    pub abort_signal: Option<AbortSignal>,
}

/// `source_session_id` only names whose model and sign-in to use.
#[derive(Clone, Default)]
pub struct OpenTitleInput {
    pub source_session_id: String,
    pub workspace_override: Option<String>,
    pub abort_signal: Option<AbortSignal>,
}

pub struct IsolatedAnswerInput {
    pub instructions: String,
    pub input: Value,
    pub abort_signal: AbortSignal,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IsolatedAnswerResult {
    pub text: String,
    pub usage: Option<AdapterUsage>,
}

/// Rechecks that a goal operation still concerns the conversation's session.
pub type IsCurrentSession = Rc<dyn Fn() -> LocalFuture<'static, Res<bool>>>;

#[derive(Clone, Default)]
pub struct SetGoal {
    pub objective: String,
    /// `None` leaves the budget out; `Some(None)` sends `null`.
    pub token_budget: Option<Option<u64>>,
    pub workspace_override: Option<String>,
}

#[derive(Clone, Default)]
pub struct UpdateGoal {
    pub is_current_session: Option<IsCurrentSession>,
    pub status: Option<GoalStatus>,
    pub objective: Option<String>,
    pub token_budget: Option<Option<u64>>,
    /// `origin: "automatic"`; otherwise the user asked.
    pub automatic: bool,
    pub workspace_override: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalWatchMode {
    Replace,
    Resume,
    Observe,
}

#[derive(Clone)]
pub struct WatchGoal {
    /// Host attribution only. Never part of the native goal objective.
    pub source_message_id: Option<String>,
    pub is_current_session: Option<IsCurrentSession>,
    pub mode: Option<GoalWatchMode>,
    pub objective: String,
    pub token_budget: Option<Option<u64>>,
    pub workspace_override: Option<String>,
    pub on_engine_event: Option<EventSink>,
    pub on_approval_request: Option<ApprovalHandler>,
    pub abort_signal: Option<AbortSignal>,
}

#[derive(Clone, Default)]
pub struct ClearGoal {
    pub workspace_override: Option<String>,
    pub automatic: bool,
    pub is_current_session: Option<IsCurrentSession>,
}

#[derive(Clone, Default)]
pub struct HistoryStateInput {
    pub workspace_override: Option<String>,
    pub signal: Option<AbortSignal>,
    pub allow_cached: bool,
}

/// For `fork_history` and `rewind_history`; rewinding needs an anchor.
#[derive(Clone, Default)]
pub struct HistoryChange {
    pub anchor: Option<HistoryAnchor>,
    /// `None` skips the check; `Some(None)` expects an empty history.
    pub expected_head: Option<Option<String>>,
    pub workspace_override: Option<String>,
    pub signal: Option<AbortSignal>,
}

#[derive(Clone, Default)]
pub struct RestartOptions {
    /// Runs at the last moment before the process is stopped; `false` cancels.
    pub before_stop: Option<Rc<dyn Fn() -> LocalFuture<'static, Res<bool>>>>,
    pub confirmed_task_ids: Option<HashSet<String>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StopBackground {
    pub locale: Option<Locale>,
    /// `swarm`, `conversation` or `all`.
    pub scope: Option<&'static str>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StopBackgroundResult {
    pub stopped: bool,
    pub summary: Option<String>,
}

/// `EngineObservedSpeedState`
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ObservedSpeed {
    pub model: Option<String>,
    pub configured: Option<SpeedTier>,
    pub effective: Option<SpeedTier>,
    /// `active`, `off`, `fallback` or `unverified`.
    pub effective_status: Option<&'static str>,
    pub reason: Option<String>,
    pub reason_code: Option<String>,
    pub service_tiers: Option<Vec<String>>,
    pub service_tier_cost: Option<Vec<(String, f64)>>,
    pub slow_mode_supported: Option<bool>,
    pub slow_mode_scope: Option<String>,
    pub fast_mode_state_on: Option<bool>,
    pub fast_mode_disabled_reason: Option<String>,
    pub fast_mode_supported: Option<bool>,
    pub fast_mode_enabled: Option<bool>,
    pub fast_mode_active: Option<bool>,
    pub slow_mode_enabled: Option<bool>,
    pub busy: Option<bool>,
    pub live: bool,
    pub supports_ultrafast_command: Option<bool>,
    pub supports_fast_command: Option<bool>,
}

/// Stops a settings change that the caller no longer waits for, up to the
/// moment its file is replaced (`SettingsWriteCancellation`).
#[derive(Clone, Default)]
pub struct SettingsCancellation {
    pub signal: Option<AbortSignal>,
    pub deadline_at: Option<i64>,
    /// Called when the change becomes irrevocable; the result ends that phase.
    pub on_commit_start: Option<Rc<dyn Fn() -> Box<dyn FnOnce()>>>,
}

#[derive(Clone)]
pub struct SetSpeed {
    pub conversation_key: Option<String>,
    pub tier: SpeedTier,
    pub cancel: Option<SettingsCancellation>,
    pub expected_model: Option<String>,
}

/// `error` is a `SpeedError` name.
#[derive(Clone, Debug, PartialEq)]
pub struct SpeedFailure {
    pub error: &'static str,
    pub detail: Option<String>,
}

#[derive(Clone, Default)]
pub struct QuotaOptions {
    pub refresh: bool,
    pub expected_revision: Option<String>,
    pub signal: Option<AbortSignal>,
    pub timeout_ms: Option<u64>,
    pub account_proof_key: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuotaResult {
    pub revision: String,
    /// `QuotaSnapshot`
    pub snapshot: Value,
    /// `QuotaAccountProof`
    pub proof: Option<Value>,
}

pub type Paths = Vec<PathBuf>;
