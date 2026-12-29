//! `codex app-server` over JSON-RPC: one shared process per Bot, many threads.
//!
//! | module | topic |
//! |---|---|
//! | `process` | starting, initialising, idling and ending the shared child |
//! | `rpc`, `diagnostics` | requests, answers, and what a failure can say about them |
//! | `messages`, `routing` | notifications and server requests, and whose they are |
//! | `threads`, `models` | starting and resuming threads, their model, effort and speed |
//! | `send`, `turns` | one user turn from admission to its result |
//! | `goals`, `history`, `side`, `title`, `quota` | the other operations of the adapter |
//! | `children`, `artifacts`, `interactions` | child agents, App tools, questions and approvals |
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ops::Deref;
use std::rc::Rc;

use async_trait::async_trait;
use indexmap::IndexMap;
use tb_engine_api::{
    AdapterResponse, ClearGoal, ContextUsage, EngineAdapter, EventSink, ExternalSession, HistoryChange, HistoryResult, HistoryState, HistoryStateInput,
    InstructionMode, Method, ObservedSpeed, OpenSideInput, OpenTitleInput, QuotaOptions, QuotaResult, SetGoal, SetSpeed, SideCapability, SideSession,
    SpeedFailure, SpeedTier, SteerInput, StopBackground, StopBackgroundResult, ThreadGoalResponse, UpdateGoal, UserMessageInput, WatchGoal,
};
use tb_engine_kit::{ChildProcess, Env, SpawnFn, StdoutLineBuffer, spawn_engine_fn};
use tb_js::promise::LocalFuture;
use tb_js::{Map, Promise, Res, Value, next_turn};
use tb_protocol::approval_mode::{ApprovalMode, DEFAULT_APPROVAL_MODE};

use crate::codex_quota_process::quota_cache;
use tb_engine_kit::adapter_account_quota::AdapterQuotaCache;
use tb_engine_kit::engine_children::EngineChildren;
use tb_engine_kit::thread_writer_lock::{ThreadWriterLockHolder, find_thread_writer_lock_holder};
use tb_media::native_search_mcp::{NativeSearchMcpPlan, NativeSearchMcpPlanner};

mod artifacts;
mod children;
mod diagnostics;
pub mod errors;
mod goals;
mod history;
mod interactions;
pub mod items;
mod messages;
mod models;
mod process;
mod quota;
mod readers;
mod routing;
mod rpc;
mod send;
mod side;
#[cfg(test)]
mod tests;
mod threads;
mod title;
mod turn;
mod turns;

pub(crate) use process::{rounded, service_tier_args};
pub(crate) use quota::OwnedProcessRead;
pub(crate) use readers::{ModelSettings, load_instructions};

use diagnostics::ProtocolDiagnostic;
use rpc::PendingRequest;
use turn::{ArtifactOwner, ArtifactWake, ChildTurn, GoalWatcher, InteractiveRequest, PendingTurn, SideThread};

pub const CODEX_APP_SERVER_TURN_TIMEOUT_MS: u64 = 6 * 60 * 60_000;
pub const CODEX_APP_SERVER_INACTIVITY_TIMEOUT_MS: u64 = 30 * 60_000;
pub const CODEX_APP_SERVER_INITIALIZE_TIMEOUT_MS: u64 = 30_000;
pub const CODEX_APP_SERVER_THREAD_READ_TIMEOUT_MS: u64 = 180_000;
pub const CODEX_APP_SERVER_WAIT_FOR_IDLE_TIMEOUT_MS: u64 = 30_000;
pub const CODEX_APP_SERVER_TURN_INTERRUPT_TIMEOUT_MS: u64 = 5_000;
pub const CODEX_APP_SERVER_TURN_STEER_TIMEOUT_MS: u64 = 5_000;
pub const CODEX_APP_SERVER_GOAL_RPC_TIMEOUT_MS: u64 = 60_000;
pub const CODEX_GOAL_FINAL_TURN_TIMEOUT_MS: u64 = 60_000;

