//! `src/codex/claude-stream-adapter.ts`
//!
//! One Claude Code process per conversation, driven over stream-json.
mod discussion;
mod goal;
mod input;
mod message;
mod permission;
mod quota;
mod review;
mod send;
mod side;
mod speed;
mod stop;
mod tasks;
#[cfg(test)]
pub(crate) mod testing;
mod turn;
mod types;
mod worker;

use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::{Rc, Weak};

use async_trait::async_trait;
use indexmap::IndexMap;
use tb_engine_api::{
    AdapterResponse, ContextUsage, Engine, EngineAdapter, EngineTask, HistoryChange, HistoryResult, HistoryState, HistoryStateInput, InstructionMode,
    IsolatedAnswerInput, IsolatedAnswerResult, Method, NativeInputAction, NativeInputCapability, NativeInputControlResult, ObservedSpeed, OpenSideInput,
    QuotaOptions, QuotaResult, RestartOptions, RestartOutcome, SetSpeed, SideCapability, SideSession, SpeedFailure, SteerInput, TaskControlResult,
    TaskSnapshot, UserMessageInput,
};
use tb_engine_kit::adapter_account_quota::{AdapterQuotaCache, QuotaCacheOptions};
use tb_engine_kit::engine_session_restart::EngineSessionRestarts;
use tb_engine_kit::{Env, Platform, SpawnFn, spawn_engine_fn};
use tb_js::timer::{Timer, set_interval};
use tb_js::{AbortController, Promise, Res};
use tb_media::native_search_mcp::NativeSearchMcpPlanner;

use crate::history::{ClaudeHistoryHelper, ClaudeHistoryReadCache, HelperOptions, resolve_claude_history_helper_path, spawn_claude_history_helper};
use crate::session_usage::ClaudeSessionUsage;
use crate::side_question::ClaudeSideProcess;
use crate::turn_recovery::ClaudeTurnRecovery;
use quota::FastModeReceipt;
pub use types::CLAUDE_STREAM_INACTIVITY_TIMEOUT_MS;
use types::*;

/// Which program answers for native history.
#[derive(Clone, Default)]
pub enum HistoryHelper {
    /// The helper the build put next to the Host's own program, if there is one.
    #[default]
    Built,
    /// No native history.
    None,
    Custom(ClaudeHistoryHelper),
}

/// The options of the original constructor, with its defaults.
#[derive(Clone)]
pub struct ClaudeStreamAdapterOptions {
    /// `None`: this process's environment without the Telegram token, and with `engine_home_path`.
    pub child_env: Option<Env>,
    pub spawn: SpawnFn,
    pub instructions_path: Option<String>,
    pub config_path: Option<String>,
    pub recovery_state_path: Option<String>,
    /// Per-session cost baselines (see ClaudeSessionUsage); in memory when absent.
    pub usage_state_path: Option<String>,
    pub workspace_path: Option<String>,
    pub engine_home_path: Option<String>,
    pub idle_worker_ttl_ms: i64,
    pub idle_sweep_interval_ms: u64,
    /// `None` turns the watchdog off.
    pub turn_inactivity_timeout_ms: Option<u64>,
    pub background_task_max_age_ms: i64,
    pub background_task_silent_suppress_ms: i64,
    pub task_notification_start_grace_ms: i64,
    pub disallowed_tools: Vec<String>,
    pub enable_chrome_integration: bool,
    /// Adds the host-managed Brave/Tavily MCP when credentials are effective.
    pub native_search_mcp: Option<NativeSearchMcpPlanner>,
    pub history_helper: HistoryHelper,
    /// Platform override for tests.
    pub platform: Platform,
    /// How long a `get_usage` question stays out before it is given up (tests shorten it).
    pub usage_late_ms: u64,
}

impl Default for ClaudeStreamAdapterOptions {
    fn default() -> Self {
        Self {
            child_env: None,
            spawn: spawn_engine_fn(),
            instructions_path: None,
            config_path: None,
            recovery_state_path: None,
            usage_state_path: None,
            workspace_path: None,
            engine_home_path: None,
            idle_worker_ttl_ms: DEFAULT_IDLE_WORKER_TTL_MS,
            idle_sweep_interval_ms: DEFAULT_IDLE_SWEEP_INTERVAL_MS,
            turn_inactivity_timeout_ms: Some(CLAUDE_STREAM_INACTIVITY_TIMEOUT_MS),
            background_task_max_age_ms: DEFAULT_BACKGROUND_TASK_MAX_AGE_MS,
            background_task_silent_suppress_ms: BACKGROUND_TASK_SILENT_SUPPRESS_MS,
            task_notification_start_grace_ms: DEFAULT_TASK_NOTIFICATION_START_GRACE_MS,
            disallowed_tools: Vec::new(),
            enable_chrome_integration: false,
            native_search_mcp: None,
            history_helper: HistoryHelper::Built,
            platform: Platform::current(),
            usage_late_ms: CLAUDE_USAGE_LATE_MS,
        }
    }
}

