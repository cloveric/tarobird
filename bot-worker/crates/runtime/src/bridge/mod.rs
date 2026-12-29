//! `src/runtime/bridge.ts`: everything the App connection and the core may ask
//! of the Bot's engine.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::{
    AccessDecision, AccessInput, Bridge, BridgeOpenSide, BridgeSetSpeed, BridgeSteer, BridgeUpdateGoal, BridgeWatchGoal, ControlScope, ConversationScope,
    CoreBridge, GoalScope, HistoryApply, HistoryFinalize, HistoryScope, RestartInput, RestartResult, TurnInput, TurnResponse,
};
use tb_engine_api::{
    AdapterResponse, AppPlatformTools, ContextUsage, ControlOutcome, EngineAdapter, EngineTask, ExternalSession, IsolatedAnswerInput, IsolatedAnswerResult,
    Locale, Method, NativeInputAction, NativeInputCapability, NativeInputControlResult, ObservedSpeed, OpenSideInput, OpenTitleInput, QuotaOptions,
    QuotaResult, RestartOptions, RestartOutcome, SetSpeed, SideCapability, SideMessage, SideSession, SpeedFailure, SteerInput, StopBackground,
    StopBackgroundResult, TaskControlResult, TaskSnapshot, TaskStatus, ThreadGoalResponse, errors,
};
use tb_engine_kit::turn_retry::EngineRetryReceipt;
use tb_js::promise::LocalFuture;
use tb_js::string::{join_present, trim};
use tb_js::{Deferred, JsError, Res, Value, abort, bail, re, time, warn};
use tb_media::message_renderer::{render_pairing_message, render_single_chat_locked_message, render_unauthorized_message};
use tb_media::telemetry::{TelemetryAdapter, TelemetryTags};
use tb_media::turn_pool::{FileTurnPool, TurnPoolMetadata, TurnPoolRunOptions};
use tb_state::access_store::{AccessPolicy, AccessState, AccessStore, PendingPair, find_conflicting_locked_chat_id};
use tb_state::conversation_history::{
    ConversationHistoryApply, ConversationHistoryController, ConversationHistoryFinalize, ConversationHistoryScope, HistoryAction, HistoryDestination,
};
use tb_state::turn_lock::{BridgeTurnLockOptions, bridge_conversation_lock_id, with_bridge_turn_lock};

use crate::session_manager::Sessions;
use tb_config::bot_instructions::bot_instructions_guidance;

mod goals;
mod ownership;
mod pi;
mod turn;

use ownership::{Shared, SideReader};

/// `AccessStoreLike`
#[async_trait(?Send)]
pub trait AccessSource {
    async fn load(&self) -> Res<AccessState>;
    async fn issue_pairing_code(&self, user_id: i64, chat_id: i64, now_ms: i64) -> Res<PendingPair>;
}

#[async_trait(?Send)]
impl AccessSource for AccessStore {
    async fn load(&self) -> Res<AccessState> {
        AccessStore::load(self).await
    }
    async fn issue_pairing_code(&self, user_id: i64, chat_id: i64, now_ms: i64) -> Res<PendingPair> {
        AccessStore::issue_pairing_code(self, user_id, chat_id, now_ms).await
    }
}

/// The part of `GroupModeConfig` that access checks use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupMode {
    pub enabled: bool,
    pub allowed_chat_ids: Vec<i64>,
}

#[derive(Clone, Default)]
pub struct BridgeOptions {
    pub load_group_mode: Option<Rc<dyn Fn() -> LocalFuture<'static, Res<GroupMode>>>>,
    pub runtime_instructions: Option<Rc<dyn Fn() -> Option<String>>>,
    pub bot_instructions_path: Option<String>,
    pub turn_pool: Option<FileTurnPool>,
    pub turn_pool_metadata: TurnPoolMetadata,
    pub telemetry: Option<Rc<dyn TelemetryAdapter>>,
    pub telemetry_tags: TelemetryTags,
    pub record_failed_attempt: Option<Rc<dyn Fn(EngineRetryReceipt) -> LocalFuture<'static, Res>>>,
    pub before_retry: Option<Rc<dyn Fn(Locale) -> LocalFuture<'static, Res>>>,
}

struct Inner {
    access: Rc<dyn AccessSource>,
    sessions: Rc<dyn Sessions>,
    adapter: Rc<dyn EngineAdapter>,
    options: Rc<BridgeOptions>,
    shared: Rc<Shared>,
    history: ConversationHistoryController,
    /// Set only for a transport that has already authenticated its requests.
    authenticated_surface: bool,
}

#[derive(Clone)]
pub struct EngineBridge(Rc<Inner>);

fn is_authorized_group_user(state: &AccessState, user_id: i64) -> bool {
    state.allowlist.contains(&user_id) || (state.policy != AccessPolicy::Allowlist && state.paired_users.iter().any(|user| user.telegram_user_id == user_id))
}

fn is_allowed_group_chat(mode: &GroupMode, input: &AccessInput) -> bool {
    mode.allowed_chat_ids.contains(&input.chat_id) || input.conversation_chat_id.is_some_and(|chat| mode.allowed_chat_ids.contains(&chat))
}

/// A pairing record binds (user, chat). Honor both dimensions so a paired user
/// is authorized only in the chat they paired from. When `multi_chat` is off
/// there is at most one authorized chat (enforced by the chat lock), so matching
/// only the user is already safe there; the chat match closes the gap once
/// `multi_chat` is enabled, without changing behavior for the default
/// single-chat setup.
fn has_paired_private_user(state: &AccessState, input: &AccessInput) -> bool {
    state.paired_users.iter().any(|user| user.telegram_user_id == input.user_id && (!state.multi_chat || user.telegram_chat_id == input.chat_id))
}

