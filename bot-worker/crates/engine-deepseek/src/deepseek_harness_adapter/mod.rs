//! `src/codex/deepseek-harness-adapter.ts`: one Bot's conversations in the
//! DeepSeek Harness.
//!
//! `turn` follows a user message from its prompt to its result, `frames` finds
//! out whose event a frame is, `stream` turns events into what the App shows,
//! `failures` ends what the harness reports as failed or gone.
//! `subagents`, `jobs` and `tasks` track work that outlives a turn, `goals` and
//! `budget` native goals, `projections` the state the harness reports per
//! session. `approvals` asks the user, `configuration` prepares a session,
//! `history` forks one, `quota` reads the account and `lifecycle` connects,
//! recovers and lets go of the harness.
mod approvals;
mod budget;
mod configuration;
mod failures;
mod frames;
mod goals;
mod history;
mod jobs;
mod lifecycle;
mod parse;
mod projections;
mod quota;
mod state;
mod stream;
mod subagents;
mod tasks;
#[cfg(test)]
mod tests;
mod title;
mod turn;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::{Rc, Weak};

use async_trait::async_trait;
pub use configuration::{DeepSeekHarnessModelSelection, DeepSeekHarnessPermissionPreset, deep_seek_model_selection};
use indexmap::{IndexMap, IndexSet};
use parse::Job;
pub use parse::deepseek_transient_retry_reason;
use projections::SessionValues;
use state::{BackgroundTurn, Claim, GoalBudget, GoalWatcher, ModelGoal, PendingTurn, Routing, Subagent, SubagentCall, TaskTokens};
use tb_config::deepseek_config_source::DeepSeekConfigSource;
use tb_engine_api::{
    AdapterResponse, ClearGoal, ContextUsage, EngineAdapter, ExternalSession, HistoryChange, HistoryResult, HistoryState, HistoryStateInput, InstructionMode,
    Method, OpenTitleInput, QuotaOptions, QuotaResult, SetGoal, SideSession, SteerInput, StopBackground, StopBackgroundResult, TaskControlResult, TaskSnapshot,
    ThreadGoalResponse, UserMessageInput, WatchGoal,
};
use tb_engine_kit::Env;
use tb_engine_kit::engine_timeouts::ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS;
use tb_js::promise::Chain;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortController, AbortSignal, Deferred, Promise, Res, Value, path};
use tb_state::cron_timezone::resolve_default_cron_timezone_from;

use crate::deepseek_app_tools::{DeepSeekAppToolBinding, DeepSeekBudgetPause, DeepSeekPromptSteer, DeepSeekPromptStop, DeepSeekSteerInput, GoalRef};
use crate::deepseek_harness_host::{DeepSeekHarnessHost, SharedHome};
use crate::deepseek_harness_protocol::{HistoryPage, ProtocolHandlers, Receipt, ReplyError, ServerRequest};
use crate::deepseek_title::{DeepSeekTitleReply, DeepSeekTitleRequest};

pub const DEEPSEEK_HARNESS_TURN_TIMEOUT_MS: u64 = 6 * 60 * 60_000;
pub const DEEPSEEK_HARNESS_INACTIVITY_TIMEOUT_MS: u64 = ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS;
pub const DEEPSEEK_GOAL_FINAL_TURN_TIMEOUT_MS: u64 = 60_000;
pub const DEEPSEEK_SESSION_APPROVAL_GRANT_LIMIT: usize = 128;
pub const DEEPSEEK_SUBAGENT_REMOVAL_FALLBACK_MS: u64 = 1_000;

/// Appended only when the Host has configured managed search.
pub const DEEPSEEK_HARNESS_SEARCH_TOOL_NOTE: &str = concat!(
    "In DeepSeek Harness, the host-provided Search MCP tools are exposed as `mcp__cctb_search__web_extract` and `mcp__cctb_search__web_search`.",
    " ",
    "Prefer `mcp__cctb_search__web_search` for external facts that may have changed, including requests to check or verify the latest/current state, model or software versions/features/releases, prices/rates, laws/policies/regulations, news, benchmark scores/leaderboards, and medical/legal/financial claims.",
    " ",
    "When the user provides an exact URL, call `mcp__cctb_search__web_extract` first; for blocked or dynamic pages use Scrapling, then use web search for discovery or if both direct routes fail. Disclose web use and cite source links.",
    " ",
    "For repository, workspace, or local-machine state, inspect the local environment instead of searching the web. Stable concepts may be answered directly.",
    " ",
    "If Search MCP is unavailable or fails, use the Harness native search/fetch tools as fallback and disclose the failed route. If neither route can verify a claim, label it unverified; never present memory as a current fact.",
);