pub struct Core {
    executable: String,
    child_env: Rc<Env>,
    spawn: SpawnFn,
    options: ClaudeStreamAdapterOptions,
    turn_inactivity_timeout_ms: Option<u64>,
    task_notification_start_grace_ms: i64,
    /// Observer work may still be persisting a public result after its native
    /// task closes (or its worker exits). Drain must include that delivery.
    pending_event_deliveries: Cell<usize>,
    workers: RefCell<IndexMap<String, WorkerRef>>,
    session_restarts: EngineSessionRestarts,
    history_helper: Option<ClaudeHistoryHelper>,
    history_reads: ClaudeHistoryReadCache,
    /// History helper calls in flight. They belong to no worker, so nothing else would wait for or end them.
    history_runs: RefCell<IndexMap<u64, Promise<()>>>,
    history_run_sequence: Cell<u64>,
    history_abort: AbortController,
    quota_cache: AdapterQuotaCache,
    /// The record that holds this Bot's newest `get_usage` answer. The answer is about the account the answering
    /// process used, and it stays the Bot's reading after that process has ended: a Bot's processes come and go
    /// with its turns, its account seldom does. It goes when a process answers again, when a process answers that
    /// the login has no windows, or when the login state the Host can see has changed.
    kept_usage: RefCell<Option<Rc<QuotaRecord>>>,
    /// The newest native Fast mode answer of an opted-in process (system/init or result), kept after that
    /// process ends so a conversation without a running process is not shown Fast as confirmed. A refusal
    /// is kept from any frame; an acceptance only from a turn's result. Model-bound and short-lived.
    fast_mode_receipt: RefCell<Option<FastModeReceipt>>,
    usage_late_ms: u64,
    quota_worker_sequence: Cell<u64>,
    passive_event_sequence: Cell<u64>,
    quota_source: RefCell<Weak<Worker>>,
    session_usage: ClaudeSessionUsage,
    destroy_promise: RefCell<Option<Promise<()>>>,
    turn_recovery: ClaudeTurnRecovery,
    /// Dedicated unpersisted forks for side questions when no parent worker is
    /// live. Never in `workers`: no turn, binding or reaping path can adopt them.
    side_processes: RefCell<IndexMap<String, ClaudeSideProcess>>,
    isolated_answers: AbortController,
    /// This CLI answered `/goal` as its own command (init list or a reply).
    /// The host writes its own `/goal` query only after that.
    native_goal_command_seen: Cell<bool>,
    idle_sweep_timer: RefCell<Option<Timer>>,
}

#[derive(Clone)]
pub struct ClaudeStreamAdapter(Rc<Core>);

pub(super) struct WeakAdapter(Weak<Core>);

impl Clone for WeakAdapter {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl WeakAdapter {
    fn upgrade(&self) -> Option<ClaudeStreamAdapter> {
        self.0.upgrade().map(ClaudeStreamAdapter)
    }
}

impl Deref for ClaudeStreamAdapter {
    type Target = Core;