/// Joins the parts that are not empty with an empty line.
fn sections<'a>(parts: impl IntoIterator<Item = Option<&'a str>>) -> Option<String> {
    let text = join_present(parts.into_iter().flatten(), "\n\n");
    (!text.is_empty()).then_some(text)
}

/// Native tool adapters may select a previous thread's tool schema. Keep the
/// Bot file reference in that turn too, without changing stable worker settings.
fn with_bot_file_guidance(tools: AppPlatformTools, guidance: &str) -> AppPlatformTools {
    let turn_instructions = sections([Some(guidance), tools.turn_instructions.as_deref()]);
    let for_session = tools.for_session.clone().map(|select| {
        let guidance = guidance.to_owned();
        let guided: Rc<dyn Fn(String) -> LocalFuture<'static, Res<Option<AppPlatformTools>>>> = Rc::new(move |session_id| {
            let (selected, guidance) = (select(session_id), guidance.clone());
            Box::pin(async move { Ok(selected.await?.map(|tools| with_bot_file_guidance(tools, &guidance))) })
        });
        guided
    });
    AppPlatformTools { turn_instructions, for_session, ..tools }
}

fn scope_of(chat_id: i64, conversation_key: &str) -> ConversationScope {
    ConversationScope::new(chat_id, conversation_key)
}

fn rejected_task(reason: &str) -> TaskControlResult {
    TaskControlResult { outcome: ControlOutcome::Rejected, reason: Some(reason.to_owned()) }
}

fn rejected_input(reason: &str) -> NativeInputControlResult {
    NativeInputControlResult { outcome: ControlOutcome::Rejected, result: None, reason: Some(reason.to_owned()) }
}

impl EngineBridge {
    pub fn new(access: Rc<dyn AccessSource>, sessions: Rc<dyn Sessions>, adapter: Rc<dyn EngineAdapter>, options: BridgeOptions) -> Self {
        Self::with_shared(access, sessions, adapter, Rc::new(options), Rc::new(Shared::default()), false)
    }

    fn with_shared(
        access: Rc<dyn AccessSource>,
        sessions: Rc<dyn Sessions>,
        adapter: Rc<dyn EngineAdapter>,
        options: Rc<BridgeOptions>,
        shared: Rc<Shared>,
        authenticated_surface: bool,
    ) -> Self {
        let restarting = {
            let (shared, adapter) = (shared.clone(), adapter.clone());
            Rc::new(move |session_id: &str| shared.session_restarts.borrow().contains_key(session_id) || adapter.session_restart_pending(session_id).is_some())
        };
        let (turns, claims, readers) = (shared.clone(), shared.clone(), shared.clone());
        let held = restarting.clone();
        let history = ConversationHistoryController::with_readers(
            sessions.clone(),
            adapter.clone(),
            Rc::new(move |session_id| turns.turn_owner(session_id).is_some() || restarting(session_id)),
            Some(Rc::new(move |session_id| {
                if held(session_id) || claims.is_mutating(session_id) || claims.has_side_reader(session_id) {
                    return None;
                }
                claims.begin_mutation(session_id);
                let (claims, session_id) = (claims.clone(), session_id.to_owned());
                let release: Box<dyn FnOnce()> = Box::new(move || claims.end_mutation(&session_id));
                Some(release)
            })),
            Rc::new(move |session_id| readers.has_side_reader(session_id)),
        );
        Self(Rc::new(Inner { access, sessions, adapter, options, shared, history, authenticated_surface }))
    }

    fn shared(&self) -> &Rc<Shared> {
        &self.0.shared
    }
    fn adapter(&self) -> &Rc<dyn EngineAdapter> {
        &self.0.adapter
    }
    fn sessions(&self) -> &Rc<dyn Sessions> {
        &self.0.sessions
    }

    /// Internal transport boundary: only a surface which has already authenticated
    /// its incoming requests may use this facade. It shares the engine, sessions,
    /// session locks, pool and telemetry; the original bridge access policy is
    /// intact. This flag is not an engine input, environment variable or user
    /// configuration.
    pub fn authenticated(&self) -> Self {
        let Inner { access, sessions, adapter, options, shared, .. } = &*self.0;
        Self::with_shared(access.clone(), sessions.clone(), adapter.clone(), options.clone(), shared.clone(), true)
    }

    async fn scope_lock_id(&self, scope: &ConversationScope) -> Res<String> {
        let namespace = self.sessions().get_lock_namespace().await?;
        Ok(bridge_conversation_lock_id(scope.chat_id, scope.message_thread_id, scope.conversation_key.as_deref(), namespace.as_deref()))
    }

    async fn load_access(&self, locale: Option<Locale>) -> Result<AccessState, AccessDecision> {
        self.0.access.load().await.map_err(|error| {
            warn!("Failed to load access state; denying access: {}", error.message());
            AccessDecision::Deny { text: Some(render_unauthorized_message(locale.unwrap_or(Locale::En))), single_chat_locked: false }
        })
    }

    async fn load_group_mode(&self) -> Res<GroupMode> {
        match &self.0.options.load_group_mode {
            Some(load) => load().await,
            None => Ok(GroupMode { enabled: true, allowed_chat_ids: Vec::new() }),
        }
    }