/// The harness as the adapter needs it. Methods with a default body are
/// optional; the default says that this gateway cannot do it.
#[async_trait(?Send)]
#[allow(unused_variables, reason = "the names in the default bodies are documentation")]
pub trait DeepSeekHarnessGateway {
    /// Only the official Windows Desktop launcher holds the installer open.
    fn holds_desktop_installation(&self) -> bool {
        false
    }
    async fn desktop_is_idle(&self) -> Res<bool> {
        Ok(false)
    }
    /// Host-owned macOS Office mitigation; absent on other platforms/gateways.
    fn office_tool_timeout_ms(&self) -> Option<u64> {
        None
    }
    async fn install_app_tools(&self, input: DeepSeekAppToolBinding) -> Res<bool> {
        Ok(false)
    }
    /// `keep_goal`: a goal the App follows goes on after the stopped turn.
    async fn cancel_prompt(&self, session_id: &str, source_rpc_id: &str, keep_goal: bool) -> Res<DeepSeekPromptStop> {
        Ok(DeepSeekPromptStop::Unsupported)
    }
    /// Whether `steer_prompt` is there at all.
    fn steers_prompts(&self) -> bool {
        false
    }
    async fn steer_prompt(&self, input: DeepSeekSteerInput) -> Res<DeepSeekPromptSteer> {
        Ok(DeepSeekPromptSteer::Unsupported)
    }
    /// Whether `pause_goal_for_budget` is there at all.
    fn pauses_goals_for_budget(&self) -> bool {
        false
    }
    async fn pause_goal_for_budget(&self, session_id: &str, goal: &GoalRef) -> Res<DeepSeekBudgetPause> {
        Ok(DeepSeekBudgetPause::Unsupported)
    }
    /// Whether `write_title` is there at all.
    fn writes_titles(&self) -> bool {
        false
    }
    /// One model call without tools or a session; see `deepseek_title`.
    async fn write_title(&self, input: DeepSeekTitleRequest, signal: &AbortSignal) -> Res<DeepSeekTitleReply> {
        Ok(DeepSeekTitleReply::Unsupported)
    }
    /// A shell command of the engine has started or ended, so that none outlives an engine that dies.
    fn command_runs(&self, id: &str, runs: bool) {}
    async fn connect(&self, handlers: ProtocolHandlers) -> Res;
    async fn request(&self, method: &str, payload: Value, signal: Option<&AbortSignal>) -> Res<Value>;
    /// `request("session.history", payload)`, sharing events instead of copying them.
    async fn history(&self, payload: Value, signal: Option<&AbortSignal>) -> Res<HistoryPage> {
        Ok(HistoryPage::from_value(self.request("session.history", payload, signal).await?))
    }
    async fn respond(&self, rpc_id: &str, value: Value) -> Res<Receipt>;
    async fn respond_error(&self, rpc_id: &str, error: &ReplyError) -> Res<Receipt>;
    async fn close(&self) -> Res;
}