    fn deref(&self) -> &Core {
        &self.0
    }
}

impl ClaudeStreamAdapter {
    pub fn new(executable: impl Into<String>, options: ClaudeStreamAdapterOptions) -> Self {
        let executable = executable.into();
        let history_helper = match &options.history_helper {
            HistoryHelper::Built => resolve_claude_history_helper_path().map(|path| spawn_claude_history_helper(&path, HelperOptions::default())),
            HistoryHelper::None => None,
            HistoryHelper::Custom(helper) => Some(helper.clone()),
        };
        let home = options.engine_home_path.as_deref().map(|home| ("CLAUDE_CONFIG_DIR", home));
        let child_env = Rc::new(options.child_env.clone().unwrap_or_else(|| Env::for_engine(home)));
        let quota_options = QuotaCacheOptions {
            cwd: options.workspace_path.clone(),
            config_path: options.config_path.clone(),
            platform: options.platform,
            ..QuotaCacheOptions::default()
        };
        let adapter = Self(Rc::new(Core {
            quota_cache: AdapterQuotaCache::new(Engine::Claude, executable.clone(), child_env.clone(), quota_options),
            executable,
            child_env,
            spawn: options.spawn.clone(),
            turn_inactivity_timeout_ms: options.turn_inactivity_timeout_ms,
            task_notification_start_grace_ms: options.task_notification_start_grace_ms.max(0),
            pending_event_deliveries: Cell::new(0),
            workers: RefCell::default(),
            session_restarts: EngineSessionRestarts::new(),
            history_helper,
            history_reads: ClaudeHistoryReadCache::default(),
            history_runs: RefCell::default(),
            history_run_sequence: Cell::new(0),
            history_abort: AbortController::new(),
            kept_usage: RefCell::default(),
            fast_mode_receipt: RefCell::default(),
            usage_late_ms: options.usage_late_ms,
            quota_worker_sequence: Cell::new(0),
            passive_event_sequence: Cell::new(0),
            quota_source: RefCell::default(),
            session_usage: ClaudeSessionUsage::new(options.usage_state_path.as_deref()),
            destroy_promise: RefCell::default(),
            turn_recovery: ClaudeTurnRecovery::new(options.recovery_state_path.as_deref()),
            side_processes: RefCell::default(),
            isolated_answers: AbortController::new(),
            native_goal_command_seen: Cell::new(false),
            idle_sweep_timer: RefCell::default(),
            options,
        }));
        if adapter.options.idle_worker_ttl_ms > 0 && adapter.options.idle_sweep_interval_ms > 0 {
            let swept = adapter.downgrade();
            let timer = set_interval(adapter.options.idle_sweep_interval_ms, move || {
                if let Some(adapter) = swept.upgrade() {
                    adapter.reap_idle_workers();
                }
            });
            *adapter.idle_sweep_timer.borrow_mut() = Some(timer);
        }
        adapter
    }

    fn downgrade(&self) -> WeakAdapter {
        WeakAdapter(Rc::downgrade(&self.0))
    }

    fn is_destroyed(&self) -> bool {
        self.destroy_promise.borrow().is_some()
    }

    fn worker(&self, session_id: &str) -> Option<WorkerRef> {
        self.workers.borrow().get(session_id).cloned()
    }

    /// `new Set(this.workers.values())`: earlier session ids can name the same process.
    fn distinct_workers(&self) -> Vec<WorkerRef> {
        let mut distinct: Vec<WorkerRef> = Vec::new();
        for worker in self.workers.borrow().values() {
            if !distinct.iter().any(|known| Rc::ptr_eq(known, worker)) {
                distinct.push(worker.clone());
            }
        }
        distinct
    }

    /// Runs a method to its end even when its caller stops waiting for it.
    async fn detached<T: Clone + 'static, F: Future<Output = Res<T>> + 'static>(&self, work: impl FnOnce(Self) -> F) -> Res<T> {
        Promise::start(work(self.clone())).await
    }
}

#[async_trait(?Send)]
impl EngineAdapter for ClaudeStreamAdapter {
    fn supports(&self, method: Method) -> bool {
        matches!(
            method,
            Method::GetAccountQuota
                | Method::SteerActiveTurn
                | Method::NativeInputCapability
                | Method::ControlNativeInput
                | Method::ListTasks
                | Method::StopTask
                | Method::RecoverSession
                | Method::GetContextUsage
                | Method::GetHistoryPreview
                | Method::GetHistoryState
                | Method::ForkHistory
                | Method::OpenSideSession
                | Method::AnswerIsolated
                | Method::RestartSession
                | Method::ListRestartTasks
                | Method::GetSpeedState
                | Method::SetSpeedState
        )
    }

    fn bridge_instruction_mode(&self) -> Option<InstructionMode> {
        Some(InstructionMode::GenericFileBlocks)
    }

    /// Ordinary sends may be taken in by the running turn (see steer);
    /// per worker readiness is supports_session_steering.
    fn steers_in_flight_sends(&self) -> bool {
        true
    }

    fn reports_steer_outcome(&self) -> bool {
        true
    }

    /// True only when this session's live worker advertised the lifecycle contract.
    fn supports_session_steering(&self, session_id: &str) -> Option<bool> {
        Some(self.input_capability(session_id).is_some())
    }

    /// A stop of this session's live worker is still settling (any fence,
    /// confirmed or not): new input would only wait. Never creates a worker.
    fn is_session_input_blocked(&self, session_id: &str) -> bool {
        self.worker(session_id).is_some_and(|worker| !worker.retired.get() && worker.stop_fence.borrow().is_some())
    }

    fn has_pending_native_work(&self) -> bool {
        self.pending_native_work()
    }

    async fn create_session(&self, chat_id: i64) -> Res<String> {
        Ok(format!("tarobot-{chat_id}"))
    }