/// `(CODEX_HOME, thread, own process)`
pub type FindWriterLockHolder = Rc<dyn Fn(String, String, Option<u32>) -> LocalFuture<'static, Res<Option<ThreadWriterLockHolder>>>>;
/// Told of every write to the child, with the method of a request, before it
/// happens. An error stops the write.
pub type WriteGuard = Rc<dyn Fn(Option<&str>) -> Res>;
pub type HasAppToolRegistration = Rc<dyn Fn(String) -> LocalFuture<'static, Res<bool>>>;

/// Everything besides the executable and the workspace; the defaults are
/// those of the product.
#[derive(Clone, Default)]
pub struct CodexAppServerOptions {
    /// Without one the child gets this process's environment, minus the
    /// Telegram token.
    pub child_env: Option<Env>,
    pub spawn: Option<SpawnFn>,
    pub instructions_path: Option<String>,
    pub engine_home_path: Option<String>,
    pub config_path: Option<String>,
    pub turn_timeout_ms: Option<u64>,
    /// `Some(None)` never ends a turn for being silent.
    pub turn_inactivity_timeout_ms: Option<Option<u64>>,
    pub thread_read_timeout_ms: Option<u64>,
    pub find_thread_writer_lock_holder: Option<FindWriterLockHolder>,
    /// Host-managed Brave/Tavily MCP, added per thread when credentials are effective.
    pub native_search_mcp: Option<NativeSearchMcpPlanner>,
    pub has_app_tool_registration: Option<HasAppToolRegistration>,
    pub write_guard: Option<WriteGuard>,
}

/// What the running child was started with.
#[derive(Clone, Default, PartialEq)]
struct ModelConfig {
    model: Option<String>,
    effort: Option<String>,
    service_tier: Option<SpeedTier>,
}

#[derive(Clone)]
struct ThreadSpeed {
    model: Option<String>,
    service_tier: SpeedTier,
    requested: Option<SpeedTier>,
}

struct ListedModel {
    id: String,
    is_default: bool,
    default_reasoning_effort: Option<String>,
}

/// The newest `(thread, turn)` pairs only, oldest forgotten first.
#[derive(Default)]
struct RecentTurns {
    known: HashMap<String, HashSet<String>>,
    order: VecDeque<(String, String)>,
}

const RECENT_TURNS_MAX: usize = 256;

impl RecentTurns {
    fn add(&mut self, thread_id: &str, turn_id: &str) {
        if self.known.entry(thread_id.to_owned()).or_default().insert(turn_id.to_owned()) {
            self.order.push_back((thread_id.to_owned(), turn_id.to_owned()));
        }
        if self.order.len() > RECENT_TURNS_MAX
            && let Some((thread_id, turn_id)) = self.order.pop_front()
            && let Some(turns) = self.known.get_mut(&thread_id)
        {
            turns.remove(&turn_id);
            if turns.is_empty() {
                self.known.remove(&thread_id);
            }
        }
    }

    fn has(&self, thread_id: &str, turn_id: &str) -> bool {
        self.known.get(thread_id).is_some_and(|turns| turns.contains(turn_id))
    }

    fn clear(&mut self) {
        self.known.clear();
        self.order.clear();
    }
}

/// Codex over `codex app-server`. Cheap to clone; every clone is the same adapter.
#[derive(Clone)]
pub struct CodexAppServerAdapter(Rc<Inner>);

impl Deref for CodexAppServerAdapter {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

#[doc(hidden)]
pub struct Inner {
    codex_executable: String,
    cwd: String,
    child_env: Env,
    spawn_codex: SpawnFn,
    find_writer_lock_holder: FindWriterLockHolder,
    native_search_mcp: Option<NativeSearchMcpPlanner>,
    has_app_tool_registration: Option<HasAppToolRegistration>,
    write_guard: Option<WriteGuard>,
    instructions_path: Option<String>,
    engine_home_path: Option<String>,
    config_path: Option<String>,
    turn_timeout_ms: u64,
    turn_inactivity_timeout_ms: Option<u64>,
    thread_read_timeout_ms: u64,

    quota_cache: Rc<AdapterQuotaCache>,
    quota_identity_at_spawn: RefCell<Option<String>>,
    quota_account_generation: Cell<u64>,