    async fn allows_side(&self, input: &BridgeOpenSide) -> Res<bool> {
        let access = AccessInput {
            chat_id: input.chat_id,
            user_id: input.user_id,
            chat_type: input.chat_type.clone(),
            conversation_key: Some(input.conversation_key.clone()),
            locale: input.locale,
            ..AccessInput::default()
        };
        Ok(self.access(&access).await? == AccessDecision::Allow)
    }

    async fn access(&self, input: &AccessInput) -> Res<AccessDecision> {
        if self.0.authenticated_surface || input.chat_type == "bus" {
            return Ok(AccessDecision::Allow);
        }
        let state = match self.load_access(input.locale).await {
            Ok(state) => state,
            Err(denied) => return Ok(denied),
        };
        let locale = input.locale.unwrap_or(Locale::En);
        let unauthorized = || Some(render_unauthorized_message(locale));
        let locked = || AccessDecision::Reply { text: Some(render_single_chat_locked_message(locale)), single_chat_locked: true };
        if input.chat_type != "private" {
            let mode = self.load_group_mode().await?;
            if mode.enabled && is_allowed_group_chat(&mode, input) && is_authorized_group_user(&state, input.user_id) {
                return Ok(AccessDecision::Allow);
            }
            return Ok(AccessDecision::Reply { text: unauthorized(), single_chat_locked: false });
        }
        let conflicting = find_conflicting_locked_chat_id(&state, input.chat_id).is_some();
        if state.policy == AccessPolicy::Allowlist && !state.allowlist.contains(&input.chat_id) {
            return Ok(if conflicting { locked() } else { AccessDecision::Deny { text: unauthorized(), single_chat_locked: false } });
        }
        if state.policy == AccessPolicy::Pairing && !has_paired_private_user(&state, input) {
            if conflicting {
                return Ok(locked());
            }
            let pair = self.0.access.issue_pairing_code(input.user_id, input.chat_id, time::now_ms()).await?;
            return Ok(AccessDecision::Reply { text: Some(render_pairing_message(&pair.code, locale)), single_chat_locked: false });
        }
        Ok(AccessDecision::Allow)
    }

    /// The conversation's session, unless its running turn is another conversation's.
    async fn steerable_session(&self, chat_id: i64, conversation_key: &str) -> Res<Option<String>> {
        if !self.supports_steering() {
            return Ok(None);
        }
        let scope = scope_of(chat_id, conversation_key);
        let may_use = self.session_turn_access(&scope).await?;
        let session = self.sessions().get_existing_session(&scope).await?;
        Ok(session.filter(|session_id| may_use(session_id) && !self.shared().is_mutating(session_id)))
    }

