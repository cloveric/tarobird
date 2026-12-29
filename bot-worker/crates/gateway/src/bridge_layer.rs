//! `new Proxy(bridge, …)`: the same engine and sessions with a turn, a restart
//! or access rules of its own.
use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::{
    AccessDecision, AccessInput, Bridge, BridgeOpenSide, BridgeSetSpeed, BridgeSteer, BridgeUpdateGoal, BridgeWatchGoal, ControlScope, ConversationScope,
    CoreBridge, GoalScope, HistoryApply, HistoryFinalize, HistoryScope, RestartInput, RestartResult, TurnInput, TurnResponse,
};
use tb_engine_api::{
    ContextUsage, ExternalSession, IsolatedAnswerInput, IsolatedAnswerResult, NativeInputAction, NativeInputCapability, NativeInputControlResult,
    ObservedSpeed, QuotaOptions, QuotaResult, SideCapability, SideSession, SpeedFailure, StopBackground, StopBackgroundResult, TaskControlResult, TaskSnapshot,
    ThreadGoalResponse,
};
use tb_js::promise::LocalFuture;
use tb_js::{Res, Value};

pub type RunTurn = Rc<dyn Fn(TurnInput) -> LocalFuture<'static, Res<TurnResponse>>>;
pub type RunRestart = Rc<dyn Fn(RestartInput) -> LocalFuture<'static, Res<RestartResult>>>;

/// Everything that is not replaced here goes to `inner`.
pub struct BridgeLayer {
    pub inner: Bridge,
    pub handle_authorized_message: RunTurn,
    pub restart_conversation_session: Option<RunRestart>,
    /// The transport has authenticated the user itself.
    pub allow_access: bool,
}