    /// Plan of the live child; its credential values are only in that child's env.
    search_plan: RefCell<Option<(u64, NativeSearchMcpPlan)>>,
    search_thread_config: RefCell<HashMap<String, Promise<Rc<Map<String, Value>>>>>,
    /// Approval mode of the running app-server, captured at spawn alongside
    /// sandbox_mode. Turns only forward command approvals in "normal" mode; in
    /// bypass (danger-full-access) and full-auto the user opted out of approvals, so
    /// the turn runs with policy "never". Without this gate Codex asked even in yolo.
    current_approval_mode: Cell<ApprovalMode>,
    current_model_settings: RefCell<ModelConfig>,
    thread_observed_speed: RefCell<HashMap<String, ThreadSpeed>>,
    // Overrides only the thread tier, never the process's approval/model fingerprint.
    live_speed: Cell<Option<SpeedTier>>,
    speed_changes: RefCell<HashMap<String, Promise<()>>>,
    /// The model provider each thread was opened with.
    thread_provider: RefCell<HashMap<String, String>>,
    codex_supports_rpc_service_tier: Cell<bool>,

    child: RefCell<Option<ChildProcess>>,
    child_termination: RefCell<Option<Promise<()>>>,
    initialize_promise: RefCell<Option<Promise<()>>>,
    initialize_key: RefCell<Option<String>>,
    child_generation: Cell<u64>,

    stdout_lines: RefCell<StdoutLineBuffer>,
    stderr_tail: RefCell<String>,
    /// Cumulative chars ever appended to stderr_tail (pre-trim), used as the
    /// per-turn offset baseline for turn-scoped failure diagnostics.
    stderr_seen_chars: Cell<usize>,
    stdout_diagnostic_tail: RefCell<String>,
    last_request: RefCell<Option<ProtocolDiagnostic>>,
    last_response: RefCell<Option<ProtocolDiagnostic>>,
    last_notification: RefCell<Option<ProtocolDiagnostic>>,
    last_turn_activity: RefCell<Option<ProtocolDiagnostic>>,

    next_request_id: Cell<u64>,
    pending_requests: RefCell<BTreeMap<u64, Rc<PendingRequest>>>,
    /// Requests of the app-server by their JSON-RPC id.
    interactive_requests: RefCell<IndexMap<String, Rc<InteractiveRequest>>>,

    pending_turns: RefCell<IndexMap<String, Rc<PendingTurn>>>,
    /// Secondary index of the SAME PendingTurn objects, keyed by the engine turn id
    /// once it is known. threadId alone is ambiguous: a self-running /goal pursuit and
    /// an ordinary turn share one thread, and turn/item notifications carry a turnId
    /// (required by the app-server schema for every item/* notification). Matching on
    /// it keeps a goal's deltas/usage out of the user's turn, and lets a turn that no
    /// longer owns its thread still settle with its own text and usage.
    pending_turns_by_turn_id: RefCell<IndexMap<String, Rc<PendingTurn>>>,
    /// Watchers for a self-running thread goal (no user-initiated turn). Codex pursues a
    /// goal autonomously and emits the SAME turn/item notifications; when there is no
    /// pending turn for the thread, events fall back to this watcher so a goal can drive a
    /// live run card. Keyed by threadId. Normal turns are unaffected (pending turns win).
    goal_watchers: RefCell<IndexMap<String, Rc<GoalWatcher>>>,
    unresolved_turn_starts: RefCell<HashMap<String, Vec<Rc<PendingTurn>>>>,
    /// Covers the whole send_user_message lifecycle, including thread resume,
    /// asynchronous session events, and final thread/read.
    /// pending_turns alone starts too late and is removed before final settlement.
    active_turn_entries: RefCell<HashSet<String>>,
    completing_turns: Cell<usize>,
    retired_turn_ids: RefCell<RecentTurns>,
    /// Shell commands that still run: item id → thread and turn that started them.
    live_commands: RefCell<HashMap<String, (String, String)>>,
    engine_children: RefCell<Option<EngineChildren>>,
    settled_turn_ids: RefCell<RecentTurns>,