    /// A conversation may offer, steer or control the native turn of a session
    /// unless another conversation's turn drives it here (a session shared
    /// through "use this session" runs their turns in order).
    async fn session_turn_access(&self, scope: &ConversationScope) -> Res<impl Fn(&str) -> bool + 'static> {
        let scope_lock_id = self.scope_lock_id(scope).await?;
        let this = self.clone();
        Ok(move |session_id: &str| {
            this.waiting_for_restart(session_id).is_none() && this.shared().turn_owner(session_id).is_none_or(|owner| owner.scope_lock_id == scope_lock_id)
        })
    }

    async fn history_available(&self, scope: &ConversationScope) -> bool {
        if self.sessions().assert_history_available(scope).await.is_err() {
            return false;
        }
        match self.sessions().get_existing_session(scope).await {
            Ok(session) => session.is_none_or(|session| !self.shared().is_mutating(&session)),
            Err(_) => false,
        }
    }

    async fn still_bound(&self, scope: &ConversationScope, session_id: &str) -> Res<bool> {
        Ok(self.sessions().get_existing_session(scope).await?.as_deref() == Some(session_id))
    }

    async fn record_metric(&self, name: &str, value: f64, tags: &TelemetryTags) {
        // Telemetry is best-effort and must never affect the bridge turn.
        if let Some(telemetry) = &self.0.options.telemetry {
            let _ = telemetry.record_metric(name, value, tags.clone()).await;
        }
    }

    async fn record_error(&self, error: &JsError, tags: &TelemetryTags) {
        if let Some(telemetry) = &self.0.options.telemetry {
            let _ = telemetry.record_error(error, tags.clone()).await;
        }
    }

    fn telemetry_tags(&self, tags: &[(&str, &str)]) -> TelemetryTags {
        let mut all = self.0.options.telemetry_tags.clone();
        all.extend(tags.iter().map(|(key, value)| ((*key).to_owned(), Value::from(*value))));
        all
    }

    async fn restart(&self, input: &RestartInput, session_id: &str, scope_lock_id: &str) -> Res<RestartResult> {
        let (adapter, sessions, shared) = (self.adapter(), self.sessions(), self.shared());
        let scope = &input.scope;
        let conversation_key = scope.conversation_key.as_deref().unwrap_or_default();
        let owned_by_another_chat = || shared.turn_owner(session_id).is_some_and(|owner| owner.scope_lock_id != scope_lock_id);
        let in_use = || shared.is_mutating(session_id) || shared.has_side_reader(session_id);
        let mut confirmed: HashSet<String> = HashSet::new();
        loop {
            if input.signal.is_aborted() {
                return Ok(RestartResult::Cancelled);
            }
            if !(input.is_current_binding)().await? || !self.still_bound(scope, session_id).await? {
                return Ok(RestartResult::BindingChanged);
            }
            if sessions.is_session_shared(conversation_key, session_id).await? || owned_by_another_chat() {
                return Ok(RestartResult::SharedSession);
            }
            if in_use() {
                return Ok(RestartResult::Busy);
            }
            let (known, swarm) = if adapter.supports(Method::ListRestartTasks) {
                (adapter.list_restart_tasks(session_id).await?, None)
            } else if adapter.supports(Method::ListTasks) {
                let snapshot = adapter.list_tasks(session_id).await?;
                (snapshot.tasks, snapshot.swarm)
            } else {
                (Vec::new(), None)
            };
            let mut tasks: Vec<EngineTask> = known.into_iter().filter(|task| task.status == TaskStatus::Running && task.mode == "background").collect();
            // An active swarm is background work even while none of its members is reported as running.
            if let Some(swarm) = swarm.filter(|swarm| swarm["active"] == true)
                && !tasks.iter().any(|task| task.swarm_state.as_ref().is_some_and(|state| !state.is_empty()))
            {
                let title = swarm["title"].as_str().map(trim).filter(|title| !title.is_empty()).unwrap_or("Swarm");
                tasks.push(EngineTask {
                    id: format!("swarm:{session_id}"),
                    label: title.to_owned(),
                    kind: "subagent".to_owned(),
                    mode: "background".to_owned(),
                    status: TaskStatus::Running,
                    can_stop: false,
                    started_at: None,
                    updated_at: swarm["updatedAt"].as_f64().unwrap_or_default(),
                    progress: None,
                    parent_id: None,
                    owner: None,
                    role: None,
                    swarm_state: None,
                    model: None,
                    helper: None,
                    task_kind: None,
                    phase: None,
                    type_name: None,
                    group_key: None,
                    inspectable: None,
                });
            }
            if tasks.iter().any(|task| !confirmed.contains(&task.id)) {
                let ids: Vec<String> = tasks.iter().map(|task| task.id.clone()).collect();
                if !(input.confirm)(tasks).await? {
                    return Ok(RestartResult::Cancelled);
                }
                confirmed.extend(ids);
                continue;
            }
            // Reading native tasks can yield while the App changes its binding.
            if !(input.is_current_binding)().await? || !self.still_bound(scope, session_id).await? {
                return Ok(RestartResult::BindingChanged);
            }
            if sessions.is_session_shared(conversation_key, session_id).await? || owned_by_another_chat() {
                return Ok(RestartResult::SharedSession);
            }
            if input.signal.is_aborted() {
                return Ok(RestartResult::Cancelled);
            }
            if in_use() {
                return Ok(RestartResult::Busy);
            }
            // The adapter captures the exact old worker synchronously, before the
            // turn's abort handler can remove that worker from its lookup table.
            // It then runs `on_stopping` (the /stop path, swarms included) to
            // completion while that worker can still answer, and only then signals
            // the process.
            let options = if adapter.session_restart_pending(session_id).is_some() {
                RestartOptions::default()
            } else {
                let on_stopping = input.on_stopping.clone();
                RestartOptions {
                    before_stop: Some(Rc::new(move || {
                        let stopping = on_stopping();
                        Box::pin(async move { stopping.await.map(|()| true) })
                    })),
                    confirmed_task_ids: Some(confirmed),
                }
            };
            return Ok(match adapter.restart_session(session_id, options).await? {
                RestartOutcome::Closed => RestartResult::Closed,
                RestartOutcome::NotRunning => RestartResult::NotRunning,
                RestartOutcome::ExitUnconfirmed => RestartResult::ExitUnconfirmed,
                RestartOutcome::Busy => RestartResult::Busy,
            });
        }
    }
}

fn history_scope(input: &HistoryScope) -> ConversationHistoryScope {
    ConversationHistoryScope {
        chat_id: input.chat_id,
        conversation_key: input.conversation_key.clone(),
        workspace_override: input.workspace_override.clone(),
        history_preview: input.history_preview,
        history_bound: input.history_bound,
        is_current_session: input.is_current_session.clone(),
    }
}

fn history_action(action: &Value) -> Res<HistoryAction> {
    HistoryAction::of(action).ok_or_else(|| JsError::type_error("Invalid history action"))
}

/// Borrows the parent's context until it is disposed of.
struct BorrowedSide {
    bridge: EngineBridge,
    side: Rc<dyn SideSession>,
    reader: RefCell<Option<SideReader>>,
}

#[async_trait(?Send)]
impl SideSession for BorrowedSide {
    fn native_id(&self) -> &str {
        self.side.native_id()
    }
    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        let options = &self.bridge.0.options;
        let signal = input.abort_signal.clone();
        let current = match options.bot_instructions_path.as_deref().map(bot_instructions_guidance) {
            Some(guidance) => SideMessage {
                turn_instructions: sections([Some(guidance.as_str()), input.turn_instructions.as_deref()]),
                app_platform_tools: input.app_platform_tools.map(|tools| with_bot_file_guidance(tools, &guidance)),
                ..input
            },
            None => input,
        };
        match &options.turn_pool {
            Some(pool) => pool.run(self.side.send(current), TurnPoolRunOptions { signal: Some(signal), ..TurnPoolRunOptions::default() }).await,
            None => self.side.send(current).await,
        }
    }
    async fn dispose(&self) -> Res {
        struct Release<'a>(&'a RefCell<Option<SideReader>>);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.take();
            }
        }
        let _release = Release(&self.reader);
        self.side.dispose().await
    }
}

/// One title question; it borrows nothing of a conversation.
struct TitleSession {
    title: Rc<dyn SideSession>,
    pool: Option<FileTurnPool>,
}

