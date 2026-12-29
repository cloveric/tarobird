use std::rc::Rc;

use async_trait::async_trait;
use tb_js::json::Value;
use tb_js::{AbortSignal, JsError, Promise, Res};

use crate::*;

/// The optional methods of the original interface. Callers test for them, so
/// an adapter reports exactly those it implements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Method {
    GetAccountQuota,
    SteerActiveTurn,
    NativeInputCapability,
    ControlNativeInput,
    StopBackgroundWork,
    ListTasks,
    GetTaskDetail,
    StopTask,
    RecoverSession,
    ValidateExternalSession,
    ListExternalSessions,
    GetContextUsage,
    GetThreadGoal,
    SetThreadGoal,
    UpdateThreadGoal,
    WatchThreadGoal,
    ClearThreadGoal,
    GetHistoryPreview,
    GetHistoryState,
    ForkHistory,
    RewindHistory,
    OpenSideSession,
    AnswerIsolated,
    OpenTitleSession,
    RestartSession,
    ListRestartTasks,
    GetSpeedState,
    SetSpeedState,
    PiLiveSession,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstructionMode {
    GenericFileBlocks,
    OutputDirectory,
}

fn missing<T>(method: Method) -> Res<T> {
    Err(JsError::type_error(format!("adapter method {method:?} is not a function")))
}

#[async_trait(?Send)]
pub trait SideSession {
    fn native_id(&self) -> &str;
    async fn send(&self, input: SideMessage) -> Res<AdapterResponse>;
    async fn dispose(&self) -> Res;
}

/// `PiNativeLiveSession`: one live Pi process serving one native session, for
/// controls that must never start, resume or restore anything. Every method
/// fails with `errors::pi_native_rejected(…, "not-found")` once that exact
/// process and session generation is no longer current; it never falls over to
/// another one.
#[async_trait(?Send)]
pub trait PiLiveSession {
    /// Opaque identity of this process and session generation. Not the session
    /// id, a path or a credential.
    fn token(&self) -> &str;
    fn is_current(&self) -> bool;
    /// `PiNativeState`
    async fn get_state(&self) -> Res<Value>;
    /// `get_available_models`, unfiltered.
    async fn list_models(&self) -> Res<Vec<Value>>;
    /// `PiNativeCommand[]`
    async fn list_commands(&self) -> Res<Vec<Value>>;
    /// `(provider, model id)`; `None` drops the conversation's own choice.
    /// `is_current` is awaited immediately before each native write.
    async fn set_model(&self, model: Option<(String, String)>, is_current: IsCurrentSession) -> Res<Value>;
    async fn set_thinking_level(&self, level: Option<&str>, is_current: IsCurrentSession) -> Res<Value>;
}

/// One engine for one Bot. Methods with a default body are optional: a caller
/// checks `supports` first, as the original checks for the property.
#[async_trait(?Send)]
#[allow(unused_variables, reason = "the names in the default bodies are documentation")]
pub trait EngineAdapter {
    fn supports(&self, method: Method) -> bool {
        false
    }

    /// `None`: the adapter does not say. `Some(None)`: it has no limit.
    fn turn_runtime_limit_ms(&self) -> Option<Option<u64>> {
        None
    }
    fn bridge_instruction_mode(&self) -> Option<InstructionMode> {
        None
    }
    fn supports_turn_scoped_env(&self) -> bool {
        false
    }
    /// `inFlightSendBehavior === "steer"`
    fn steers_in_flight_sends(&self) -> bool {
        false
    }
    fn reports_steer_outcome(&self) -> bool {
        false
    }
    /// `None` when the adapter does not implement the question.
    fn supports_session_steering(&self, session_id: &str) -> Option<bool> {
        None
    }
    /// The engine runs a turn of its own for the session's goal, and that turn takes input now.
    fn supports_goal_steering(&self, session_id: &str) -> bool {
        false
    }
    /// The native goal for this exact App command is running, not setting up or draining.
    fn goal_dispatch_ready(&self, session_id: &str, source_message_id: &str) -> bool {
        false
    }
    fn is_session_input_blocked(&self, session_id: &str) -> bool {
        false
    }
    fn has_pending_native_work(&self) -> bool {
        false
    }

    async fn create_session(&self, chat_id: i64) -> Res<String>;
    async fn send_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse>;