    loaded_threads: RefCell<HashSet<String>>,
    resumed_threads: RefCell<HashSet<String>>,
    /// Threads started here that have received nothing yet. Codex writes a
    /// thread's history with its first input, so after a child restart it
    /// reports these as gone, like a thread whose history was lost. Only these
    /// may be replaced: nothing is lost with them.
    unused_threads: RefCell<HashSet<String>>,
    /// Codex `turn/start` model/effort overrides persist onto later turns of the same
    /// loaded thread. Record each thread's initial baseline (from `thread/start` or
    /// `thread/resume`) and whether an explicit override ran on it so clearing a
    /// conversation override or applying a deferred Bot default while another thread
    /// keeps app-server busy explicitly restores the exact target model & effort (#343).
    thread_baseline_model: RefCell<HashMap<String, String>>,
    thread_overridden_model: RefCell<HashSet<String>>,
    thread_baseline_effort: RefCell<HashMap<String, String>>,
    thread_overridden_effort: RefCell<HashSet<String>>,
    cached_model_list: RefCell<Option<Rc<Vec<ListedModel>>>>,
    /// Ephemeral side forks. Never in loaded_threads: send_user_message must not
    /// resume, adopt or bind them, and their turns never touch the parent thread.
    side_threads: RefCell<HashMap<String, SideThread>>,
    /// The child that started an ordinary thread when asked for one without tools.
    title_refused_generation: Cell<Option<u64>>,
    /// Passive telemetry `(total tokens, context window)`. Codex owns its
    /// compaction threshold and timing.
    thread_context_usage: RefCell<HashMap<String, (f64, f64)>>,
    history_legacy_items_generation: Cell<Option<u64>>,

    artifact_owners: RefCell<IndexMap<String, Rc<ArtifactOwner>>>,
    /// Subagents whose parent turn is over and whose parent is not woken:
    /// child thread id → the request they worked for.
    late_children: RefCell<HashMap<String, (String, EventSink)>>,
    artifact_publications: Cell<usize>,
    /// Increases when a new child takes over, so an old publication does not
    /// count against it.
    artifact_publication_epoch: Cell<u64>,
    artifact_wakes: RefCell<IndexMap<String, ArtifactWake>>,
    wake_enabled_threads: RefCell<HashSet<String>>,
    /// Pins the native owner while a failed turn's yielded commands are checked.
    retry_tool_leases: RefCell<BTreeMap<u64, Option<tb_js::timer::Timer>>>,
    next_lease: Cell<u64>,
    /// Order of child-work evidence on this app-server stream.
    child_work_seq: Cell<u64>,
    /// Recent turn starts/completions of threads without a foreground turn here
    /// (child agents), so a child that starts before its spawn call reports
    /// completion is still attributed. Bounded; holds no content.
    recent_child_turns: RefCell<IndexMap<String, ChildTurn>>,