#[async_trait(?Send)]
impl SideSession for TitleSession {
    fn native_id(&self) -> &str {
        self.title.native_id()
    }
    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        let options = TurnPoolRunOptions { signal: Some(input.abort_signal.clone()), ..TurnPoolRunOptions::default() };
        match &self.pool {
            Some(pool) => pool.run(self.title.send(input), options).await,
            None => self.title.send(input).await,
        }
    }
    async fn dispose(&self) -> Res {
        self.title.dispose().await
    }
}

#[async_trait(?Send)]
impl CoreBridge for EngineBridge {
    fn create_authenticated_surface(&self) -> Option<Bridge> {
        Some(Rc::new(self.authenticated()))
    }
    fn has_pending_native_work(&self) -> bool {
        self.adapter().has_pending_native_work()
    }
    async fn destroy(&self) -> Res {
        self.adapter().destroy().await
    }

    async fn check_access(&self, input: AccessInput) -> Res<AccessDecision> {
        self.access(&input).await
    }

    async fn check_user_authorization(&self, input: AccessInput) -> Res<AccessDecision> {
        if self.0.authenticated_surface {
            return Ok(AccessDecision::Allow);
        }
        let state = match self.load_access(input.locale).await {
            Ok(state) => state,
            Err(denied) => return Ok(denied),
        };
        if is_authorized_group_user(&state, input.user_id) {
            return Ok(AccessDecision::Allow);
        }
        Ok(AccessDecision::Reply { text: Some(render_unauthorized_message(input.locale.unwrap_or(Locale::En))), single_chat_locked: false })
    }

    async fn handle_authorized_message(&self, input: TurnInput) -> Res<TurnResponse> {
        self.run_authorized_message(input).await
    }

    async fn get_conversation_history(&self, input: HistoryScope, turn_pending: bool) -> Res<Value> {
        Ok(serde_json::to_value(self.0.history.get(&history_scope(&input), turn_pending).await?)?)
    }
    async fn apply_conversation_history(&self, input: HistoryApply) -> Res<Value> {
        let request = ConversationHistoryApply {
            scope: history_scope(&input.scope),
            operation_id: input.operation_id,
            expected_revision: input.expected_revision,
            action: history_action(&input.action)?,
            native_anchor: input.native_anchor,
        };
        Ok(serde_json::to_value(self.0.history.apply(&request).await)?)
    }
    async fn finalize_conversation_history(&self, input: HistoryFinalize) -> Res<String> {
        let request = ConversationHistoryFinalize {
            scope: history_scope(&input.scope),
            operation_id: input.operation_id,
            expected_revision: input.expected_revision,
            action: history_action(&input.action)?,
            result: serde_json::from_value(input.result)?,
            destination: input.destination.map(|to| HistoryDestination { chat_id: to.chat_id, conversation_key: to.conversation_key }),
        };
        self.0.history.finalize(&request).await
    }

    async fn read_account_quota(&self, options: QuotaOptions) -> Res<Option<QuotaResult>> {
        if !self.adapter().supports(Method::GetAccountQuota) {
            return Ok(None);
        }
        self.adapter().get_account_quota(options).await.map(Some)
    }

    async fn get_speed_state(&self, chat_id: i64, conversation_key: &str) -> Res<Option<ObservedSpeed>> {
        if !self.adapter().supports(Method::GetSpeedState) {
            return Ok(None);
        }
        let session = self.sessions().get_existing_session(&scope_of(chat_id, conversation_key)).await.unwrap_or(None);
        self.adapter().get_speed_state(session.as_deref(), Some(conversation_key)).await
    }

    async fn set_speed_state(&self, input: BridgeSetSpeed) -> Res<Result<ObservedSpeed, SpeedFailure>> {
        if !self.adapter().supports(Method::SetSpeedState) {
            return Ok(Err(SpeedFailure { error: "speed_unsupported", detail: None }));
        }
        let (session, conversation_key) = match input.scope {
            Some(scope) => (self.sessions().get_existing_session(&scope).await.unwrap_or(None), scope.conversation_key),
            None => (None, None),
        };
        let change = SetSpeed { conversation_key, tier: input.tier, cancel: input.cancel, expected_model: input.expected_model };
        self.adapter().set_speed_state(session.as_deref(), change).await
    }

    fn side_capability(&self, workspace_override: Option<&str>, inherit_tools: bool) -> SideCapability {
        self.adapter().side_capability(workspace_override, inherit_tools)
    }

    /// A side session borrows context, never the parent's binding or turn lock.
    async fn open_side_session(&self, input: BridgeOpenSide) -> Res<Rc<dyn SideSession>> {
        let (adapter, sessions) = (self.adapter(), self.sessions());
        if !adapter.supports(Method::OpenSideSession) {
            bail!("unsupported");
        }
        if !self.allows_side(&input).await? {
            bail!("unsupported");
        }
        let scope = scope_of(input.chat_id, &input.conversation_key);
        let session = sessions.get_existing_session(&scope).await?;
        let Some(session_id) = session.filter(|session| adapter.accepts_host_session_key_for_side() || !re!("^(tarobot|telegram)-").test(session)) else {
            bail!("no_main_session");
        };
        abort::check(input.abort_signal.as_ref())?;
        if self.waiting_for_restart(&session_id).is_some() {
            bail!("engine_restart_pending");
        }
        if self.shared().is_mutating(&session_id) {
            bail!("history_outcome_pending");
        }
        let reader = SideReader::new(self.shared(), &session_id);
        sessions.assert_history_available(&scope).await?;
        if !self.still_bound(&scope, &session_id).await? {
            bail!("history_source_changed");
        }
        let request = OpenSideInput {
            source_session_id: session_id,
            inherit_tools: input.inherit_tools,
            workspace_override: input.workspace_override,
            locale: input.locale,
            abort_signal: input.abort_signal.clone(),
        };
        let side = adapter.open_side_session(request).await?;
        if input.abort_signal.as_ref().is_some_and(|signal| signal.is_aborted()) {
            side.dispose().await?;
            abort::check(input.abort_signal.as_ref())?;
        }
        Ok(Rc::new(BorrowedSide { bridge: self.clone(), side, reader: RefCell::new(Some(reader)) }))
    }

