//! `src/codex/opencode-acp-adapter.ts`: first-class OpenCode CLI adapter built
//! on `opencode acp` (ACP JSON-RPC 2.0 over stdio).
//!
//! Supports streaming text/thinking/tools/diffs/plan/compaction, dynamic model
//! & effort selection, interactive permissions and question cards
//! (`elicitation/create`), native mid-turn steering (`_session/steering`),
//! multimodal attachments, managed Search MCP, external session
//! listing/resuming, whole-session fork, and native side conversations.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use async_trait::async_trait;
use indexmap::IndexMap;
use tb_engine_api::*;
use tb_engine_kit::engine_session_restart::{EngineSessionRestarts, RestartProcess, observe_engine_process_exit};
use tb_engine_kit::engine_timeouts::{ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS, ENGINE_DEFAULT_TURN_TIMEOUT_MS};
use tb_engine_kit::opencode_config::{normalize_opencode_env, opencode_file_rules, read_config_text};
use tb_engine_kit::process_tree::{KillOptions, kill_process_tree};
use tb_engine_kit::task_input::bind_engine_task;
use tb_engine_kit::{Env, SpawnFn, spawn_engine_fn};
use tb_js::json::ValueExt;
use tb_js::string::{head16, trim};
use tb_js::timer::{Timer, set_interval};
use tb_js::{AbortController, JsError, Promise, Res, Value, json};
use tb_protocol::approval_mode::{ApprovalMode, resolve_approval_mode_for_engine};
use tb_state::session_usage::ClaudeSessionUsage;

use self::parse::{error_code, is_missing_session_error, resolve_default_opencode_mcp_servers};
use self::side::SideProcess;
use self::types::{Subagent, SubagentStatus, Worker};
use crate::opencode_title::OpenCodeTitleServer;

mod control;
mod goal_text;
mod live_goal;
pub(crate) mod parse;
mod permission;
mod shells;
mod side;
mod start;
mod subagents;
#[cfg(all(test, unix))]
mod tests;
mod title;
mod turn;
pub(crate) mod types;
mod updates;

pub use self::parse::{Permission, build_opencode_config_content, resolve_default_opencode_mcp_servers as resolve_default_open_code_mcp_servers};

const MAX_ACP_LINE_BYTES: usize = 64 * 1024 * 1024;
const MAX_STDERR_TAIL_CHARS: usize = 8_000;
const MAX_INSTRUCTIONS_CHARS: usize = 16_000;
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_TEXT_ATTACHMENT_BYTES: u64 = 1024 * 1024;
const DEFAULT_INITIALIZE_TIMEOUT_MS: u64 = 30_000;
const DEFAULT_CLOSE_TIMEOUT_MS: u64 = 3_000;
const DEFAULT_CANCEL_GRACE_MS: u64 = 10_000;
const DEFAULT_STEER_TIMEOUT_MS: u64 = 8_000;
const DEFAULT_WAKE_QUIET_MS: u64 = 2_000;
const COMMAND_POLL_MS: u64 = 200;
const DEFAULT_IDLE_WORKER_TTL_MS: u64 = 2 * 60 * 60_000;
const DEFAULT_IDLE_SWEEP_INTERVAL_MS: u64 = 60_000;
const MAX_NATIVE_COMMANDS: usize = 500;
const COMMANDS_COMPLETE_MS: i64 = 5_000;
const MAX_FINISHED_TOOLS_PER_WORKER: usize = 512;
const MAX_FINISHED_TOOLS_PER_SUBAGENT: usize = 256;
const MAX_SUBAGENTS_PER_WORKER: usize = 128;
const MAX_PENDING_SUBAGENT_TOOLS: usize = 128;
const STOPPED_BY_USER: &str = "Task was stopped by user";
/// Both sides name this in `initialize`; child sessions are then told of apart
/// from the parent's updates, with the start and end of their work, and also
/// between turns.
const CHILD_SESSION_UPDATES: &str = "opencode/child-session-updates";

pub const ACP_TIMEOUT: &str = "AcpTimeoutError";

/// `killProcessTree(pid, { graceMs })`
pub type KillProcessTreeFn = Rc<dyn Fn(Option<u32>, Option<u64>) -> Promise<()>>;