    idle_waiters: RefCell<Vec<tb_js::Deferred<()>>>,
    /// Remembers the initialize key whose pending config change we have already
    /// warned about, so a deferred re-init logs ONCE per distinct change instead of
    /// on every message that keeps hitting the busy child.
    deferred_config_warning_key: RefCell<Option<String>>,
    deferred_child_recycle: RefCell<Option<(u64, String)>>,
}

pub(crate) fn default_child_env(engine_home_path: Option<&str>) -> Env {
    // Otherwise inherit CODEX_HOME from the parent env so bots track the
    // same config dir the user's main Codex CLI uses. Unset → ~/.codex/.
    Env::for_engine(engine_home_path.map(|home| ("CODEX_HOME", home)))
}

impl CodexAppServerAdapter {
    pub fn new(codex_executable: &str, cwd: &str, options: CodexAppServerOptions) -> Self {
        let child_env = options.child_env.unwrap_or_else(|| default_child_env(options.engine_home_path.as_deref()));
        let config_path = options.config_path.filter(|path| !path.is_empty());
        let find_holder: FindWriterLockHolder = options.find_thread_writer_lock_holder.unwrap_or_else(|| {
            Rc::new(|codex_home, thread_id, own_pid| Box::pin(async move { Ok(find_thread_writer_lock_holder(&codex_home, &thread_id, own_pid, None).await) }))
        });
        Self(Rc::new(Inner {
            quota_cache: quota_cache(codex_executable, &child_env, Some(cwd), config_path.as_deref()),
            quota_identity_at_spawn: RefCell::default(),
            quota_account_generation: Cell::new(0),
            codex_executable: codex_executable.to_owned(),
            cwd: cwd.to_owned(),
            child_env,
            spawn_codex: options.spawn.unwrap_or_else(spawn_engine_fn),
            find_writer_lock_holder: find_holder,
            native_search_mcp: options.native_search_mcp,
            has_app_tool_registration: options.has_app_tool_registration,
            write_guard: options.write_guard,
            instructions_path: options.instructions_path.filter(|path| !path.is_empty()),
            engine_home_path: options.engine_home_path,
            config_path,
            turn_timeout_ms: options.turn_timeout_ms.unwrap_or(CODEX_APP_SERVER_TURN_TIMEOUT_MS),
            turn_inactivity_timeout_ms: options.turn_inactivity_timeout_ms.unwrap_or(Some(CODEX_APP_SERVER_INACTIVITY_TIMEOUT_MS)),
            thread_read_timeout_ms: options.thread_read_timeout_ms.unwrap_or(CODEX_APP_SERVER_THREAD_READ_TIMEOUT_MS),
            search_plan: RefCell::default(),
            search_thread_config: RefCell::default(),
            current_approval_mode: Cell::new(DEFAULT_APPROVAL_MODE),
            current_model_settings: RefCell::default(),
            thread_observed_speed: RefCell::default(),
            live_speed: Cell::default(),
            speed_changes: RefCell::default(),
            thread_provider: RefCell::default(),
            codex_supports_rpc_service_tier: Cell::new(true),
            child: RefCell::default(),
            child_termination: RefCell::default(),
            initialize_promise: RefCell::default(),
            initialize_key: RefCell::default(),
            child_generation: Cell::new(0),
            stdout_lines: RefCell::new(StdoutLineBuffer::new(diagnostics::looks_like_json_rpc_line)),
            stderr_tail: RefCell::default(),
            stderr_seen_chars: Cell::new(0),
            stdout_diagnostic_tail: RefCell::default(),
            last_request: RefCell::default(),
            last_response: RefCell::default(),
            last_notification: RefCell::default(),
            last_turn_activity: RefCell::default(),
            next_request_id: Cell::new(1),
            pending_requests: RefCell::default(),
            interactive_requests: RefCell::default(),
            pending_turns: RefCell::default(),
            pending_turns_by_turn_id: RefCell::default(),
            goal_watchers: RefCell::default(),
            unresolved_turn_starts: RefCell::default(),
            active_turn_entries: RefCell::default(),
            completing_turns: Cell::new(0),
            retired_turn_ids: RefCell::default(),
            live_commands: RefCell::default(),
            engine_children: RefCell::default(),
            settled_turn_ids: RefCell::default(),
            loaded_threads: RefCell::default(),
            resumed_threads: RefCell::default(),
            unused_threads: RefCell::default(),
            thread_baseline_model: RefCell::default(),
            thread_overridden_model: RefCell::default(),
            thread_baseline_effort: RefCell::default(),
            thread_overridden_effort: RefCell::default(),
            cached_model_list: RefCell::default(),
            side_threads: RefCell::default(),
            title_refused_generation: Cell::new(None),
            thread_context_usage: RefCell::default(),
            history_legacy_items_generation: Cell::new(None),
            artifact_owners: RefCell::default(),
            late_children: RefCell::default(),
            artifact_publications: Cell::new(0),
            artifact_publication_epoch: Cell::new(0),
            artifact_wakes: RefCell::default(),
            wake_enabled_threads: RefCell::default(),
            retry_tool_leases: RefCell::default(),
            next_lease: Cell::new(0),
            child_work_seq: Cell::new(0),
            recent_child_turns: RefCell::default(),
            idle_waiters: RefCell::default(),
            deferred_config_warning_key: RefCell::default(),
            deferred_child_recycle: RefCell::default(),
        }))
    }