#[async_trait(?Send)]
impl CoreBridge for BridgeLayer {
    fn create_authenticated_surface(&self) -> Option<Bridge> {
        self.inner.create_authenticated_surface()
    }
    fn has_pending_native_work(&self) -> bool {
        self.inner.has_pending_native_work()
    }
    async fn destroy(&self) -> Res {
        self.inner.destroy().await
    }
    async fn check_access(&self, input: AccessInput) -> Res<AccessDecision> {
        if self.allow_access { Ok(AccessDecision::Allow) } else { self.inner.check_access(input).await }
    }
    async fn check_user_authorization(&self, input: AccessInput) -> Res<AccessDecision> {
        if self.allow_access { Ok(AccessDecision::Allow) } else { self.inner.check_user_authorization(input).await }
    }
    async fn handle_authorized_message(&self, input: TurnInput) -> Res<TurnResponse> {
        (self.handle_authorized_message)(input).await
    }
    async fn get_conversation_history(&self, input: HistoryScope, turn_pending: bool) -> Res<Value> {
        self.inner.get_conversation_history(input, turn_pending).await
    }
    async fn apply_conversation_history(&self, input: HistoryApply) -> Res<Value> {
        self.inner.apply_conversation_history(input).await
    }
    async fn finalize_conversation_history(&self, input: HistoryFinalize) -> Res<String> {
        self.inner.finalize_conversation_history(input).await
    }
    async fn read_account_quota(&self, options: QuotaOptions) -> Res<Option<QuotaResult>> {
        self.inner.read_account_quota(options).await
    }
    async fn get_speed_state(&self, chat_id: i64, conversation_key: &str) -> Res<Option<ObservedSpeed>> {
        self.inner.get_speed_state(chat_id, conversation_key).await
    }
    async fn set_speed_state(&self, input: BridgeSetSpeed) -> Res<Result<ObservedSpeed, SpeedFailure>> {
        self.inner.set_speed_state(input).await
    }
    fn side_capability(&self, workspace_override: Option<&str>, inherit_tools: bool) -> SideCapability {
        self.inner.side_capability(workspace_override, inherit_tools)
    }
    async fn open_side_session(&self, input: BridgeOpenSide) -> Res<Rc<dyn SideSession>> {
        self.inner.open_side_session(input).await
    }
    fn title_session_supported(&self) -> bool {
        self.inner.title_session_supported()
    }
    async fn open_title_session(&self, input: BridgeOpenSide) -> Res<Rc<dyn SideSession>> {
        self.inner.open_title_session(input).await
    }
    fn answer_isolated(&self, input: IsolatedAnswerInput) -> Option<LocalFuture<'static, Res<IsolatedAnswerResult>>> {
        self.inner.answer_isolated(input)
    }
    async fn validate_codex_thread(&self, thread_id: &str, workspace_override: Option<&str>) -> Res<Option<ExternalSession>> {
        self.inner.validate_codex_thread(thread_id, workspace_override).await
    }
    async fn list_external_sessions(&self, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        self.inner.list_external_sessions(cwd, limit).await
    }
    fn release_session(&self, session_id: &str) {
        self.inner.release_session(session_id);
    }
    fn supports_conversation_restart(&self) -> bool {
        self.inner.supports_conversation_restart()
    }
    async fn restart_conversation_session(&self, input: RestartInput) -> Res<RestartResult> {
        match &self.restart_conversation_session {
            Some(restart) => restart(input).await,
            None => self.inner.restart_conversation_session(input).await,
        }
    }
    async fn get_context_usage(&self, scope: ConversationScope, workspace_override: Option<&str>, passive: bool) -> Res<Option<ContextUsage>> {
        self.inner.get_context_usage(scope, workspace_override, passive).await
    }
    fn supports_steering(&self) -> bool {
        self.inner.supports_steering()
    }
    fn supports_steer_outcome(&self) -> bool {
        self.inner.supports_steer_outcome()
    }
    async fn session_steer_ready(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        self.inner.session_steer_ready(chat_id, conversation_key).await
    }
    async fn goal_steer_ready(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        self.inner.goal_steer_ready(chat_id, conversation_key).await
    }
    async fn goal_dispatch_ready(&self, chat_id: i64, conversation_key: &str, source_message_id: &str) -> Res<bool> {
        self.inner.goal_dispatch_ready(chat_id, conversation_key, source_message_id).await
    }
    async fn steer_active_turn(&self, input: BridgeSteer) -> Res<bool> {
        self.inner.steer_active_turn(input).await
    }
    async fn can_start_queued_turn(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        self.inner.can_start_queued_turn(chat_id, conversation_key).await
    }
    async fn steers_in_flight_sends(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        self.inner.steers_in_flight_sends(chat_id, conversation_key).await
    }
    async fn steer_model_accepts_images(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        self.inner.steer_model_accepts_images(chat_id, conversation_key).await
    }
    async fn native_input_capability(&self, chat_id: i64, conversation_key: &str) -> Res<Option<NativeInputCapability>> {
        self.inner.native_input_capability(chat_id, conversation_key).await
    }
    async fn background_input_target(&self, chat_id: i64, conversation_key: &str) -> Res<Option<String>> {
        self.inner.background_input_target(chat_id, conversation_key).await
    }
    async fn control_native_input(&self, scope: ControlScope, input_id: &str, action: NativeInputAction) -> Res<NativeInputControlResult> {
        self.inner.control_native_input(scope, input_id, action).await
    }
    fn advertised_commands(&self) -> Vec<(String, String)> {
        self.inner.advertised_commands()
    }
    fn has_received_advertised_commands(&self) -> bool {
        self.inner.has_received_advertised_commands()
    }
    async fn list_tasks(&self, chat_id: i64, conversation_key: &str) -> Res<TaskSnapshot> {
        self.inner.list_tasks(chat_id, conversation_key).await
    }
    async fn get_task_detail(&self, chat_id: i64, conversation_key: &str, task_id: &str) -> Res<Option<Value>> {
        self.inner.get_task_detail(chat_id, conversation_key, task_id).await
    }
    async fn stop_task(&self, scope: ControlScope, task_id: &str, source_input_id: Option<&str>) -> Res<TaskControlResult> {
        self.inner.stop_task(scope, task_id, source_input_id).await
    }
    async fn recover_session(&self, scope: ControlScope, token: &str) -> Res<TaskControlResult> {
        self.inner.recover_session(scope, token).await
    }
    async fn stop_background_work(&self, chat_id: i64, conversation_key: &str, options: StopBackground) -> Res<StopBackgroundResult> {
        self.inner.stop_background_work(chat_id, conversation_key, options).await
    }
    async fn get_pi_session(&self, scope: ControlScope) -> Res<Value> {
        self.inner.get_pi_session(scope).await
    }
    async fn change_pi_session(&self, scope: ControlScope, change: Value) -> Res<Value> {
        self.inner.change_pi_session(scope, change).await
    }
    async fn get_thread_goal(&self, scope: GoalScope) -> Res<ThreadGoalResponse> {
        self.inner.get_thread_goal(scope).await
    }
    async fn set_thread_goal(&self, scope: GoalScope, objective: &str, token_budget: Option<Option<u64>>) -> Res<ThreadGoalResponse> {
        self.inner.set_thread_goal(scope, objective, token_budget).await
    }
    async fn update_thread_goal(&self, input: BridgeUpdateGoal) -> Res<ThreadGoalResponse> {
        self.inner.update_thread_goal(input).await
    }
    async fn watch_thread_goal(&self, input: BridgeWatchGoal) -> Res<ThreadGoalResponse> {
        self.inner.watch_thread_goal(input).await
    }
    async fn clear_thread_goal(&self, scope: GoalScope, automatic: bool) -> Res<bool> {
        self.inner.clear_thread_goal(scope, automatic).await
    }
}