#[async_trait(?Send)]
impl DeepSeekHarnessGateway for DeepSeekHarnessHost {
    fn holds_desktop_installation(&self) -> bool {
        self.holds_desktop_installation()
    }
    async fn desktop_is_idle(&self) -> Res<bool> {
        self.desktop_is_idle().await
    }
    fn office_tool_timeout_ms(&self) -> Option<u64> {
        self.office_tool_timeout_ms()
    }
    async fn install_app_tools(&self, input: DeepSeekAppToolBinding) -> Res<bool> {
        self.install_app_tools(input).await
    }
    async fn cancel_prompt(&self, session_id: &str, source_rpc_id: &str, keep_goal: bool) -> Res<DeepSeekPromptStop> {
        self.cancel_prompt(session_id, source_rpc_id, keep_goal).await
    }
    fn steers_prompts(&self) -> bool {
        true
    }
    async fn steer_prompt(&self, input: DeepSeekSteerInput) -> Res<DeepSeekPromptSteer> {
        self.steer_prompt(input).await
    }
    fn pauses_goals_for_budget(&self) -> bool {
        true
    }
    async fn pause_goal_for_budget(&self, session_id: &str, goal: &GoalRef) -> Res<DeepSeekBudgetPause> {
        self.pause_goal_for_budget(session_id, goal).await
    }
    fn writes_titles(&self) -> bool {
        true
    }
    async fn write_title(&self, input: DeepSeekTitleRequest, signal: &AbortSignal) -> Res<DeepSeekTitleReply> {
        self.write_title(input, signal).await
    }
    fn command_runs(&self, id: &str, runs: bool) {
        self.command_runs(id, runs);
    }
    async fn connect(&self, handlers: ProtocolHandlers) -> Res {
        self.connect(handlers).await
    }
    async fn request(&self, method: &str, payload: Value, signal: Option<&AbortSignal>) -> Res<Value> {
        self.request(method, payload, signal).await
    }
    async fn history(&self, payload: Value, signal: Option<&AbortSignal>) -> Res<HistoryPage> {
        self.history(payload, signal).await
    }
    async fn respond(&self, rpc_id: &str, value: Value) -> Res<Receipt> {
        self.respond(rpc_id, value, None).await
    }
    async fn respond_error(&self, rpc_id: &str, error: &ReplyError) -> Res<Receipt> {
        self.respond_error(rpc_id, error, None).await
    }
    async fn close(&self) -> Res {
        self.close().await;
        Ok(())
    }
}

#[derive(Clone)]
pub struct DeepSeekHarnessAdapterOptions {
    pub gateway: Rc<dyn DeepSeekHarnessGateway>,
    pub search_mcp_enabled: bool,
    pub workspace_path: String,
    pub shared_home: Option<SharedHome>,
    pub source: DeepSeekConfigSource,
    pub child_env: Option<Env>,
    pub permission_preset: DeepSeekHarnessPermissionPreset,
    pub model: Option<DeepSeekHarnessModelSelection>,
    pub config_path: Option<String>,
    pub goal_state_path: Option<String>,
    /// `None`: the time zone of this computer.
    pub client_time_zone: Option<String>,
    pub turn_settle_delay_ms: u64,
    pub background_review_grace_ms: u64,
    pub subagent_removal_fallback_ms: u64,
    /// `None`: no limit.
    pub turn_timeout_ms: Option<u64>,
    /// `None`: no limit.
    pub inactivity_timeout_ms: Option<u64>,
}

impl DeepSeekHarnessAdapterOptions {
    pub fn new(gateway: Rc<dyn DeepSeekHarnessGateway>, workspace_path: impl Into<String>) -> Self {
        Self {
            gateway,
            search_mcp_enabled: false,
            workspace_path: workspace_path.into(),
            shared_home: None,
            source: DeepSeekConfigSource::Web,
            child_env: None,
            permission_preset: DeepSeekHarnessPermissionPreset::WorkspaceWrite,
            model: None,
            config_path: None,
            goal_state_path: None,
            client_time_zone: None,
            turn_settle_delay_ms: 50,
            background_review_grace_ms: 15_000,
            subagent_removal_fallback_ms: DEEPSEEK_SUBAGENT_REMOVAL_FALLBACK_MS,
            turn_timeout_ms: Some(DEEPSEEK_HARNESS_TURN_TIMEOUT_MS),
            inactivity_timeout_ms: Some(DEEPSEEK_HARNESS_INACTIVITY_TIMEOUT_MS),
        }
    }
}

fn resolved(value: &str) -> String {
    path::resolve(&[value])
}

/// `(cleared, session id)`
type Cleared = (bool, Option<String>);