    async fn get_account_quota(&self, options: QuotaOptions) -> Res<QuotaResult> {
        missing(Method::GetAccountQuota)
    }
    async fn steer_active_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        missing(Method::SteerActiveTurn)
    }
    /// Adds input to the turn that `supports_goal_steering` is about, never to one that a message started.
    async fn steer_goal_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        if input.throw_on_error { Err(errors::steering_rejected("unsupported")) } else { Ok(false) }
    }
    fn steer_model_accepts_images(&self, _session_id: &str) -> bool {
        false
    }
    fn native_input_capability(&self, session_id: &str) -> Option<NativeInputCapability> {
        None
    }
    fn background_input_target(&self, session_id: &str, owner_key: &str) -> Option<String> {
        None
    }
    async fn control_native_input(&self, session_id: &str, input_id: &str, action: NativeInputAction) -> Res<NativeInputControlResult> {
        missing(Method::ControlNativeInput)
    }
    /// `(name, description)`; `None` when the engine never advertises any.
    fn advertised_commands(&self) -> Option<Vec<(String, String)>> {
        None
    }
    fn has_received_advertised_commands(&self) -> Option<bool> {
        None
    }

    async fn stop_background_work(&self, session_id: &str, input: StopBackground) -> Res<StopBackgroundResult> {
        missing(Method::StopBackgroundWork)
    }
    async fn list_tasks(&self, session_id: &str) -> Res<TaskSnapshot> {
        missing(Method::ListTasks)
    }
    /// `EngineTaskDetail`
    async fn get_task_detail(&self, session_id: &str, task_id: &str) -> Res<Option<Value>> {
        missing(Method::GetTaskDetail)
    }
    async fn stop_task(&self, session_id: &str, task_id: &str, source_input_id: Option<&str>) -> Res<TaskControlResult> {
        missing(Method::StopTask)
    }
    async fn recover_session(&self, session_id: &str, token: &str) -> Res<TaskControlResult> {
        missing(Method::RecoverSession)
    }

    async fn validate_external_session(&self, session_id: &str, workspace_override: Option<&str>) -> Res<Option<ExternalSession>> {
        missing(Method::ValidateExternalSession)
    }
    async fn list_external_sessions(&self, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        missing(Method::ListExternalSessions)
    }
    async fn get_context_usage(&self, session_id: &str, workspace_override: Option<&str>, passive: bool) -> Res<Option<ContextUsage>> {
        missing(Method::GetContextUsage)
    }

    async fn get_thread_goal(&self, session_id: &str, workspace_override: Option<&str>) -> Res<ThreadGoalResponse> {
        missing(Method::GetThreadGoal)
    }
    async fn set_thread_goal(&self, session_id: &str, input: SetGoal) -> Res<ThreadGoalResponse> {
        missing(Method::SetThreadGoal)
    }
    async fn update_thread_goal(&self, session_id: &str, input: UpdateGoal) -> Res<ThreadGoalResponse> {
        missing(Method::UpdateThreadGoal)
    }
    async fn watch_thread_goal(&self, session_id: &str, input: WatchGoal) -> Res<ThreadGoalResponse> {
        missing(Method::WatchThreadGoal)
    }
    /// `(cleared, session id)`
    async fn clear_thread_goal(&self, session_id: &str, input: ClearGoal) -> Res<(bool, Option<String>)> {
        missing(Method::ClearThreadGoal)
    }

    fn can_interrupt_history_snapshot(&self) -> bool {
        false
    }
    fn get_history_preview(&self, session_id: &str, workspace_override: Option<&str>) -> Option<HistoryState> {
        None
    }
    async fn get_history_state(&self, session_id: &str, input: HistoryStateInput) -> Res<HistoryState> {
        missing(Method::GetHistoryState)
    }
    async fn fork_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        missing(Method::ForkHistory)
    }
    async fn rewind_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        missing(Method::RewindHistory)
    }

    fn side_capability(&self, workspace_override: Option<&str>, inherit_tools: bool) -> SideCapability {
        SideCapability::NONE
    }
    fn accepts_host_session_key_for_side(&self) -> bool {
        false
    }
    async fn open_side_session(&self, input: OpenSideInput) -> Res<Rc<dyn SideSession>> {
        missing(Method::OpenSideSession)
    }
    /// True when `open_title_session` is one model call that is offered no
    /// tools, reads and writes no session, runs beside a turn and leaves
    /// nothing behind. For an engine whose side conversation cannot promise
    /// that.
    fn title_capability(&self) -> bool {
        false
    }
    /// A handle for one conversation-title question. It joins no session. The
    /// handle follows the side contract; `dispose` ends a call that is still
    /// running.
    async fn open_title_session(&self, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        missing(Method::OpenTitleSession)
    }
    async fn answer_isolated(&self, input: IsolatedAnswerInput) -> Res<IsolatedAnswerResult> {
        missing(Method::AnswerIsolated)
    }

    async fn restart_session(&self, session_id: &str, options: RestartOptions) -> Res<RestartOutcome> {
        missing(Method::RestartSession)
    }
    /// No conversation returns to this session through its process: ends it, or
    /// once its running work is done.
    fn release_session(&self, session_id: &str) {}
    fn session_restart_pending(&self, session_id: &str) -> Option<Promise<()>> {
        None
    }
    async fn list_restart_tasks(&self, session_id: &str) -> Res<Vec<EngineTask>> {
        missing(Method::ListRestartTasks)
    }

    async fn get_speed_state(&self, session_id: Option<&str>, conversation_key: Option<&str>) -> Res<Option<ObservedSpeed>> {
        missing(Method::GetSpeedState)
    }
    async fn set_speed_state(&self, session_id: Option<&str>, input: SetSpeed) -> Res<Result<ObservedSpeed, SpeedFailure>> {
        missing(Method::SetSpeedState)
    }

    /// `None` unless a process is alive for this session right now.
    fn pi_live_session(&self, session_id: &str) -> Option<Rc<dyn PiLiveSession>> {
        None
    }

    async fn destroy(&self) -> Res {
        Ok(())
    }
}

/// Wraps a synchronous receiver as an event sink.
pub fn event_sink(receive: impl Fn(EngineStreamEvent) + 'static) -> EventSink {
    Rc::new(move |event| {
        receive(event);
        Promise::resolved(())
    })
}

/// `a === b`
pub fn same_sink(a: &EventSink, b: &EventSink) -> bool {
    std::ptr::addr_eq(Rc::as_ptr(a), Rc::as_ptr(b))
}

pub fn is_aborted(signal: Option<&AbortSignal>) -> bool {
    signal.is_some_and(AbortSignal::is_aborted)
}