/// `None` means the original's default everywhere but in `child_env`, where it
/// is this process's own environment.
#[derive(Clone, Default)]
pub struct OpenCodeAcpAdapterOptions {
    pub child_env: Option<Env>,
    pub config_path: Option<String>,
    /// What each session had cost when it was last counted; in memory when absent.
    pub usage_state_path: Option<String>,
    pub workspace_path: String,
    /// `McpServer[]`
    pub mcp_servers: Option<Vec<Value>>,
    pub spawn_fn: Option<SpawnFn>,
    pub kill_process_tree_fn: Option<KillProcessTreeFn>,
    pub initialize_timeout_ms: Option<u64>,
    pub close_timeout_ms: Option<u64>,
    pub cancel_grace_ms: Option<u64>,
    pub steer_timeout_ms: Option<u64>,
    pub wake_quiet_ms: Option<u64>,
    pub idle_worker_ttl_ms: Option<u64>,
    pub idle_sweep_interval_ms: Option<u64>,
    /// `Some(None)`: no limit.
    pub turn_timeout_ms: Option<Option<u64>>,
    pub inactivity_timeout_ms: Option<Option<u64>>,
}

struct Inner {
    executable: String,
    child_env: Env,
    config_path: Option<String>,
    workspace_path: String,
    mcp_servers: Option<Vec<Value>>,
    /// OpenCode counts like Claude Code: one amount that only rises, for the
    /// whole session.
    session_usage: ClaudeSessionUsage,
    spawn_fn: SpawnFn,
    kill_process_tree_fn: KillProcessTreeFn,
    initialize_timeout_ms: u64,
    close_timeout_ms: u64,
    cancel_grace_ms: u64,
    steer_timeout_ms: u64,
    wake_quiet_ms: u64,
    idle_worker_ttl_ms: u64,
    turn_runtime_limit_ms: Option<u64>,
    inactivity_timeout_ms: Option<u64>,

    /// By the caller's session key and by the native session id.
    workers: RefCell<IndexMap<String, Rc<Worker>>>,
    pending_workers: RefCell<IndexMap<String, Promise<Rc<Worker>>>>,
    restarts: EngineSessionRestarts,
    side_processes: RefCell<Vec<Rc<SideProcess>>>,
    titles: RefCell<Vec<Rc<OpenCodeTitleServer>>>,
    opening_titles: RefCell<Vec<Promise<Rc<OpenCodeTitleServer>>>>,
    /// Ends title servers that are still starting when the adapter goes away.
    retiring: AbortController,
    cached_commands: RefCell<Vec<(String, String)>>,
    received_commands: Cell<bool>,
    sweep_timer: RefCell<Option<Timer>>,
    destroyed: Cell<bool>,
    destroy_promise: RefCell<Option<Promise<()>>>,
}

#[derive(Clone)]
pub struct OpenCodeAcpAdapter(Rc<Inner>);

/// The promise's result, or an error when it takes too long. The work behind
/// it goes on.
async fn with_timeout<T: Clone + 'static>(promise: Promise<T>, ms: u64, message: &str) -> Res<T> {
    tokio::time::timeout(Duration::from_millis(ms), promise).await.unwrap_or_else(|_| Err(JsError::class(&[ACP_TIMEOUT], message)))
}

/// `Promise.race([work, failed])`. Work that succeeded before the failure
/// counts; when both have failed, `failed` was first: whoever reports it does
/// so before the requests of the lost process are rejected.
async fn or_failed<T: Clone + 'static>(work: Promise<T>, failed: Promise<Value>) -> Res<T> {
    let settled = work.clone();
    let failure = tokio::select! {
        biased;
        result = settled => match result {
            Ok(value) => return Ok(value),
            Err(error) => error,
        },
        result = failed.clone() => match result {
            Err(error) => error,
            // Nobody ever resolves it.
            Ok(_) => return work.await,
        },
    };
    Err(match failed.peek() {
        Some(Err(first)) => first,
        _ => failure,
    })
}

/// A session that only exists in the App until OpenCode has given it an id.
fn is_logical_session(session_id: &str) -> bool {
    tb_state::logical_session::is_logical_session_id(session_id) || session_id.starts_with("tarobot-")
}