struct Adapter {
    options: DeepSeekHarnessAdapterOptions,
    client_time_zone: String,
    known_workspaces: RefCell<HashMap<String, String>>,
    configured_sessions: RefCell<HashMap<String, String>>,
    active_sessions: RefCell<HashSet<String>>,
    pending_turns: RefCell<IndexMap<String, Rc<PendingTurn>>>,
    goal_watchers: RefCell<IndexMap<String, Rc<GoalWatcher>>>,
    background_turns: RefCell<IndexMap<String, Rc<BackgroundTurn>>>,
    /// The goal the model set or resumed in a user's turn.
    model_goals: RefCell<HashMap<String, Rc<ModelGoal>>>,
    /// Native cancellation is session-scoped. Fence new foreground admissions
    /// across goal clear/cancel so a delayed cancel cannot hit a new user turn.
    goal_clears: RefCell<HashMap<String, Promise<Cleared>>>,
    routing: RefCell<HashMap<String, Routing>>,
    event_seqs: RefCell<HashMap<String, i64>>,
    jobs: RefCell<IndexMap<String, IndexMap<String, Rc<Job>>>>,
    job_owners: RefCell<HashMap<String, HashMap<String, Rc<Claim>>>>,
    subagents_by_root: RefCell<IndexMap<String, IndexMap<String, Rc<Subagent>>>>,
    subagents: RefCell<IndexMap<String, Rc<Subagent>>>,
    task_tokens: RefCell<HashMap<String, TaskTokens>>,
    pending_subagent_calls: RefCell<HashMap<String, VecDeque<SubagentCall>>>,
    approval_grants: RefCell<HashMap<String, IndexSet<String>>>,
    values: RefCell<HashMap<String, SessionValues>>,
    goal_usage_probes: RefCell<HashSet<String>>,
    goal_budgets: RefCell<HashMap<String, GoalBudget>>,
    /// By session and goal.
    budget_pauses: RefCell<HashMap<(String, String), Promise<()>>>,
    /// The last frame of each session still being handled.
    event_chains: RefCell<HashMap<String, Promise<()>>>,
    buffered_frames: RefCell<Vec<ServerRequest>>,
    /// Their turns failed when the engine died; what it still wrote about them is read once it is back.
    lost_sessions: RefCell<IndexSet<String>>,
    /// Which field name for attachments this harness takes, once known.
    command_attachment_field: Cell<Option<&'static str>>,
    harness_users: Cell<usize>,
    idle_epoch: Cell<u64>,
    idle_timer: RefCell<Option<Timer>>,
    releasing_desktop: RefCell<Option<Promise<()>>>,
    detached_sessions: RefCell<HashSet<String>>,
    connecting: RefCell<Option<Promise<()>>>,
    host_default_model: RefCell<Option<DeepSeekHarnessModelSelection>>,
    host_default_model_read: RefCell<Option<Promise<DeepSeekHarnessModelSelection>>>,
    goal_state_load: RefCell<Option<Promise<()>>>,
    goal_state_writes: Chain,
    recovery: RefCell<Option<Deferred<()>>>,
    recovering: Cell<bool>,
    destroyed: Cell<bool>,
    /// Ends titles when the adapter goes away.
    retiring: AbortController,
    cached_quota: RefCell<Option<(String, Value)>>,
    quota_proof_key: [u8; 32],
    quota_host_generation: Cell<u64>,
    quota_aborts: RefCell<Vec<AbortController>>,
    this: Weak<Adapter>,
}

#[derive(Clone)]
pub struct DeepSeekHarnessAdapter(Rc<Adapter>);