    /// The thread usage Codex last pushed (`thread/tokenUsage/updated`); null before the first turn of this process.
    fn context_usage(&self, session_id: &str) -> Option<ContextUsage> {
        let usage = self.thread_context_usage.borrow().get(session_id).copied();
        usage.map(|(total_tokens, window)| ContextUsage {
            pressure_tokens: Some(total_tokens as u64),
            context_window: Some(window as u64),
            ..ContextUsage::default()
        })
    }
}

/// What tests of the original do with the inside of the adapter.
#[cfg(test)]
impl CodexAppServerAdapter {
    /// A pursuit that only exists for the tests of what it holds back.
    pub(crate) fn pretend_goal(&self, thread_id: &str) {
        let watcher = GoalWatcher::new(None, None, None, None, Promise::resolved(()));
        self.goal_watchers.borrow_mut().insert(thread_id.to_owned(), Rc::new(watcher));
    }

    /// `None` for a method they do not call.
    pub(crate) async fn call_inside(&self, method: &str, args: &[Value]) -> Option<Res<Option<Value>>> {
        let text = |index: usize| args[index].as_str().unwrap().to_owned();
        Some(match method {
            "isIdle" => Ok(Some(self.is_idle().into())),
            "historyBlock" => Ok(self.history_block(&text(0)).map(|blocked| blocked.as_str().into())),
            "waitForIdle" => self.wait_for_idle().await.map(|()| None),
            "startChildAndInitialize" => {
                let args = args[0].as_array().unwrap().iter().map(|arg| arg.as_str().unwrap().to_owned()).collect();
                self.start_child_and_initialize(args).await.map(|()| None)
            }
            "request" => {
                let limit = args[2]["timeoutMs"].as_u64().unwrap();
                self.request(&text(0), args[1].clone(), rpc::RequestOptions::within(limit)).await.map(Some)
            }
            _ => return None,
        })
    }
}

/// A request that timed out takes its child down one turn later (`request`);
/// whoever called the adapter hears of the failure after that.
async fn after_teardown<T>(work: impl Future<Output = Res<T>>) -> Res<T> {
    let result = work.await;
    if result.as_ref().is_err_and(|error| errors::timed_out_generation(error).is_some()) {
        next_turn().await;
    }
    result
}

#[async_trait(?Send)]
impl EngineAdapter for CodexAppServerAdapter {
    fn supports(&self, method: Method) -> bool {
        matches!(
            method,
            Method::GetAccountQuota
                | Method::SteerActiveTurn
                | Method::StopBackgroundWork
                | Method::ValidateExternalSession
                | Method::GetContextUsage
                | Method::GetThreadGoal
                | Method::SetThreadGoal
                | Method::UpdateThreadGoal
                | Method::WatchThreadGoal
                | Method::ClearThreadGoal
                | Method::GetHistoryPreview
                | Method::GetHistoryState
                | Method::ForkHistory
                | Method::RewindHistory
                | Method::OpenSideSession
                | Method::OpenTitleSession
                | Method::GetSpeedState
                | Method::SetSpeedState
        )
    }

    fn turn_runtime_limit_ms(&self) -> Option<Option<u64>> {
        Some(Some(self.turn_timeout_ms))
    }

    fn bridge_instruction_mode(&self) -> Option<InstructionMode> {
        Some(InstructionMode::OutputDirectory)
    }

    fn supports_session_steering(&self, session_id: &str) -> Option<bool> {
        Some(self.can_steer(session_id))
    }

    fn goal_dispatch_ready(&self, session_id: &str, source_message_id: &str) -> bool {
        self.can_steer_goal(session_id)
            && self.goal_watcher(session_id).is_some_and(|watcher| {
                watcher.source_message_id.as_deref() == Some(source_message_id)
                    && watcher.setup_done.is_settled()
                    && !watcher.refresh_pending.get()
                    && !watcher.refresh_in_flight.get()
                    && watcher.latest_goal.borrow().as_ref().is_some_and(|goal| goal.status == tb_engine_api::GoalStatus::Active)
            })
    }