    /// Whether the engine has its own tool-free call for a conversation title.
    fn title_session_supported(&self) -> bool {
        self.adapter().title_capability()
    }

    /// One question about a conversation, outside every session. It borrows
    /// the conversation's access check and names its session for the model and
    /// sign-in only: no turn lock, history or Bot instructions take part.
    async fn open_title_session(&self, input: BridgeOpenSide) -> Res<Rc<dyn SideSession>> {
        let (adapter, sessions) = (self.adapter(), self.sessions());
        if !self.title_session_supported() || !self.allows_side(&input).await? {
            bail!("unsupported");
        }
        // Nothing of the session is read, so its engine-side form does not
        // matter: the conversation only has to be bound to one. The caller asks
        // after a completed turn.
        let session = sessions.get_existing_session(&scope_of(input.chat_id, &input.conversation_key)).await?;
        let Some(source_session_id) = session else { bail!("no_main_session") };
        abort::check(input.abort_signal.as_ref())?;
        // An optional call never starts beside an engine that is being replaced.
        if self.waiting_for_restart(&source_session_id).is_some() {
            bail!("engine_restart_pending");
        }
        let request = OpenTitleInput { source_session_id, workspace_override: input.workspace_override, abort_signal: input.abort_signal.clone() };
        let title = adapter.open_title_session(request).await?;
        if input.abort_signal.as_ref().is_some_and(|signal| signal.is_aborted()) {
            title.dispose().await?;
            abort::check(input.abort_signal.as_ref())?;
        }
        Ok(Rc::new(TitleSession { title, pool: self.0.options.turn_pool.clone() }))
    }