impl DeepSeekHarnessAdapter {
    pub fn new(options: DeepSeekHarnessAdapterOptions) -> Self {
        let shared_home = options.shared_home.map(|home| match home {
            SharedHome::At(path) => SharedHome::At(resolved(&path)),
            SharedHome::Resolve(find) => SharedHome::Resolve(find),
        });
        let system_zone = || resolve_default_cron_timezone_from(|name| if name == "CCTB_TIMEZONE" { None } else { tb_engine_kit::env::var(name) });
        let mut quota_proof_key = [0; 32];
        quota_proof_key.copy_from_slice(&tb_js::hash::random_bytes(32));
        Self(Rc::new_cyclic(|this| Adapter {
            client_time_zone: options.client_time_zone.clone().unwrap_or_else(system_zone),
            options: DeepSeekHarnessAdapterOptions {
                workspace_path: resolved(&options.workspace_path),
                shared_home,
                goal_state_path: options.goal_state_path.as_deref().filter(|path| !path.is_empty()).map(resolved),
                ..options
            },
            known_workspaces: RefCell::default(),
            configured_sessions: RefCell::default(),
            active_sessions: RefCell::default(),
            pending_turns: RefCell::default(),
            goal_watchers: RefCell::default(),
            background_turns: RefCell::default(),
            model_goals: RefCell::default(),
            goal_clears: RefCell::default(),
            routing: RefCell::default(),
            event_seqs: RefCell::default(),
            jobs: RefCell::default(),
            job_owners: RefCell::default(),
            subagents_by_root: RefCell::default(),
            subagents: RefCell::default(),
            task_tokens: RefCell::default(),
            pending_subagent_calls: RefCell::default(),
            approval_grants: RefCell::default(),
            values: RefCell::default(),
            goal_usage_probes: RefCell::default(),
            goal_budgets: RefCell::default(),
            budget_pauses: RefCell::default(),
            event_chains: RefCell::default(),
            buffered_frames: RefCell::default(),
            lost_sessions: RefCell::default(),
            command_attachment_field: Cell::new(None),
            harness_users: Cell::new(0),
            idle_epoch: Cell::new(0),
            idle_timer: RefCell::default(),
            releasing_desktop: RefCell::default(),
            detached_sessions: RefCell::default(),
            connecting: RefCell::default(),
            host_default_model: RefCell::default(),
            host_default_model_read: RefCell::default(),
            goal_state_load: RefCell::default(),
            goal_state_writes: Chain::new(),
            recovery: RefCell::default(),
            recovering: Cell::new(false),
            destroyed: Cell::new(false),
            retiring: AbortController::new(),
            cached_quota: RefCell::default(),
            quota_proof_key,
            quota_host_generation: Cell::new(0),
            quota_aborts: RefCell::default(),
            this: this.clone(),
        }))
    }
}

impl Adapter {
    fn strong(&self) -> Rc<Adapter> {
        self.this.upgrade().unwrap_or_else(|| unreachable!("an adapter method runs on a living adapter"))
    }

    fn gateway(&self) -> &Rc<dyn DeepSeekHarnessGateway> {
        &self.options.gateway
    }

    /// `setTimeout` whose callback gets the adapter. The timer does not keep it alive.
    fn timer(&self, ms: u64, callback: impl FnOnce(&Rc<Adapter>) + 'static) -> Timer {
        let this = self.this.clone();
        set_timeout(ms, move || {
            if let Some(this) = this.upgrade() {
                callback(&this);
            }
        })
    }

    fn pending(&self, session_id: &str) -> Option<Rc<PendingTurn>> {
        self.pending_turns.borrow().get(session_id).cloned()
    }

    fn all_pending(&self) -> Vec<Rc<PendingTurn>> {
        self.pending_turns.borrow().values().cloned().collect()
    }

    fn watcher(&self, session_id: &str) -> Option<Rc<GoalWatcher>> {
        self.goal_watchers.borrow().get(session_id).cloned()
    }

    fn all_watchers(&self) -> Vec<Rc<GoalWatcher>> {
        self.goal_watchers.borrow().values().cloned().collect()
    }

    fn background_turn(&self, session_id: &str) -> Option<Rc<BackgroundTurn>> {
        self.background_turns.borrow().get(session_id).cloned()
    }

    fn subagent(&self, child_id: &str) -> Option<Rc<Subagent>> {
        self.subagents.borrow().get(child_id).cloned()
    }

    /// The sub-agents of a conversation, in the order they appeared.
    fn subagents_of(&self, root_session_id: &str) -> Vec<Rc<Subagent>> {
        self.subagents_by_root.borrow().get(root_session_id).map(|subagents| subagents.values().cloned().collect()).unwrap_or_default()
    }

    fn jobs_of(&self, session_id: &str) -> Vec<Rc<Job>> {
        self.jobs.borrow().get(session_id).map(|jobs| jobs.values().cloned().collect()).unwrap_or_default()
    }
}

#[async_trait(?Send)]
impl EngineAdapter for DeepSeekHarnessAdapter {
    fn supports(&self, method: Method) -> bool {
        matches!(
            method,
            Method::GetAccountQuota
                | Method::SteerActiveTurn
                | Method::ListTasks
                | Method::StopTask
                | Method::StopBackgroundWork
                | Method::ValidateExternalSession
                | Method::ListExternalSessions
                | Method::GetContextUsage
                | Method::GetThreadGoal
                | Method::SetThreadGoal
                | Method::WatchThreadGoal
                | Method::ClearThreadGoal
                | Method::GetHistoryPreview
                | Method::GetHistoryState
                | Method::ForkHistory
                | Method::OpenTitleSession
        )
    }