impl OpenCodeAcpAdapter {
    pub fn new(executable: impl Into<String>, options: OpenCodeAcpAdapterOptions) -> Self {
        let mut child_env = options.child_env.unwrap_or_else(Env::current);
        child_env.remove("TELEGRAM_BOT_TOKEN");
        let default_kill: KillProcessTreeFn = Rc::new(|pid, grace_ms| kill_process_tree(pid, KillOptions { grace_ms, ..KillOptions::default() }));
        let adapter = Self(Rc::new(Inner {
            executable: executable.into(),
            child_env,
            config_path: options.config_path,
            workspace_path: options.workspace_path,
            mcp_servers: options.mcp_servers,
            session_usage: ClaudeSessionUsage::new(options.usage_state_path.as_deref()),
            spawn_fn: options.spawn_fn.unwrap_or_else(spawn_engine_fn),
            kill_process_tree_fn: options.kill_process_tree_fn.unwrap_or(default_kill),
            initialize_timeout_ms: options.initialize_timeout_ms.unwrap_or(DEFAULT_INITIALIZE_TIMEOUT_MS),
            close_timeout_ms: options.close_timeout_ms.unwrap_or(DEFAULT_CLOSE_TIMEOUT_MS),
            cancel_grace_ms: options.cancel_grace_ms.unwrap_or(DEFAULT_CANCEL_GRACE_MS),
            steer_timeout_ms: options.steer_timeout_ms.unwrap_or(DEFAULT_STEER_TIMEOUT_MS),
            wake_quiet_ms: options.wake_quiet_ms.unwrap_or(DEFAULT_WAKE_QUIET_MS),
            idle_worker_ttl_ms: options.idle_worker_ttl_ms.unwrap_or(DEFAULT_IDLE_WORKER_TTL_MS),
            turn_runtime_limit_ms: options.turn_timeout_ms.unwrap_or(Some(ENGINE_DEFAULT_TURN_TIMEOUT_MS)),
            inactivity_timeout_ms: options.inactivity_timeout_ms.unwrap_or(Some(ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS)),
            workers: RefCell::default(),
            pending_workers: RefCell::default(),
            restarts: EngineSessionRestarts::new(),
            side_processes: RefCell::default(),
            titles: RefCell::default(),
            opening_titles: RefCell::default(),
            retiring: AbortController::new(),
            cached_commands: RefCell::default(),
            received_commands: Cell::new(false),
            sweep_timer: RefCell::default(),
            destroyed: Cell::new(false),
            destroy_promise: RefCell::default(),
        }));

        let sweep_interval = options.idle_sweep_interval_ms.unwrap_or(DEFAULT_IDLE_SWEEP_INTERVAL_MS);
        if sweep_interval > 0 {
            let owner = Rc::downgrade(&adapter.0);
            *adapter.0.sweep_timer.borrow_mut() = Some(set_interval(sweep_interval, move || {
                if let Some(inner) = owner.upgrade() {
                    tb_js::spawn(Self(inner).reap_idle_workers());
                }
            }));
        }
        adapter
    }

    fn worker(&self, session_id: &str) -> Option<Rc<Worker>> {
        self.0.workers.borrow().get(session_id).cloned()
    }

    /// `new Set(this.workers.values())`
    fn all_workers(&self) -> Vec<Rc<Worker>> {
        let mut seen = HashSet::new();
        self.0.workers.borrow().values().filter(|worker| seen.insert(Rc::as_ptr(worker))).cloned().collect()
    }

    /// `workspaceOverride?.trim() || this.workspacePath`
    fn workspace(&self, workspace_override: Option<&str>) -> String {
        workspace_override.map(trim).filter(|path| !path.is_empty()).unwrap_or(&self.0.workspace_path).to_owned()
    }

    fn can_steer(&self, session_id: &str) -> bool {
        let Some(worker) = self.worker(session_id) else { return false };
        if worker.removed.get() || worker.is_closing() || worker.session().is_none() {
            return false;
        }
        worker.initialized.borrow().pointer("/_meta/steering/supported") != Some(&Value::Bool(false))
    }

    fn kill(&self, pid: Option<u32>, grace_ms: Option<u64>) -> Promise<()> {
        (self.0.kill_process_tree_fn)(pid, grace_ms)
    }

    fn resolve_mcp_servers(&self, env: &Env) -> Vec<Value> {
        self.0.mcp_servers.clone().unwrap_or_else(|| resolve_default_opencode_mcp_servers(env))
    }