    fn supports_goal_steering(&self, session_id: &str) -> bool {
        self.can_steer_goal(session_id)
    }

    async fn create_session(&self, chat_id: i64) -> Res<String> {
        Ok(format!("tarobot-{chat_id}"))
    }

    async fn send_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        after_teardown(self.send(session_id, input)).await
    }

    async fn get_account_quota(&self, options: QuotaOptions) -> Res<QuotaResult> {
        self.account_quota(options).await
    }

    async fn steer_active_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        self.steer(session_id, input).await
    }

    async fn steer_goal_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        self.steer_goal(session_id, input).await
    }

    async fn stop_background_work(&self, session_id: &str, input: StopBackground) -> Res<StopBackgroundResult> {
        self.stop_background(session_id, input).await
    }

    /// Codex can load the session or not; it reports nothing about it.
    async fn validate_external_session(&self, session_id: &str, _workspace_override: Option<&str>) -> Res<Option<ExternalSession>> {
        after_teardown(self.validate_session(session_id)).await.map(|()| None)
    }

    async fn get_context_usage(&self, session_id: &str, _workspace_override: Option<&str>, _passive: bool) -> Res<Option<ContextUsage>> {
        Ok(self.context_usage(session_id))
    }

    async fn get_thread_goal(&self, session_id: &str, workspace_override: Option<&str>) -> Res<ThreadGoalResponse> {
        after_teardown(self.goal(session_id, workspace_override)).await
    }

    async fn set_thread_goal(&self, session_id: &str, input: SetGoal) -> Res<ThreadGoalResponse> {
        after_teardown(self.set_goal(session_id, input)).await
    }

    async fn update_thread_goal(&self, session_id: &str, input: UpdateGoal) -> Res<ThreadGoalResponse> {
        after_teardown(self.update_goal(session_id, input)).await
    }

    async fn watch_thread_goal(&self, session_id: &str, input: WatchGoal) -> Res<ThreadGoalResponse> {
        after_teardown(self.watch_goal(session_id, input)).await
    }

    async fn clear_thread_goal(&self, session_id: &str, input: ClearGoal) -> Res<(bool, Option<String>)> {
        after_teardown(self.clear_goal(session_id, input)).await
    }

    fn get_history_preview(&self, session_id: &str, _workspace_override: Option<&str>) -> Option<HistoryState> {
        Some(self.history_preview(session_id))
    }

    async fn get_history_state(&self, session_id: &str, input: HistoryStateInput) -> Res<HistoryState> {
        Ok(self.history_state(session_id, input).await)
    }

    async fn fork_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        after_teardown(self.change_history(history::Change::Fork, session_id, input)).await
    }

    async fn rewind_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        after_teardown(self.change_history(history::Change::Rewind, session_id, input)).await
    }

    fn side_capability(&self, _workspace_override: Option<&str>, inherit_tools: bool) -> SideCapability {
        side::capability(inherit_tools)
    }

    async fn open_side_session(&self, input: OpenSideInput) -> Res<Rc<dyn SideSession>> {
        after_teardown(self.open_side(input)).await
    }

    fn title_capability(&self) -> bool {
        self.can_title()
    }

    /// Runs to its end even if nobody waits, so that no thread is started and then forgotten.
    async fn open_title_session(&self, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        Promise::start(after_teardown(self.clone().open_title(input))).await
    }

    async fn get_speed_state(&self, session_id: Option<&str>, _conversation_key: Option<&str>) -> Res<Option<ObservedSpeed>> {
        Ok(self.speed_state(session_id))
    }

    async fn set_speed_state(&self, session_id: Option<&str>, input: SetSpeed) -> Res<Result<ObservedSpeed, SpeedFailure>> {
        Ok(Ok(self.apply_speed(session_id, input.tier).await))
    }

    /// Ends once this adapter's own quota helpers have closed (as the other
    /// adapters' destroy); it never fails.
    async fn destroy(&self) -> Res {
        let _ = self.shut_down(None, None).await;
        Ok(())
    }
}