    fn turn_runtime_limit_ms(&self) -> Option<Option<u64>> {
        Some(self.0.options.turn_timeout_ms)
    }

    fn bridge_instruction_mode(&self) -> Option<InstructionMode> {
        Some(InstructionMode::GenericFileBlocks)
    }

    fn supports_session_steering(&self, session_id: &str) -> Option<bool> {
        Some(self.0.supports_session_steering(session_id))
    }

    fn goal_dispatch_ready(&self, session_id: &str, source_message_id: &str) -> bool {
        self.0.supports_goal_steering(session_id)
            && self.0.watcher(session_id).is_some_and(|watcher| {
                watcher.source_message_id.as_deref() == Some(source_message_id)
                    && watcher.latest_goal.borrow().as_ref().is_some_and(|goal| goal.status == tb_engine_api::GoalStatus::Active)
            })
    }

    fn supports_goal_steering(&self, session_id: &str) -> bool {
        self.0.supports_goal_steering(session_id)
    }

    async fn create_session(&self, _chat_id: i64) -> Res<String> {
        let _operation = self.0.use_harness();
        self.0.ensure_operational(None).await?;
        let session_id = format!("session-{}", tb_js::hash::uuid());
        self.0.create_or_attach_session(&session_id, &self.0.options.workspace_path, None).await?;
        Ok(session_id)
    }

    async fn send_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        self.0.send_user_message(session_id, input).await
    }

    async fn get_account_quota(&self, options: QuotaOptions) -> Res<QuotaResult> {
        self.0.get_account_quota(options).await
    }

    async fn steer_active_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        self.0.steer_active_turn(session_id, input).await
    }

    async fn steer_goal_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        self.0.steer_goal_turn(session_id, input).await
    }

    async fn list_tasks(&self, session_id: &str) -> Res<TaskSnapshot> {
        Ok(self.0.list_tasks(session_id))
    }

    async fn stop_task(&self, session_id: &str, task_id: &str, source_input_id: Option<&str>) -> Res<TaskControlResult> {
        Ok(self.0.stop_task(session_id, task_id, source_input_id).await)
    }

    async fn stop_background_work(&self, session_id: &str, input: StopBackground) -> Res<StopBackgroundResult> {
        self.0.stop_background_work(session_id, input).await
    }

    async fn validate_external_session(&self, session_id: &str, workspace_override: Option<&str>) -> Res<Option<ExternalSession>> {
        self.0.validate_external_session(session_id, workspace_override).await.map(Some)
    }

    async fn list_external_sessions(&self, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        self.0.list_external_sessions(cwd, limit).await
    }

    async fn get_context_usage(&self, session_id: &str, _workspace_override: Option<&str>, passive: bool) -> Res<Option<ContextUsage>> {
        self.0.get_context_usage(session_id, passive).await
    }

    async fn get_thread_goal(&self, session_id: &str, _workspace_override: Option<&str>) -> Res<ThreadGoalResponse> {
        self.0.get_thread_goal(session_id).await
    }

    async fn set_thread_goal(&self, session_id: &str, input: SetGoal) -> Res<ThreadGoalResponse> {
        self.0.set_thread_goal(session_id, input).await
    }

    async fn watch_thread_goal(&self, session_id: &str, input: WatchGoal) -> Res<ThreadGoalResponse> {
        self.0.watch_thread_goal(session_id, input).await
    }

    async fn clear_thread_goal(&self, session_id: &str, _input: ClearGoal) -> Res<Cleared> {
        self.0.clear_thread_goal(session_id).await
    }

    fn get_history_preview(&self, session_id: &str, _workspace_override: Option<&str>) -> Option<HistoryState> {
        Some(self.0.history_preview(session_id))
    }

    async fn get_history_state(&self, session_id: &str, input: HistoryStateInput) -> Res<HistoryState> {
        Ok(self.0.history_state(session_id, input).await)
    }

    async fn fork_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        Ok(self.0.fork_history(session_id, input).await)
    }

    fn title_capability(&self) -> bool {
        self.0.title_capability()
    }

    async fn open_title_session(&self, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        let adapter = self.0.clone();
        Promise::start(async move { adapter.open_title_session(input).await }).await
    }

    async fn destroy(&self) -> Res {
        self.0.destroy().await
    }
}