    fn build_spawn_env(&self, permission: Permission, workspace: &str, extra_env: &[(String, String)]) -> Env {
        let mut env = self.0.child_env.clone();
        for (name, value) in extra_env {
            env.set(name, value);
        }
        normalize_opencode_env(&mut env, tb_engine_kit::env::Platform::current());
        let files = opencode_file_rules(workspace, &env);
        let content = parse::checked_config_content(permission, env.get("OPENCODE_CONFIG_CONTENT"), files.rules, files.complete);
        env.set("OPENCODE_CONFIG_CONTENT", content);
        env
    }

    fn read_configured_approval_mode_sync(&self) -> ApprovalMode {
        let Some(config_path) = &self.0.config_path else { return resolve_approval_mode_for_engine("opencode", None, false) };
        let raw = read_config_text(config_path).ok().flatten();
        match raw.and_then(|raw| tb_js::json::parse(&raw).ok()) {
            Some(config) => resolve_approval_mode_for_engine("opencode", config.prop("approvalMode"), false),
            // Fail closed to normal mode if config cannot be read synchronously.
            None => ApprovalMode::Normal,
        }
    }

    fn task_snapshot(&self, session_id: &str) -> Vec<EngineTask> {
        let Some(worker) = self.worker(session_id).filter(|worker| !self.0.destroyed.get() && !worker.is_gone()) else { return Vec::new() };
        worker.prune_subagents();
        let (mut running, mut ended): (Vec<_>, Vec<_>) = worker.all_subagents().into_iter().partition(|sub| sub.state.borrow().running());
        running.sort_by_key(|sub| sub.state.borrow().started_at);
        ended.sort_by_key(|sub| {
            let state = sub.state.borrow();
            std::cmp::Reverse(state.finished_at.unwrap_or(state.updated_at))
        });
        let mut selected = running.split_off(running.len().saturating_sub(MAX_SUBAGENTS_PER_WORKER));
        let room = MAX_SUBAGENTS_PER_WORKER - selected.len();
        selected.extend(ended.into_iter().take(room));

        let task = |sub: &Rc<Subagent>| {
            let state = sub.state.borrow();
            let parent = selected.iter().find(|other| Some(&other.child_session_id) == sub.parent_subagent_id.as_ref());
            let label = if state.label.is_empty() { "Subagent" } else { &state.label };
            let progress = state.progress.as_deref().filter(|progress| !progress.is_empty());
            let task = EngineTask {
                id: sub.task_id.clone(),
                label: head16(label, 500).to_owned(),
                kind: "subagent".to_owned(),
                mode: if state.background { "background" } else { "foreground" }.to_owned(),
                status: TaskStatus::from_name(state.status.as_str()).unwrap_or(TaskStatus::Unknown),
                can_stop: state.running(),
                started_at: Some(state.started_at as f64),
                updated_at: state.updated_at as f64,
                progress: progress.map(|progress| head16(progress, 2000).to_owned()),
                parent_id: parent.map(|parent| parent.task_id.clone()),
                owner: Some(if state.owner_bound { "bound" } else { "unattributed" }.to_owned()),
                role: None,
                swarm_state: None,
                model: None,
                helper: None,
                task_kind: None,
                phase: None,
                type_name: None,
                group_key: None,
                inspectable: None,
            };
            bind_engine_task(task, state.source_input_id.as_deref())
        };
        let mut tasks = worker.shell_tasks();
        tasks.extend(selected.iter().map(task));
        tasks.truncate(MAX_SUBAGENTS_PER_WORKER);
        tasks
    }

    async fn stop_running_task(self, session_id: String, task_id: String, source_input_id: Option<String>) -> Res<TaskControlResult> {
        let result = |outcome, reason: Option<&str>| Ok(TaskControlResult { outcome, reason: reason.map(str::to_owned) });
        let worker = self.worker(&session_id).filter(|worker| !self.0.destroyed.get() && !worker.is_gone() && worker.session().is_some());
        let Some(worker) = worker else { return result(ControlOutcome::Rejected, Some("not_ready")) };
        if let Some(answer) = self.stop_shell(&worker, &task_id, source_input_id.as_deref()).await {
            return Ok(answer);
        }
        let sub = worker.subagent_by_task_id.borrow().get(&task_id).cloned();
        let stoppable = |sub: &Rc<Subagent>| {
            let state = sub.state.borrow();
            let same_input = source_input_id.as_ref().is_none_or(|id| id.is_empty() || state.source_input_id.as_ref() == Some(id));
            state.running() && !state.stopping && same_input
        };
        let Some(sub) = sub.filter(stoppable) else { return result(ControlOutcome::Rejected, Some("stale")) };
        sub.state.borrow_mut().stopping = true;
        let stopped = self.cancel_child_session(&worker, &sub).await;
        if stopped {
            sub.state.borrow_mut().user_stopped = true;
            let _ = worker.finish_subagent(&sub, SubagentStatus::Stopped).await;
        }
        sub.state.borrow_mut().stopping = false;
        if stopped { result(ControlOutcome::Accepted, None) } else { result(ControlOutcome::Unknown, Some("uncertain")) }
    }

