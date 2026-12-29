//! `CoreBridgeLike` of `src/core/types.ts` with the inputs of
//! `src/runtime/bridge.ts`. `tb-runtime` implements it once; the App service
//! and the Agent Bus wrap it.
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::{
    AdapterResponse, AppPlatformTools, ApprovalHandler, ContextUsage, EngineOverride, EngineTask, EventSink, ExternalSession, GoalStatus, GoalWatchMode,
    IsCurrentSession, IsolatedAnswerInput, IsolatedAnswerResult, Locale, NativeInputAction, NativeInputCapability, NativeInputControlResult,
    NativeInputObserver, ObservedSpeed, QuotaOptions, QuotaResult, SettingsCancellation, SideCapability, SideSession, SpeedFailure, SpeedTier,
    SteeringApplication, StopBackground, StopBackgroundResult, TaskControlResult, TaskNotification, TaskSnapshot, ThreadGoalResponse,
};
use tb_js::promise::LocalFuture;
use tb_js::{AbortSignal, JsError, Promise, Res, Value};
use tb_media::turn_lock::OnTurnLockWait;
use tb_media::turn_pool::OnPoolWait;

/// Which conversation a call concerns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConversationScope {
    pub chat_id: i64,
    pub message_thread_id: Option<i64>,
    pub conversation_key: Option<String>,
}

impl ConversationScope {
    pub fn new(chat_id: i64, conversation_key: impl Into<String>) -> Self {
        Self { chat_id, message_thread_id: None, conversation_key: Some(conversation_key.into()) }
    }
}

/// `BridgeAccessInput`
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AccessInput {
    pub chat_id: i64,
    pub conversation_chat_id: Option<i64>,
    pub user_id: i64,
    pub chat_type: String,
    pub message_thread_id: Option<i64>,
    pub conversation_key: Option<String>,
    pub locale: Option<Locale>,
}