    /// Touches no conversation: no access record, session binding, persona or
    /// workspace takes part.
    fn answer_isolated(&self, input: IsolatedAnswerInput) -> Option<LocalFuture<'static, Res<IsolatedAnswerResult>>> {
        if !self.adapter().supports(Method::AnswerIsolated) {
            return None;
        }
        let (adapter, pool) = (self.adapter().clone(), self.0.options.turn_pool.clone());
        let options = TurnPoolRunOptions { signal: Some(input.abort_signal.clone()), ..TurnPoolRunOptions::default() };
        Some(Box::pin(async move {
            match pool {
                Some(pool) => pool.run(adapter.answer_isolated(input), options).await,
                None => adapter.answer_isolated(input).await,
            }
        }))
    }

    async fn validate_codex_thread(&self, thread_id: &str, workspace_override: Option<&str>) -> Res<Option<ExternalSession>> {
        if !self.adapter().supports(Method::ValidateExternalSession) {
            bail!("codex thread validation unsupported");
        }
        self.adapter().validate_external_session(thread_id, workspace_override).await
    }
    async fn list_external_sessions(&self, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        if !self.adapter().supports(Method::ListExternalSessions) {
            bail!("external session listing unsupported");
        }
        self.adapter().list_external_sessions(cwd, limit).await
    }

    fn release_session(&self, session_id: &str) {
        self.adapter().release_session(session_id);
    }

    fn supports_conversation_restart(&self) -> bool {
        self.adapter().supports(Method::RestartSession)
    }

    /// Reserves the native session before reviewing its impact. The actual stop
    /// must never act on a stale binding or on a worker owned by another chat.
    async fn restart_conversation_session(&self, input: RestartInput) -> Res<RestartResult> {
        struct Reserved(Rc<Shared>, String, Deferred<()>);
        impl Drop for Reserved {
            fn drop(&mut self) {
                self.0.session_restarts.borrow_mut().remove(&self.1);
                self.2.resolve(());
            }
        }
        if !self.supports_conversation_restart() {
            return Ok(RestartResult::Unsupported);
        }
        if !(input.is_current_binding)().await? {
            return Ok(RestartResult::BindingChanged);
        }
        let Some(session_id) = self.sessions().get_existing_session(&input.scope).await? else { return Ok(RestartResult::NoSession) };
        let scope_lock_id = self.scope_lock_id(&input.scope).await?;
        if self.shared().session_restarts.borrow().contains_key(&session_id) {
            return Ok(RestartResult::Busy);
        }
        let gate = Deferred::new();
        self.shared().session_restarts.borrow_mut().insert(session_id.clone(), gate.promise());
        let _reserved = Reserved(self.shared().clone(), session_id.clone(), gate);
        self.restart(&input, &session_id, &scope_lock_id).await
    }

    async fn get_context_usage(&self, scope: ConversationScope, workspace_override: Option<&str>, passive: bool) -> Res<Option<ContextUsage>> {
        if !self.adapter().supports(Method::GetContextUsage) {
            bail!("Context usage is not available for this runtime");
        }
        let Some(session_id) = self.sessions().get_existing_session(&scope).await? else { return Ok(None) };
        self.adapter().get_context_usage(&session_id, workspace_override, passive).await
    }

    fn supports_steering(&self) -> bool {
        self.adapter().supports(Method::SteerActiveTurn)
    }
    fn supports_steer_outcome(&self) -> bool {
        self.adapter().reports_steer_outcome()
    }

    async fn steer_model_accepts_images(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        let session = self.sessions().get_existing_session(&scope_of(chat_id, conversation_key)).await?;
        Ok(session.is_some_and(|id| self.adapter().steer_model_accepts_images(&id)))
    }

    async fn session_steer_ready(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        let session = self.steerable_session(chat_id, conversation_key).await?;
        Ok(session.is_some_and(|session_id| self.adapter().supports_session_steering(&session_id).unwrap_or(true)))
    }

    async fn goal_steer_ready(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        let session = self.steerable_session(chat_id, conversation_key).await?;
        Ok(session.is_some_and(|session_id| self.adapter().supports_goal_steering(&session_id)))
    }
    async fn goal_dispatch_ready(&self, chat_id: i64, conversation_key: &str, source_message_id: &str) -> Res<bool> {
        let session = self.steerable_session(chat_id, conversation_key).await?;
        Ok(session.is_some_and(|session_id| self.adapter().goal_dispatch_ready(&session_id, source_message_id)))
    }

    /// Injects a follow-up message into the chat's currently running engine turn
    /// (Codex app-server turn/steer or DeepSeek Harness session steer). Answers
    /// `false` when the runtime does not support steering, the chat has no bound
    /// session, or no turn is active; the caller then delivers the message
    /// through the normal turn queue. Session resolution mirrors
    /// `handle_authorized_message` so the steer targets exactly the session a
    /// queued message would have used.
    async fn steer_active_turn(&self, input: BridgeSteer) -> Res<bool> {
        let refuse = |reason: &'static str| if input.throw_on_error { Err(errors::steering_rejected(reason)) } else { Ok(false) };
        if !self.supports_steering() {
            return refuse("unsupported");
        }
        let scope = &input.scope;
        let session = self.sessions().get_existing_session(scope).await?;
        let Some(session_id) = session else { return refuse("stale") };
        if !self.history_available(scope).await {
            return refuse("stale");
        }
        let may_use = self.session_turn_access(scope).await?;
        if !self.still_bound(scope, &session_id).await?
            || self.shared().is_mutating(&session_id)
            || input.is_current_turn.as_ref().is_some_and(|current| !current())
        {
            return refuse("stale");
        }
        // The running native turn belongs to another conversation sharing this
        // session; this conversation's turn is still queued behind it. Write nothing.
        if !may_use(&session_id) {
            return refuse("queued");
        }
        let steer = SteerInput {
            media: input.media.clone(),
            text: input.text.clone(),
            throw_on_error: input.throw_on_error,
            on_outcome: input.on_outcome.clone(),
            native_input: input.native_input.clone(),
        };
        if input.goal { self.adapter().steer_goal_turn(&session_id, steer).await } else { self.adapter().steer_active_turn(&session_id, steer).await }
    }

    async fn can_start_queued_turn(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        let scope = scope_of(chat_id, conversation_key);
        let session = self.sessions().get_existing_session(&scope).await?;
        if !self.history_available(&scope).await {
            return Ok(false);
        }
        let current = self.sessions().get_existing_session(&scope).await?;
        if current != session {
            return Ok(false);
        }
        Ok(current.is_none_or(|session_id| {
            self.waiting_for_restart(&session_id).is_none() && !self.shared().is_mutating(&session_id) && !self.adapter().is_session_input_blocked(&session_id)
        }))
    }

    async fn steers_in_flight_sends(&self, chat_id: i64, conversation_key: &str) -> Res<bool> {
        if !self.supports_steering() || !self.adapter().steers_in_flight_sends() {
            return Ok(false);
        }
        let scope = scope_of(chat_id, conversation_key);
        let may_use = self.session_turn_access(&scope).await?;
        let session = self.sessions().get_existing_session(&scope).await?;
        let adapter = self.adapter();
        let ready = |session_id: &str| adapter.supports_session_steering(session_id) == Some(true) || adapter.supports_goal_steering(session_id);
        Ok(session.is_some_and(|session_id| may_use(&session_id) && ready(&session_id)))
    }

    async fn native_input_capability(&self, chat_id: i64, conversation_key: &str) -> Res<Option<NativeInputCapability>> {
        let scope = scope_of(chat_id, conversation_key);
        let may_use = self.session_turn_access(&scope).await?;
        let session = self.sessions().get_existing_session(&scope).await?.filter(|session_id| may_use(session_id));
        Ok(session.and_then(|session_id| self.adapter().native_input_capability(&session_id)))
    }

    async fn background_input_target(&self, chat_id: i64, conversation_key: &str) -> Res<Option<String>> {
        let scope = scope_of(chat_id, conversation_key);
        let may_use = self.session_turn_access(&scope).await?;
        let owner_key = self.scope_lock_id(&scope).await?;
        let session = self.sessions().get_existing_session(&scope).await?.filter(|session_id| may_use(session_id));
        Ok(session.and_then(|session_id| self.adapter().background_input_target(&session_id, &owner_key)))
    }

    async fn control_native_input(&self, control: ControlScope, input_id: &str, action: NativeInputAction) -> Res<NativeInputControlResult> {
        if !self.adapter().supports(Method::ControlNativeInput) {
            return Ok(rejected_input("unsupported"));
        }
        let scope = scope_of(control.chat_id, &control.conversation_key);
        let may_use = self.session_turn_access(&scope).await?;
        let Some(session_id) = self.sessions().get_existing_session(&scope).await? else { return Ok(rejected_input("stale")) };
        if !self.history_available(&scope).await || !is_current(&control).await? {
            return Ok(rejected_input("stale"));
        }
        if !self.still_bound(&scope, &session_id).await? {
            return Ok(rejected_input("binding_changed"));
        }
        if !may_use(&session_id) || self.shared().is_mutating(&session_id) {
            return Ok(rejected_input("stale"));
        }
        self.adapter().control_native_input(&session_id, input_id, action).await
    }

    fn advertised_commands(&self) -> Vec<(String, String)> {
        self.adapter().advertised_commands().unwrap_or_default()
    }
    fn has_received_advertised_commands(&self) -> bool {
        self.adapter().has_received_advertised_commands().unwrap_or(false)
    }

    async fn list_tasks(&self, chat_id: i64, conversation_key: &str) -> Res<TaskSnapshot> {
        if !self.adapter().supports(Method::ListTasks) {
            return Ok(TaskSnapshot::default());
        }
        let none = TaskSnapshot { supported: true, ..TaskSnapshot::default() };
        let scope = scope_of(chat_id, conversation_key);
        let Some(session_id) = self.sessions().get_existing_session(&scope).await? else { return Ok(none) };
        let snapshot = self.adapter().list_tasks(&session_id).await?;
        Ok(if self.still_bound(&scope, &session_id).await? { snapshot } else { none })
    }

    async fn get_task_detail(&self, chat_id: i64, conversation_key: &str, task_id: &str) -> Res<Option<Value>> {
        if !self.adapter().supports(Method::GetTaskDetail) {
            return Ok(None);
        }
        let scope = scope_of(chat_id, conversation_key);
        let Some(session_id) = self.sessions().get_existing_session(&scope).await? else { return Ok(None) };
        let detail = self.adapter().get_task_detail(&session_id, task_id).await?;
        Ok(if self.still_bound(&scope, &session_id).await? { detail } else { None })
    }

    async fn stop_task(&self, control: ControlScope, task_id: &str, source_input_id: Option<&str>) -> Res<TaskControlResult> {
        if !self.adapter().supports(Method::StopTask) {
            return Ok(rejected_task("unsupported"));
        }
        let scope = scope_of(control.chat_id, &control.conversation_key);
        let Some(session_id) = self.sessions().get_existing_session(&scope).await? else { return Ok(rejected_task("stale")) };
        if !is_current(&control).await? {
            return Ok(rejected_task("stale"));
        }
        // Recheck the native binding after the async Gateway binding guard. The
        // adapter additionally rejects handles from an old worker or another task.
        if !self.still_bound(&scope, &session_id).await? {
            return Ok(rejected_task("stale"));
        }
        self.adapter().stop_task(&session_id, task_id, source_input_id).await
    }

    async fn recover_session(&self, control: ControlScope, token: &str) -> Res<TaskControlResult> {
        if !self.adapter().supports(Method::RecoverSession) {
            return Ok(rejected_task("unsupported"));
        }
        let scope = scope_of(control.chat_id, &control.conversation_key);
        let Some(session_id) = self.sessions().get_existing_session(&scope).await? else { return Ok(rejected_task("stale")) };
        if !self.history_available(&scope).await || !is_current(&control).await? {
            return Ok(rejected_task("stale"));
        }
        if !self.still_bound(&scope, &session_id).await? || self.shared().is_mutating(&session_id) {
            return Ok(rejected_task("stale"));
        }
        self.adapter().recover_session(&session_id, token).await
    }

    async fn stop_background_work(&self, chat_id: i64, conversation_key: &str, options: StopBackground) -> Res<StopBackgroundResult> {
        if !self.adapter().supports(Method::StopBackgroundWork) {
            return Ok(StopBackgroundResult::default());
        }
        match self.sessions().get_existing_session(&scope_of(chat_id, conversation_key)).await? {
            Some(session_id) => self.adapter().stop_background_work(&session_id, options).await,
            None => Ok(StopBackgroundResult::default()),
        }
    }

    async fn get_pi_session(&self, scope: ControlScope) -> Res<Value> {
        self.read_pi_session(scope).await
    }
    async fn change_pi_session(&self, scope: ControlScope, change: Value) -> Res<Value> {
        self.write_pi_session(scope, change).await
    }

    async fn get_thread_goal(&self, scope: GoalScope) -> Res<ThreadGoalResponse> {
        self.read_goal(scope).await
    }
    async fn set_thread_goal(&self, scope: GoalScope, objective: &str, token_budget: Option<Option<u64>>) -> Res<ThreadGoalResponse> {
        self.set_goal(scope, objective, token_budget).await
    }
    async fn update_thread_goal(&self, input: BridgeUpdateGoal) -> Res<ThreadGoalResponse> {
        self.update_goal(input).await
    }
    async fn watch_thread_goal(&self, input: BridgeWatchGoal) -> Res<ThreadGoalResponse> {
        self.watch_goal(input).await
    }
    async fn clear_thread_goal(&self, scope: GoalScope, automatic: bool) -> Res<bool> {
        self.clear_goal(scope, automatic).await
    }
}

/// `!input.isCurrentSession || await input.isCurrentSession()`
async fn is_current(control: &ControlScope) -> Res<bool> {
    match &control.is_current_session {
        Some(check) => check().await,
        None => Ok(true),
    }
}