    async fn cancel_child_session(&self, worker: &Rc<Worker>, sub: &Rc<Subagent>) -> bool {
        let params = json!({ "sessionId": sub.child_session_id });
        if worker.connection().notify("session/cancel", params.clone()).await.is_err() {
            return false;
        }
        if worker.session_capability("close") && !worker.is_gone() {
            let closed = worker.connection().request("session/close", params);
            if let Err(error) = with_timeout(closed, self.0.close_timeout_ms, "OpenCode ACP child session/close timed out").await {
                return error_code(&error) == Some(-32601) || is_missing_session_error(&error);
            }
        }
        true
    }
}

/// Public calls run to their end even if the caller stops waiting, as the
/// original's promises do: `Promise::start` owns the work.
#[async_trait(?Send)]
impl EngineAdapter for OpenCodeAcpAdapter {
    fn supports(&self, method: Method) -> bool {
        matches!(
            method,
            Method::SteerActiveTurn
                | Method::ListTasks
                | Method::StopTask
                | Method::ValidateExternalSession
                | Method::ListExternalSessions
                | Method::GetContextUsage
                | Method::GetHistoryState
                | Method::ForkHistory
                | Method::OpenSideSession
                | Method::OpenTitleSession
                | Method::RestartSession
        )
    }

    fn turn_runtime_limit_ms(&self) -> Option<Option<u64>> {
        Some(self.0.turn_runtime_limit_ms)
    }
    fn bridge_instruction_mode(&self) -> Option<InstructionMode> {
        Some(InstructionMode::GenericFileBlocks)
    }
    fn steers_in_flight_sends(&self) -> bool {
        true
    }
    fn reports_steer_outcome(&self) -> bool {
        true
    }
    fn supports_session_steering(&self, session_id: &str) -> Option<bool> {
        Some(self.can_steer(session_id))
    }
    fn can_interrupt_history_snapshot(&self) -> bool {
        true
    }

    fn has_pending_native_work(&self) -> bool {
        self.0.workers.borrow().values().any(|worker| !worker.removed.get() && worker.has_native_work())
    }

    async fn create_session(&self, chat_id: i64) -> Res<String> {
        Ok(format!("tarobot-{chat_id}-{}", head16(&tb_js::hash::uuid(), 8)))
    }