    async fn send_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        let session_id = session_id.to_owned();
        self.detached(|this| async move { this.send_message(session_id, input).await }).await
    }

    async fn get_account_quota(&self, options: QuotaOptions) -> Res<QuotaResult> {
        self.detached(|this| async move { this.account_quota(options).await }).await
    }

    async fn steer_active_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        let session_id = session_id.to_owned();
        self.detached(|this| async move { this.steer(&session_id, input).await }).await
    }

    fn native_input_capability(&self, session_id: &str) -> Option<NativeInputCapability> {
        self.input_capability(session_id)
    }

    fn background_input_target(&self, session_id: &str, owner_key: &str) -> Option<String> {
        self.review_input_target(session_id, owner_key)
    }

    async fn control_native_input(&self, session_id: &str, input_id: &str, action: NativeInputAction) -> Res<NativeInputControlResult> {
        let (session_id, input_id) = (session_id.to_owned(), input_id.to_owned());
        self.detached(|this| async move { this.control_input(&session_id, &input_id, action).await }).await
    }

    async fn list_tasks(&self, session_id: &str) -> Res<TaskSnapshot> {
        Ok(self.task_snapshot(session_id))
    }

    async fn stop_task(&self, session_id: &str, task_id: &str, source_input_id: Option<&str>) -> Res<TaskControlResult> {
        let (session_id, task_id, source) = (session_id.to_owned(), task_id.to_owned(), source_input_id.map(str::to_owned));
        self.detached(|this| async move { Ok(this.stop_native_task(&session_id, &task_id, source.as_deref()).await) }).await
    }

    async fn recover_session(&self, session_id: &str, token: &str) -> Res<TaskControlResult> {
        Ok(self.recover(session_id, token))
    }

    async fn get_context_usage(&self, session_id: &str, _workspace_override: Option<&str>, _passive: bool) -> Res<Option<ContextUsage>> {
        let session_id = session_id.to_owned();
        self.detached(|this| async move { Ok(this.context_usage(&session_id).await) }).await
    }

    fn can_interrupt_history_snapshot(&self) -> bool {
        true
    }

    fn get_history_preview(&self, session_id: &str, workspace_override: Option<&str>) -> Option<HistoryState> {
        Some(self.history_preview(session_id, workspace_override))
    }

    async fn get_history_state(&self, session_id: &str, input: HistoryStateInput) -> Res<HistoryState> {
        let session_id = session_id.to_owned();
        self.detached(|this| async move { this.history_state(&session_id, input).await }).await
    }

    async fn fork_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        let session_id = session_id.to_owned();
        self.detached(|this| async move { this.fork(&session_id, input).await }).await
    }

    fn side_capability(&self, _workspace_override: Option<&str>, _inherit_tools: bool) -> SideCapability {
        side::SIDE_CAPABILITY
    }

    async fn open_side_session(&self, input: OpenSideInput) -> Res<Rc<dyn SideSession>> {
        self.open_side(input)
    }

    async fn answer_isolated(&self, input: IsolatedAnswerInput) -> Res<IsolatedAnswerResult> {
        self.detached(|this| async move { this.answer_alone(input).await }).await
    }

    async fn restart_session(&self, session_id: &str, options: RestartOptions) -> Res<RestartOutcome> {
        self.restart(session_id, options).await
    }

    fn session_restart_pending(&self, session_id: &str) -> Option<Promise<()>> {
        self.session_restarts.exiting(session_id)
    }

    async fn list_restart_tasks(&self, session_id: &str) -> Res<Vec<EngineTask>> {
        Ok(self.restart_impact(session_id))
    }

    async fn get_speed_state(&self, session_id: Option<&str>, _conversation_key: Option<&str>) -> Res<Option<ObservedSpeed>> {
        Ok(self.speed_state(session_id))
    }

    async fn set_speed_state(&self, session_id: Option<&str>, input: SetSpeed) -> Res<Result<ObservedSpeed, SpeedFailure>> {
        let session_id = session_id.map(str::to_owned);
        self.detached(|this| async move { Ok(this.change_speed_state(session_id.as_deref(), input).await) }).await
    }

    async fn destroy(&self) -> Res {
        let known = self.destroy_promise.read();
        if let Some(known) = known {
            return known.await;
        }
        // Publish the shared promise before cleanup invokes any event handler;
        // a handler that re-enters destroy() must join this same shutdown.
        let this = self.clone();
        let destroyed = Promise::start(async move {
            tb_js::next_turn().await;
            this.destroy_internal().await;
            Ok(())
        });
        *self.destroy_promise.borrow_mut() = Some(destroyed.clone());
        destroyed.await
    }
}