/// `BridgeAccessDecision`
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccessDecision {
    Allow,
    Reply { text: Option<String>, single_chat_locked: bool },
    Deny { text: Option<String>, single_chat_locked: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyContext {
    pub message_id: String,
    pub text: String,
}

/// `AppDeliveryReceipt`: a file version that has already been published.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppDeliveryReceipt {
    pub path: String,
    pub message_id: String,
    pub sha256: String,
}

/// Publications of one user turn, shared across automatic repair attempts.
pub type AppDeliveryCache = Rc<RefCell<HashMap<String, Promise<Value>>>>;

/// One turn, `BridgeAuthorizedMessageInput`. The original's comments on each
/// field apply.
#[derive(Clone, Default)]
pub struct TurnInput {
    pub chat_id: i64,
    pub user_id: i64,
    pub chat_type: String,
    pub message_thread_id: Option<i64>,
    pub conversation_key: Option<String>,
    pub locale: Option<Locale>,
    pub text: String,
    pub authored_text: Option<String>,
    pub history_input_message_id: Option<String>,
    pub task_input_message_id: Option<String>,
    /// Receives `HistoryAnchorEvidence` without its conversation id.
    pub on_history_anchor: Option<Rc<dyn Fn(Value) -> LocalFuture<'static, Res>>>,
    pub reply_context: Option<ReplyContext>,
    pub files: Vec<String>,
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
    pub on_approval_request: Option<ApprovalHandler>,
    pub on_engine_event: Option<EventSink>,
    /// Receives a `ClaudeNativeGoalUpdate`.
    pub on_native_goal: Option<Rc<dyn Fn(Value)>>,
    pub on_live_goal: Option<tb_engine_api::LiveGoalObserver>,
    pub teamwork_background_artifact_signal: Option<AbortSignal>,
    pub request_output_dir: Option<String>,
    pub workspace_override: Option<String>,
    pub extra_workspaces: Vec<String>,
    pub instructions: Option<String>,
    pub turn_instructions: Option<String>,
    pub await_background_answer: bool,
    /// `reviewAdmission: "native"`
    pub native_review_admission: bool,
    pub native_input: Option<NativeInputObserver>,
    pub app_platform_tools: Option<AppPlatformTools>,
    /// Host-owned receipts survive engine errors and repair attempts.
    pub on_app_delivery: Option<Rc<dyn Fn(AppDeliveryReceipt)>>,
    /// Muted jobs may create local files but cannot publish them.
    pub suppress_app_delivery: bool,
    pub app_delivery_reply_to: Option<String>,
    pub app_delivery_cache: Option<AppDeliveryCache>,
    pub side_channel_command: Option<String>,
    pub extra_env: Option<Vec<(String, String)>>,
    pub engine_override: Option<EngineOverride>,
    /// `(model, effort)` captured under the App connection's startup barrier.
    pub committed_config: Option<(Option<String>, Option<String>)>,
    pub on_turn_config_captured: Option<Rc<dyn Fn()>>,
    /// A session for this message alone.
    pub session_id_override: Option<String>,
    pub abort_signal: Option<AbortSignal>,
    pub disable_runtime_timeout: bool,
    pub turn_lock_wait_notify_after_ms: Option<i64>,
    pub on_turn_lock_wait: Option<OnTurnLockWait>,
    /// Receives how long the lock took, in milliseconds.
    pub on_turn_lock_acquired: Option<Rc<dyn Fn(i64) -> LocalFuture<'static, Res>>>,
    pub turn_pool_wait_notify_after_ms: Option<i64>,
    pub on_turn_pool_wait: Option<OnPoolWait>,
    pub assert_before_engine_start: Option<Rc<dyn Fn() -> Res>>,
    pub assert_before_child_spawn: Option<Rc<dyn Fn() -> Res>>,
    pub assert_before_input_commit: Option<Rc<dyn Fn() -> Res>>,
    /// An error it returns is thrown instead of the startup failure.
    pub on_pre_input_startup_failure: Option<Rc<dyn Fn(&JsError) -> Res>>,
    pub on_engine_input_committed: Option<Rc<dyn Fn()>>,
    /// Only Hub user messages with receipts that can roll back may be deferred.
    pub allow_pre_engine_defer: bool,
}

pub type ArtifactPublisher = Rc<dyn Fn(TaskNotification) -> LocalFuture<'static, Res<TaskNotification>>>;

#[derive(Clone, Default)]
pub struct TurnResponse {
    pub response: AdapterResponse,
    pub app_deliveries: Option<Vec<AppDeliveryReceipt>>,
    /// Publishes a confirmed Team work review through its original reply.
    pub publish_teamwork_background_artifacts: Option<ArtifactPublisher>,
}

impl From<AdapterResponse> for TurnResponse {
    fn from(response: AdapterResponse) -> Self {
        Self { response, ..Self::default() }
    }
}

/// `BridgeConversationRestartInput`
#[derive(Clone)]
pub struct RestartInput {
    pub scope: ConversationScope,
    pub signal: AbortSignal,
    pub is_current_binding: IsCurrentSession,
    pub confirm: Rc<dyn Fn(Vec<EngineTask>) -> LocalFuture<'static, Res<bool>>>,
    /// Stops the running work; the restart waits for it, bounded.
    pub on_stopping: Rc<dyn Fn() -> LocalFuture<'static, Res>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartResult {
    Closed,
    NotRunning,
    ExitUnconfirmed,
    Busy,
    Unsupported,
    NoSession,
    BindingChanged,
    SharedSession,
    Cancelled,
    Failed,
}

impl RestartResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::NotRunning => "not_running",
            Self::ExitUnconfirmed => "exit_unconfirmed",
            Self::Busy => "busy",
            Self::Unsupported => "unsupported",
            Self::NoSession => "no_session",
            Self::BindingChanged => "binding_changed",
            Self::SharedSession => "shared_session",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

/// `ConversationHistoryScope`; the key is always given.
#[derive(Clone, Default)]
pub struct HistoryScope {
    pub chat_id: i64,
    pub conversation_key: String,
    pub workspace_override: Option<String>,
    pub is_current_session: Option<IsCurrentSession>,
    pub history_preview: bool,
    pub history_bound: bool,
}

#[derive(Clone)]
pub struct HistoryApply {
    pub scope: HistoryScope,
    pub operation_id: String,
    pub expected_revision: String,
    /// The validated `HistoryAction`.
    pub action: Value,
    pub native_anchor: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryDestination {
    pub conversation_id: String,
    pub chat_id: i64,
    pub conversation_key: String,
}

#[derive(Clone)]
pub struct HistoryFinalize {
    pub scope: HistoryScope,
    pub operation_id: String,
    pub expected_revision: String,
    pub action: Value,
    /// `HistoryNativeResult`
    pub result: Value,
    pub destination: Option<HistoryDestination>,
}

/// The conversation of a task, input or Pi session control.
#[derive(Clone, Default)]
pub struct ControlScope {
    pub chat_id: i64,
    pub conversation_key: String,
    pub is_current_session: Option<IsCurrentSession>,
}

impl ControlScope {
    pub fn new(chat_id: i64, conversation_key: impl Into<String>) -> Self {
        Self { chat_id, conversation_key: conversation_key.into(), is_current_session: None }
    }
}

#[derive(Clone)]
pub struct BridgeSetSpeed {
    /// The session to report back, if changing speed from a conversation.
    pub scope: Option<ConversationScope>,
    pub tier: SpeedTier,
    pub cancel: Option<SettingsCancellation>,
    pub expected_model: Option<String>,
}

#[derive(Clone, Default)]
pub struct BridgeOpenSide {
    pub chat_id: i64,
    pub user_id: i64,
    pub chat_type: String,
    pub conversation_key: String,
    pub workspace_override: Option<String>,
    pub inherit_tools: bool,
    pub locale: Option<Locale>,
    pub abort_signal: Option<AbortSignal>,
}

#[derive(Clone, Default)]
pub struct BridgeSteer {
    /// For the turn the engine runs for the conversation's goal.
    pub goal: bool,
    pub media: Vec<Value>,
    pub scope: ConversationScope,
    pub text: String,
    pub is_current_turn: Option<Rc<dyn Fn() -> bool>>,
    pub throw_on_error: bool,
    /// The flag says whether the report arrived while the turn was live.
    pub on_outcome: Option<Rc<dyn Fn(SteeringApplication, Option<bool>)>>,
    pub native_input: Option<NativeInputObserver>,
}

/// The conversation of a goal command.
#[derive(Clone, Default)]
pub struct GoalScope {
    pub chat_id: i64,
    pub user_id: Option<i64>,
    pub chat_type: Option<String>,
    pub conversation_key: Option<String>,
    pub workspace_override: Option<String>,
    pub session_id: Option<String>,
    pub is_current_session: Option<IsCurrentSession>,
}

#[derive(Clone, Default)]
pub struct BridgeUpdateGoal {
    pub scope: GoalScope,
    pub objective: Option<String>,
    pub status: Option<GoalStatus>,
    /// `None` leaves the budget out; `Some(None)` removes it.
    pub token_budget: Option<Option<u64>>,
    /// `origin: "automatic"`; otherwise the user asked.
    pub automatic: bool,
}

#[derive(Clone, Default)]
pub struct BridgeWatchGoal {
    pub source_message_id: Option<String>,
    pub scope: GoalScope,
    pub mode: Option<GoalWatchMode>,
    pub objective: String,
    pub token_budget: Option<Option<u64>>,
    pub on_engine_event: Option<EventSink>,
    pub on_approval_request: Option<ApprovalHandler>,
    pub abort_signal: Option<AbortSignal>,
}

fn missing<T>(name: &str) -> Res<T> {
    Err(JsError::type_error(format!("bridge.{name} is not a function")))
}

/// The engine of one Bot with its sessions, locks and access rules. The bodies
/// given here only serve tests that exercise a few methods; the real bridge and
/// its wrappers implement every one.
#[async_trait(?Send)]
#[allow(unused_variables, reason = "the names in the default bodies are documentation")]
pub trait CoreBridge {
    /// Shares engine and sessions for a transport that checks access itself.
    fn create_authenticated_surface(&self) -> Option<Bridge> {
        None
    }
    /// Background work or reviews still owned by this worker.
    fn has_pending_native_work(&self) -> bool {
        false
    }
    async fn destroy(&self) -> Res {
        Ok(())
    }

    async fn check_access(&self, input: AccessInput) -> Res<AccessDecision> {
        Ok(AccessDecision::Allow)
    }
    async fn check_user_authorization(&self, input: AccessInput) -> Res<AccessDecision> {
        Ok(AccessDecision::Allow)
    }

    async fn handle_authorized_message(&self, input: TurnInput) -> Res<TurnResponse>;

    async fn get_conversation_history(&self, input: HistoryScope, turn_pending: bool) -> Res<Value> {
        missing("getConversationHistory")
    }
    /// `HistoryNativeResult`
    async fn apply_conversation_history(&self, input: HistoryApply) -> Res<Value> {
        missing("applyConversationHistory")
    }
    /// Returns the new revision.
    async fn finalize_conversation_history(&self, input: HistoryFinalize) -> Res<String> {
        missing("finalizeConversationHistory")
    }

    async fn read_account_quota(&self, options: QuotaOptions) -> Res<Option<QuotaResult>> {
        Ok(None)
    }
    async fn get_speed_state(&self, chat_id: i64, conversation_key: &str) -> Res<Option<ObservedSpeed>> {
        Ok(None)
    }
    async fn set_speed_state(&self, input: BridgeSetSpeed) -> Res<Result<ObservedSpeed, SpeedFailure>> {
        missing("setSpeedState")
    }

    fn side_capability(&self, workspace_override: Option<&str>, inherit_tools: bool) -> SideCapability {
        SideCapability::NONE
    }
    async fn open_side_session(&self, input: BridgeOpenSide) -> Res<Rc<dyn SideSession>> {
        missing("openSideSession")
    }
    /// The engine's own tool-free call for a conversation title, for engines
    /// whose side conversation does not qualify.
    fn title_session_supported(&self) -> bool {
        false
    }
    async fn open_title_session(&self, input: BridgeOpenSide) -> Res<Rc<dyn SideSession>> {
        missing("openTitleSession")
    }
    /// `None` when the engine cannot guarantee that nothing of this computer
    /// is readable.
    fn answer_isolated(&self, input: IsolatedAnswerInput) -> Option<LocalFuture<'static, Res<IsolatedAnswerResult>>> {
        None
    }

    async fn validate_codex_thread(&self, thread_id: &str, workspace_override: Option<&str>) -> Res<Option<ExternalSession>> {
        missing("validateCodexThread")
    }
    async fn list_external_sessions(&self, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        Ok(Vec::new())
    }
    /// No conversation uses this session any more: its engine process need not
    /// wait for another message.
    fn release_session(&self, session_id: &str) {}
    fn supports_conversation_restart(&self) -> bool {
        false
    }
    async fn restart_conversation_session(&self, input: RestartInput) -> Res<RestartResult> {
        Ok(RestartResult::Unsupported)
    }
    /// `passive` reads for display only: nothing is started or resumed for it.
    async fn get_context_usage(&self, scope: ConversationScope, workspace_override: Option<&str>, passive: bool) -> Res<Option<ContextUsage>> {
        Ok(None)
    }

    fn supports_steering(&self) -> bool {
        false
    }
    fn supports_steer_outcome(&self) -> bool {
        false
    }
    async fn session_steer_ready(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        Ok(false)
    }
    /// The engine runs a turn for the conversation's goal, and it takes input now.
    async fn goal_steer_ready(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        Ok(false)
    }
    async fn goal_dispatch_ready(&self, chat_id: i64, conversation_key: &str, source_message_id: &str) -> Res<bool> {
        Ok(false)
    }
    async fn steer_active_turn(&self, input: BridgeSteer) -> Res<bool> {
        Ok(false)
    }
    async fn can_start_queued_turn(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        Ok(true)
    }
    /// `inFlightSendBehavior(…) === "steer"`
    async fn steers_in_flight_sends(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        Ok(false)
    }
    async fn steer_model_accepts_images(&self, _chat_id: i64, _conversation_key: &str) -> Res<bool> {
        Ok(false)
    }
    async fn native_input_capability(&self, chat_id: i64, conversation_key: &str) -> Res<Option<NativeInputCapability>> {
        Ok(None)
    }
    async fn background_input_target(&self, chat_id: i64, conversation_key: &str) -> Res<Option<String>> {
        Ok(None)
    }
    async fn control_native_input(&self, scope: ControlScope, input_id: &str, action: NativeInputAction) -> Res<NativeInputControlResult> {
        missing("controlNativeInput")
    }

    /// `(name, description)`
    fn advertised_commands(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    fn has_received_advertised_commands(&self) -> bool {
        false
    }

    async fn list_tasks(&self, chat_id: i64, conversation_key: &str) -> Res<TaskSnapshot> {
        Ok(TaskSnapshot::default())
    }
    /// `EngineTaskDetail`
    async fn get_task_detail(&self, chat_id: i64, conversation_key: &str, task_id: &str) -> Res<Option<Value>> {
        Ok(None)
    }
    async fn stop_task(&self, scope: ControlScope, task_id: &str, source_input_id: Option<&str>) -> Res<TaskControlResult> {
        missing("stopTask")
    }
    async fn recover_session(&self, scope: ControlScope, token: &str) -> Res<TaskControlResult> {
        missing("recoverSession")
    }
    async fn stop_background_work(&self, chat_id: i64, conversation_key: &str, options: StopBackground) -> Res<StopBackgroundResult> {
        Ok(StopBackgroundResult::default())
    }

    /// `PiSessionSnapshot`
    async fn get_pi_session(&self, scope: ControlScope) -> Res<Value> {
        missing("getPiSession")
    }
    /// `change` holds `expectedSession`, `action` and `value`; returns a
    /// `PiSessionResult`.
    async fn change_pi_session(&self, scope: ControlScope, change: Value) -> Res<Value> {
        missing("changePiSession")
    }

    async fn get_thread_goal(&self, scope: GoalScope) -> Res<ThreadGoalResponse> {
        missing("getThreadGoal")
    }
    async fn set_thread_goal(&self, scope: GoalScope, objective: &str, token_budget: Option<Option<u64>>) -> Res<ThreadGoalResponse> {
        missing("setThreadGoal")
    }
    async fn update_thread_goal(&self, input: BridgeUpdateGoal) -> Res<ThreadGoalResponse> {
        missing("updateThreadGoal")
    }
    async fn watch_thread_goal(&self, input: BridgeWatchGoal) -> Res<ThreadGoalResponse> {
        missing("watchThreadGoal")
    }
    /// Whether there was a goal to clear.
    async fn clear_thread_goal(&self, scope: GoalScope, automatic: bool) -> Res<bool> {
        missing("clearThreadGoal")
    }
}

pub type Bridge = Rc<dyn CoreBridge>;