    async fn send_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        Promise::start(self.clone().run_user_message(session_id.to_owned(), input)).await
    }

    async fn steer_active_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        Promise::start(self.clone().steer(session_id.to_owned(), input)).await
    }

    fn advertised_commands(&self) -> Option<Vec<(String, String)>> {
        Some(self.0.cached_commands.borrow().clone())
    }
    fn has_received_advertised_commands(&self) -> Option<bool> {
        Some(self.0.received_commands.get())
    }

    async fn list_tasks(&self, session_id: &str) -> Res<TaskSnapshot> {
        Ok(TaskSnapshot {
            supported: true,
            tasks: self.task_snapshot(session_id),
            foreground_stop_scope: Some("foreground".to_owned()),
            ..TaskSnapshot::default()
        })
    }

    async fn stop_task(&self, session_id: &str, task_id: &str, source_input_id: Option<&str>) -> Res<TaskControlResult> {
        let work = self.clone().stop_running_task(session_id.to_owned(), task_id.to_owned(), source_input_id.map(str::to_owned));
        Promise::start(work).await
    }

    async fn validate_external_session(&self, session_id: &str, workspace_override: Option<&str>) -> Res<Option<ExternalSession>> {
        let workspace = self.workspace(workspace_override);
        for cwd in [Some(workspace.as_str()), None] {
            let sessions = self.list_external_sessions(cwd, Some(100)).await?;
            if let Some(found) = sessions.into_iter().find(|session| session.session_id == session_id) {
                return Ok(Some(found));
            }
        }
        Err(JsError::new(format!("OpenCode session \"{session_id}\" was not found")))
    }

    async fn list_external_sessions(&self, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        Promise::start(self.clone().read_session_list(cwd.map(str::to_owned), limit)).await
    }

    async fn get_context_usage(&self, session_id: &str, _workspace_override: Option<&str>, _passive: bool) -> Res<Option<ContextUsage>> {
        let usage = self.worker(session_id).filter(|worker| !worker.removed.get()).and_then(|worker| worker.context_usage.get());
        Ok(usage.map(|(used, size)| ContextUsage { pressure_tokens: Some(used), context_window: Some(size), ..ContextUsage::default() }))
    }

    async fn get_history_state(&self, session_id: &str, input: HistoryStateInput) -> Res<HistoryState> {
        Promise::start(self.clone().read_history_state(session_id.to_owned(), input)).await
    }

    async fn fork_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        Promise::start(self.clone().fork_session(session_id.to_owned(), input)).await
    }

    fn side_capability(&self, _workspace_override: Option<&str>, inherit_tools: bool) -> SideCapability {
        let inherits_tools = inherit_tools && self.read_configured_approval_mode_sync() == ApprovalMode::Bypass;
        SideCapability {
            native_context: true,
            concurrent: true,
            read_only: if inherits_tools { SideReadOnly::Advisory } else { SideReadOnly::Enforced },
            inherits_tools,
            delivery: false,
            residue: SideResidue::DeletedOnClose,
            sees_in_progress_turn: false,
            attachments: Some(SideAttachments { images: true, any_file: true, paths: true }),
        }
    }

    async fn open_side_session(&self, input: OpenSideInput) -> Res<Rc<dyn SideSession>> {
        let side: Rc<SideProcess> = Promise::start(self.clone().open_side(input)).await?;
        Ok(Rc::new(side::OpenCodeSideSession::new(side)))
    }

    fn title_capability(&self) -> bool {
        true
    }

    /// A title is one text generation in a server of its own; the
    /// conversation's process and session are not used.
    async fn open_title_session(&self, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        Promise::start(self.clone().open_title(input)).await
    }

    async fn restart_session(&self, session_id: &str, options: RestartOptions) -> Res<RestartOutcome> {
        let process = self.worker(session_id).filter(|worker| !worker.removed.get()).map(|worker| {
            let adapter = self.clone();
            RestartProcess {
                exited: observe_engine_process_exit(&worker.child),
                stop: Rc::new(move || {
                    let (adapter, worker) = (adapter.clone(), worker.clone());
                    Box::pin(async move {
                        if worker.exited.get() {
                            return Ok(());
                        }
                        if worker.removed.get() {
                            adapter.kill(worker.child.pid(), Some(1_000));
                            return Ok(());
                        }
                        adapter.close_worker(&worker, Some(JsError::new("Session restarted")), Some(1_000)).await
                    })
                }),
            }
        });
        let before_stop = options.before_stop.map(|step| -> tb_engine_kit::engine_session_restart::Step {
            Box::new(move || {
                Box::pin(async move {
                    // The answer is of no interest here: the original waits for the step only.
                    step().await.map(drop)
                })
            })
        });
        self.0.restarts.close(session_id, process, before_stop).await
    }

    fn release_session(&self, session_id: &str) {
        let Some(worker) = self.worker(session_id) else { return };
        worker.released.set(true);
        if !worker.is_starting() && !worker.has_native_work() {
            self.close_worker(&worker, None, None);
        }
    }

    fn session_restart_pending(&self, session_id: &str) -> Option<Promise<()>> {
        self.0.restarts.exiting(session_id)
    }

    async fn destroy(&self) -> Res {
        let known = self.0.destroy_promise.borrow().clone();
        if let Some(destroying) = known {
            return destroying.await;
        }
        self.0.destroyed.set(true);
        self.0.retiring.abort();
        let destroying = Promise::start(self.clone().destroy_internal());
        *self.0.destroy_promise.borrow_mut() = Some(destroying.clone());
        destroying.await
    }
}
