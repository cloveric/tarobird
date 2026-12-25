//! `kimi acp`: one process per live native session, its turns and the work
//! Kimi does on its own beside them.
mod continuations;
mod history;
mod hooks;
mod parse;
mod permissions;
mod questions;
mod side;
mod tasks;
mod terminals;
#[cfg(test)]
#[cfg_attr(windows, allow(dead_code, unused_imports, reason = "some need a Unix process"))]
mod tests;
mod title;
mod tools;
mod turn;
mod types;
mod updates;
mod wire;
mod worker;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use async_trait::async_trait;
use tb_engine_api::errors::turn_cancelled;
use tb_engine_api::{
    AdapterResponse, Engine, EngineAdapter, EngineTask, ExternalSession, HistoryChange, HistoryRejection, HistoryResult, HistoryState, HistoryStateInput,
    InstructionMode, Method, OpenSideInput, OpenTitleInput, QuotaOptions, QuotaResult, RestartOptions, RestartOutcome, SideAttachments, SideCapability,
    SideReadOnly, SideResidue, SideSession, TaskSnapshot, UserMessageInput,
};
use tb_engine_kit::acp_connection::{AcpConnection, StreamOptions};
use tb_engine_kit::acp_history_replay::AcpHistoryReplay;
use tb_engine_kit::adapter_account_quota::{AdapterQuotaCache, AdapterQuotaScope, QuotaCacheOptions};
use tb_engine_kit::child::{SpawnFn, Stdio};
use tb_engine_kit::engine_process::spawn_engine_fn;
use tb_engine_kit::engine_session_restart::{EngineSessionRestarts, RestartProcess, Step, observe_engine_process_exit};
use tb_engine_kit::engine_timeouts::{ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS, ENGINE_DEFAULT_TURN_TIMEOUT_MS};
use tb_engine_kit::env::Env;
use tb_engine_kit::kimi_account_quota::{KimiQuotaRead, cancel_owned_kimi_quota_reads, read_owned_kimi_quota};
use tb_engine_kit::process_tree::{KillOptions, kill_process_tree};
use tb_js::promise::LocalFuture;
use tb_js::string::head16;
use tb_js::timer::set_interval;
use tb_js::{AbortController, JsError, Promise, Res, Value, path, warn};

use self::types::{Field, Table, TimerSlot, Worker};
pub use self::wire::TaskOwnership;
pub use self::worker::resolve_default_kimi_mcp_servers;
use crate::kimi_history::kimi_history_error;
use crate::kimi_hook_relay::{KimiHookRelayRuntime, OnKimiHookEvent, start_kimi_hook_relay};
use crate::kimi_title::KimiTitleHome;
use crate::kimi_workspace::sync_kimi_workspace_instructions;

const KIMI_ACP_TURN_TIMEOUT_MS: u64 = ENGINE_DEFAULT_TURN_TIMEOUT_MS;
const KIMI_ACP_INACTIVITY_TIMEOUT_MS: u64 = ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS;
const KIMI_ACP_INITIALIZE_TIMEOUT_MS: u64 = 30_000;
const KIMI_ACP_CANCEL_GRACE_MS: u64 = 5_000;
const DEFAULT_IDLE_WORKER_TTL_MS: i64 = 2 * 60 * 60_000;
const DEFAULT_IDLE_SWEEP_INTERVAL_MS: u64 = 60_000;
const MAX_ACP_LINE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ERROR_LINE_PREVIEW_CHARS: usize = 240;
const MAX_STDERR_TAIL_CHARS: usize = 20_000;
const MAX_INSTRUCTIONS_CHARS: usize = 100_000;
const MAX_LISTED_SESSIONS: usize = 200;
const DEFAULT_BACKGROUND_TASK_MAX_AGE_MS: i64 = 6 * 60 * 60_000;
const DEFAULT_BACKGROUND_TASK_TOMBSTONE_TTL_MS: i64 = 6 * 60 * 60_000;
const MAX_BACKGROUND_TASK_OUTPUT_BYTES: u64 = 64 * 1024;
const MAX_KIMI_WIRE_TAIL_BYTES: u64 = 256 * 1024;
const KIMI_PLAN_RETRY_DELAYS_MS: [u64; 6] = [0, 50, 150, 300, 500, 1_000];
const DEFAULT_ACP_TERMINAL_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_ACP_TERMINAL_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
const SUBAGENT_NOTIFICATION_GRACE_MS: u64 = 250;
const DEFAULT_BACKGROUND_CONTINUATION_GRACE_MS: u64 = 10_000;
const DEFAULT_HOOK_TERMINAL_GRACE_MS: u64 = 250;
const HOOK_RELAY_DRAIN_TIMEOUT_MS: u64 = 5_000;
const SESSION_UPDATE_HOOK_DRAIN_TIMEOUT_MS: u64 = 2_000;
const PENDING_HOOK_TERMINAL_TTL_MS: i64 = 5_000;
// A Kimi-owned turn normally ends with its own Stop/StopFailure/Interrupt hook
// or, when Kimi has more input waiting, with the next TurnStarted. This bound
// only covers lost hooks; a prompt sent after it is still caught as queued.
const DEFAULT_TASK_TURN_HOLD_SAFETY_MS: i64 = KIMI_ACP_TURN_TIMEOUT_MS as i64;
const DEFAULT_QUEUED_PROMPT_RECEIPT_GRACE_MS: u64 = 3_000;
const QUEUED_REPLY_WIRE_READ_ATTEMPTS: u32 = 20;
const QUEUED_REPLY_WIRE_READ_INTERVAL_MS: u64 = 100;
const KIMI_VERSION_PROBE_TIMEOUT_MS: u64 = 5_000;
const KIMI_NATIVE_AUTONOMOUS_ORIGINS: [&str; 3] = ["cron_job", "cron_missed", "system_trigger"];
const KIMI_FOREGROUND_WIRE_RECHECK_MS: i64 = 30;
const MAX_KIMI_FOREGROUND_UPDATES: usize = 2048;
const MAX_KIMI_FOREGROUND_UPDATE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ACP_ERROR_DETAILS_CHARS: usize = 2_000;
const STOPPED_BY_USER: &str = "Task was stopped by user";
/// `["ignore", "pipe", "pipe"]`
const NO_INPUT: [Stdio; 3] = [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe];
const PIPES: [Stdio; 3] = [Stdio::Pipe, Stdio::Pipe, Stdio::Pipe];

/// Ends the process and everything it started; settles when it has done so.
pub type KillProcessTree = Rc<dyn Fn(Option<u32>) -> Promise<()>>;
/// `(workspace, instructions)`; answers with the text that is now in the file.
pub type SyncWorkspaceInstructions = Rc<dyn Fn(String, Option<String>) -> LocalFuture<'static, Res<String>>>;
/// `(engine home, receiver)`
pub type StartKimiHookRelay = Rc<dyn Fn(String, OnKimiHookEvent) -> LocalFuture<'static, Res<Rc<dyn KimiHookRelayRuntime>>>>;
/// `(engine home, session, task)`
pub type ReadTaskOutput = Rc<dyn Fn(Option<String>, Option<String>, String) -> LocalFuture<'static, Res<Option<String>>>>;
/// `(engine home, session, task)`
pub type ReadTaskOwnership = Rc<dyn Fn(Option<String>, Option<String>, String) -> LocalFuture<'static, Res<Option<TaskOwnership>>>>;
/// `(engine home, session, task, turn)`
pub type ReadTaskReviewText = Rc<dyn Fn(Option<String>, String, String, String) -> LocalFuture<'static, Res<Option<String>>>>;
/// `(engine home, session, candidate tasks)`
pub type ResolveTaskOrigin = Rc<dyn Fn(Option<String>, String, Vec<String>) -> LocalFuture<'static, Res<Option<String>>>>;

/// Everything left out has the default of the running service.
#[derive(Clone, Default)]
pub struct KimiAcpAdapterOptions {
    pub child_env: Option<Env>,
    pub spawn: Option<SpawnFn>,
    pub workspace_path: Option<String>,
    pub instructions_path: Option<String>,
    pub config_path: Option<String>,
    pub engine_home_path: Option<String>,
    /// `Some(None)`: no limit.
    pub turn_timeout_ms: Option<Option<u64>>,
    /// `Some(None)`: no limit.
    pub inactivity_timeout_ms: Option<Option<u64>>,
    pub initialize_timeout_ms: Option<u64>,
    pub cancel_grace_ms: Option<u64>,
    pub idle_worker_ttl_ms: Option<i64>,
    pub idle_sweep_interval_ms: Option<u64>,
    pub background_task_max_age_ms: Option<i64>,
    pub background_continuation_grace_ms: Option<u64>,
    pub hook_terminal_grace_ms: Option<u64>,
    pub task_turn_hold_safety_ms: Option<i64>,
    pub queued_prompt_receipt_grace_ms: Option<u64>,
    pub kill_process_tree: Option<KillProcessTree>,
    /// `McpServer[]`
    pub mcp_servers: Option<Vec<Value>>,
    pub sync_workspace_instructions: Option<SyncWorkspaceInstructions>,
    pub hook_relay_enabled: Option<bool>,
    pub start_hook_relay: Option<StartKimiHookRelay>,
    pub read_background_task_output: Option<ReadTaskOutput>,
    pub read_background_task_ownership: Option<ReadTaskOwnership>,
    pub resolve_task_origin: Option<ResolveTaskOrigin>,
    pub read_task_review_text: Option<ReadTaskReviewText>,
}

/// A running history helper process: how to stop it, and its real end.
struct HistoryControl {
    stop: Rc<dyn Fn()>,
    finished: Promise<()>,
}

struct Adapter {
    kimi_executable: String,
    child_env: Env,
    spawn_kimi: SpawnFn,
    workspace_path: String,
    instructions_path: Option<String>,
    config_path: Option<String>,
    engine_home_path: Option<String>,
    turn_timeout_ms: Option<u64>,
    inactivity_timeout_ms: Option<u64>,
    initialize_timeout_ms: u64,
    cancel_grace_ms: u64,
    idle_worker_ttl_ms: i64,
    background_task_max_age_ms: i64,
    background_continuation_grace_ms: u64,
    hook_terminal_grace_ms: u64,
    task_turn_hold_safety_ms: i64,
    queued_prompt_receipt_grace_ms: u64,
    kill_process_tree: KillProcessTree,
    mcp_servers: Vec<Value>,
    sync_workspace_instructions: SyncWorkspaceInstructions,
    hook_relay_enabled: bool,
    hook_relay_version_probe_required: bool,
    start_hook_relay: StartKimiHookRelay,
    read_background_task_output: ReadTaskOutput,
    read_background_task_ownership: ReadTaskOwnership,
    resolve_task_origin: ResolveTaskOrigin,
    read_task_review_text: ReadTaskReviewText,
    session_restarts: EngineSessionRestarts,
    workers: Table<Rc<Worker>>,
    pending_workers: Table<Promise<Rc<Worker>>>,
    idle_sweep_timer: TimerSlot,
    hook_relay: Field<Option<Promise<Option<Rc<dyn KimiHookRelayRuntime>>>>>,
    hook_relay_runtime: Field<Option<Rc<dyn KimiHookRelayRuntime>>>,
    hook_relay_compatibility: Field<Option<Promise<bool>>>,
    destroying: Field<Option<Promise<()>>>,
    next_turn_id: Cell<i64>,
    destroyed: Cell<bool>,
    /// Open side forks; destroying the adapter deletes them too.
    side_sessions: RefCell<Vec<Rc<side::Side>>>,
    /// Title homes, from before they are made; destroying the adapter deletes them too.
    titles: Table<Promise<KimiTitleHome>>,
    /// Whether this Kimi can write titles, once it was asked.
    title_version: Field<Option<Promise<bool>>>,
    history_sessions: RefCell<HashSet<String>>,
    history_read_drains: Table<Promise<()>>,
    history_lifetime: AbortController,
    history_workers: RefCell<Vec<Rc<Worker>>>,
    history_readers: RefCell<Vec<(AcpConnection, Rc<RefCell<AcpHistoryReplay>>)>>,
    history_controls: RefCell<Vec<Rc<HistoryControl>>>,
    quota_cache: Rc<AdapterQuotaCache>,
}

/// `withTimeout(promise, timeoutMs, message)`; the work ends with the wait.
async fn with_timeout<T>(ms: u64, message: impl Into<String>, work: impl Future<Output = Res<T>>) -> Res<T> {
    tokio::time::timeout(Duration::from_millis(ms), work).await.unwrap_or_else(|_| Err(JsError::new(message)))
}

/// `promise.catch((error) => console.error(error.message))`
fn log_failure<T>(result: Res<T>) {
    if let Err(error) = result {
        warn!("{}", error.message());
    }
}

/// How the output of every `kimi acp` is read. `on_activity` hears each chunk
/// read and each message written.
fn kimi_stream(on_activity: impl Fn() + 'static) -> StreamOptions {
    StreamOptions {
        max_frame_bytes: MAX_ACP_LINE_BYTES,
        overflow_message: "Kimi ACP structured output exceeded maximum buffer size".to_owned(),
        invalid_json_message: Box::new(|line| format!("Kimi ACP emitted invalid JSON: {}", head16(line, MAX_ERROR_LINE_PREVIEW_CHARS))),
        on_activity: Rc::new(on_activity),
        on_failure: None,
    }
}

impl Adapter {
    fn new(executable: &str, options: KimiAcpAdapterOptions) -> Rc<Self> {
        let child_env = options.child_env.unwrap_or_else(|| Env::for_engine(options.engine_home_path.as_deref().map(|home| ("KIMI_CODE_HOME", home))));
        let workspace_path = path::resolve(&[options.workspace_path.as_deref().unwrap_or_default()]);
        let user_home = child_env.get("HOME").or_else(|| child_env.get("USERPROFILE")).filter(|home| !home.is_empty());
        let engine_home_path = options
            .engine_home_path
            .or_else(|| child_env.get("KIMI_CODE_HOME").map(str::to_owned))
            .or_else(|| user_home.map(|home| path::join(&[home, ".kimi-code"])));
        let quota_cache = AdapterQuotaCache::new(
            Engine::Kimi,
            executable,
            child_env.clone(),
            QuotaCacheOptions { cwd: Some(workspace_path.clone()), config_path: options.config_path.clone(), ..QuotaCacheOptions::default() },
        );
        let idle_worker_ttl_ms = options.idle_worker_ttl_ms.unwrap_or(DEFAULT_IDLE_WORKER_TTL_MS);
        let adapter = Rc::new(Self {
            kimi_executable: executable.to_owned(),
            // Unit/fake spawners stay hermetic unless a test explicitly opts in. Real
            // service adapters enable the Kimi 0.32+ hook relay by default.
            hook_relay_enabled: options.hook_relay_enabled.unwrap_or(options.spawn.is_none()),
            hook_relay_version_probe_required: options.hook_relay_enabled.is_none(),
            spawn_kimi: options.spawn.unwrap_or_else(spawn_engine_fn),
            workspace_path,
            instructions_path: options.instructions_path,
            config_path: options.config_path,
            engine_home_path,
            turn_timeout_ms: options.turn_timeout_ms.unwrap_or(Some(KIMI_ACP_TURN_TIMEOUT_MS)),
            inactivity_timeout_ms: options.inactivity_timeout_ms.unwrap_or(Some(KIMI_ACP_INACTIVITY_TIMEOUT_MS)),
            initialize_timeout_ms: options.initialize_timeout_ms.unwrap_or(KIMI_ACP_INITIALIZE_TIMEOUT_MS),
            cancel_grace_ms: options.cancel_grace_ms.unwrap_or(KIMI_ACP_CANCEL_GRACE_MS),
            idle_worker_ttl_ms,
            background_task_max_age_ms: options.background_task_max_age_ms.unwrap_or(DEFAULT_BACKGROUND_TASK_MAX_AGE_MS),
            background_continuation_grace_ms: options.background_continuation_grace_ms.unwrap_or(DEFAULT_BACKGROUND_CONTINUATION_GRACE_MS),
            hook_terminal_grace_ms: options.hook_terminal_grace_ms.unwrap_or(DEFAULT_HOOK_TERMINAL_GRACE_MS),
            task_turn_hold_safety_ms: options.task_turn_hold_safety_ms.unwrap_or(DEFAULT_TASK_TURN_HOLD_SAFETY_MS),
            queued_prompt_receipt_grace_ms: options.queued_prompt_receipt_grace_ms.unwrap_or(DEFAULT_QUEUED_PROMPT_RECEIPT_GRACE_MS),
            kill_process_tree: options.kill_process_tree.unwrap_or_else(|| Rc::new(|pid| kill_process_tree(pid, KillOptions::default()))),
            mcp_servers: options.mcp_servers.unwrap_or_else(|| resolve_default_kimi_mcp_servers(&child_env)),
            sync_workspace_instructions: options.sync_workspace_instructions.unwrap_or_else(|| {
                Rc::new(|workspace, instructions| Box::pin(async move { sync_kimi_workspace_instructions(&workspace, instructions.as_deref()).await }))
            }),
            start_hook_relay: options
                .start_hook_relay
                .unwrap_or_else(|| Rc::new(|home, receiver| Box::pin(async move { start_kimi_hook_relay(&home, receiver).await }))),
            read_background_task_output: options.read_background_task_output.unwrap_or_else(|| {
                Rc::new(|home, session, task| {
                    Box::pin(async move { Ok(wire::read_kimi_background_task_output(home.as_deref(), session.as_deref(), &task).await) })
                })
            }),
            read_background_task_ownership: options.read_background_task_ownership.unwrap_or_else(|| {
                Rc::new(|home, session, task| {
                    Box::pin(async move { Ok(wire::read_kimi_background_task_ownership(home.as_deref(), session.as_deref(), &task).await) })
                })
            }),
            resolve_task_origin: options.resolve_task_origin.unwrap_or_else(|| {
                Rc::new(|home, session, tasks| Box::pin(async move { Ok(wire::resolve_kimi_task_origin_from_wire(home.as_deref(), &session, &tasks).await) }))
            }),
            read_task_review_text: options.read_task_review_text.unwrap_or_else(|| {
                Rc::new(|home, session, task, turn| {
                    Box::pin(async move { Ok(wire::read_kimi_task_review_text_from_wire(home.as_deref(), &session, &task, &turn).await) })
                })
            }),
            session_restarts: EngineSessionRestarts::new(),
            workers: Table::default(),
            pending_workers: Table::default(),
            idle_sweep_timer: TimerSlot::default(),
            hook_relay: Field::default(),
            hook_relay_runtime: Field::default(),
            hook_relay_compatibility: Field::default(),
            destroying: Field::default(),
            next_turn_id: Cell::new(1),
            destroyed: Cell::new(false),
            side_sessions: RefCell::default(),
            titles: Table::default(),
            title_version: Field::default(),
            history_sessions: RefCell::default(),
            history_read_drains: Table::default(),
            history_lifetime: AbortController::new(),
            history_workers: RefCell::default(),
            history_readers: RefCell::default(),
            history_controls: RefCell::default(),
            quota_cache: Rc::new(quota_cache),
            child_env,
        });

        let sweep_interval_ms = options.idle_sweep_interval_ms.unwrap_or(DEFAULT_IDLE_SWEEP_INTERVAL_MS);
        if idle_worker_ttl_ms > 0 && sweep_interval_ms > 0 {
            let swept = Rc::downgrade(&adapter);
            adapter.idle_sweep_timer.set(set_interval(sweep_interval_ms, move || {
                if let Some(adapter) = swept.upgrade() {
                    adapter.reap_idle_workers();
                }
            }));
        }
        adapter
    }

    /// `void this.killProcessTreeFn(pid)`
    fn kill(&self, pid: Option<u32>) {
        drop((self.kill_process_tree)(pid));
    }

    fn session_restart_pending(&self, session_id: &str) -> Option<Promise<()>> {
        self.session_restarts.exiting(session_id)
    }

    async fn restart_session(self: &Rc<Self>, session_id: &str, options: RestartOptions) -> Res<RestartOutcome> {
        if self.session_restart_pending(session_id).is_some() {
            return self.session_restarts.close(session_id, None, None).await;
        }
        let worker = self.workers.get(session_id);
        if self.history_sessions.borrow().contains(session_id) || worker.is_none() && self.pending_workers.has(session_id) {
            return Ok(RestartOutcome::Busy);
        }
        let before_stop = options.before_stop.map(|before_stop| -> Step { Box::new(move || Box::pin(async move { before_stop().await.map(drop) })) });
        let Some(worker) = worker else { return self.session_restarts.close(session_id, None, before_stop).await };
        // New work may have arrived while the owner was confirming earlier tasks.
        let hook_pending = self.hook_relay_runtime.get().and_then(|relay| relay.pending_for_session(session_id));
        if worker.pending_session_updates.get() > 0 || hook_pending.is_some() {
            return Ok(RestartOutcome::Busy);
        }
        let confirmed = |task: &EngineTask| options.confirmed_task_ids.as_ref().is_some_and(|confirmed| confirmed.contains(&task.id));
        if self.restart_impact(&worker).iter().any(|task| !confirmed(task)) {
            return Ok(RestartOutcome::Busy);
        }
        let exited = observe_engine_process_exit(&worker.child);
        let adapter = self.clone();
        let stop = Rc::new(move || -> LocalFuture<'static, Res> {
            if !worker.removed.get() {
                adapter.fail_worker(&worker, turn_cancelled(STOPPED_BY_USER));
                adapter.remove_worker(&worker);
            }
            Box::pin((adapter.kill_process_tree)(worker.child.pid()))
        });
        self.session_restarts.close(session_id, Some(RestartProcess { exited, stop }), before_stop).await
    }

    fn capture_quota_scope(&self) -> AdapterQuotaScope {
        self.quota_cache.capture("process")
    }

    async fn get_account_quota(self: &Rc<Self>, options: QuotaOptions) -> Res<QuotaResult> {
        let scope = self.capture_quota_scope();
        if self.destroyed.get() || self.destroying.is_some() {
            return Ok(self.quota_cache.failure(&scope, "cancelled"));
        }
        if let Some(cached) = self.quota_cache.response(&scope, &options) {
            return Ok(cached);
        }
        let cache = self.quota_cache.clone();
        read_owned_kimi_quota(KimiQuotaRead {
            executable: self.kimi_executable.clone(),
            cwd: self.workspace_path.clone(),
            env: self.child_env.clone(),
            spawn: self.spawn_kimi.clone(),
            cache: self.quota_cache.clone(),
            scope,
            options,
            capture_scope: Rc::new(move || cache.capture("process")),
        })
        .await
    }

    fn destroy(self: &Rc<Self>) -> Promise<()> {
        if let Some(running) = self.destroying.get() {
            return running;
        }
        self.destroyed.set(true);
        self.history_lifetime.abort_with(JsError::new("Adapter destroyed"));
        let adapter = self.clone();
        let running = Promise::start(async move { adapter.destroy_internal().await });
        self.destroying.set(Some(running.clone()));
        running
    }

    async fn destroy_internal(self: &Rc<Self>) -> Res {
        let _ = cancel_owned_kimi_quota_reads(&self.quota_cache).await;
        self.quota_cache.invalidate();
        let controls = self.history_controls.borrow().clone();
        for control in &controls {
            (control.stop)();
        }
        let mut control_rejected = false;
        for control in &controls {
            control_rejected |= control.finished.clone().await.is_err();
        }
        self.idle_sweep_timer.clear();
        self.end_titles().await;
        let sides = self.side_sessions.borrow().clone();
        let disposals: Vec<_> = sides.iter().map(side::Side::dispose).collect();
        for disposal in disposals {
            let _ = disposal.await;
        }
        let starting = self.hook_relay.get();
        let mut relay = self.hook_relay_runtime.take();
        if let (None, Some(starting)) = (&relay, starting) {
            // Startup installs the relay plugin before publishing the runtime. Wait
            // for that work so destroy cannot return while files are still changing
            // or let create_worker continue after shutdown.
            relay = starting.await.ok().flatten();
        }
        if let Some(relay) = relay {
            let _ = relay.close().await;
        }
        let mut seen: Vec<Rc<Worker>> = Vec::new();
        while let Some(worker) = self.workers.values().into_iter().find(|worker| !seen.iter().any(|known| Rc::ptr_eq(known, worker))) {
            seen.push(worker.clone());
            let stopped = JsError::new("Adapter destroyed");
            if let Some(pending) = worker.pending_turn.get() {
                pending.stop_error.set(Some(stopped.clone()));
                pending.reject_failure(stopped.clone());
                self.finish_pending_turn(&worker, &pending);
            }
            worker.reject_failure(stopped);
            for delivery in self.fail_background_tasks(&worker) {
                let _ = delivery.await;
            }
            self.kill(worker.child.pid());
            self.remove_worker(&worker);
        }
        self.workers.clear();
        self.pending_workers.clear();
        if control_rejected {
            return Err(kimi_history_error(HistoryRejection::NotReady));
        }
        Ok(())
    }
}

/// The Kimi engine of one Bot.
pub struct KimiAcpAdapter(Rc<Adapter>);

impl KimiAcpAdapter {
    /// `executable` is the path or name of the Kimi CLI. Needs the event loop.
    pub fn new(executable: &str, options: KimiAcpAdapterOptions) -> Self {
        Self(Adapter::new(executable, options))
    }

    /// Writes the instructions of the Bot's own workspace now, not only with
    /// the next turn.
    pub async fn sync_default_workspace_instructions(&self, bridge_instructions: Option<&str>) -> Res {
        self.0.sync_default_workspace_instructions(bridge_instructions).await
    }

    /// Runs `work` to its end even when the caller stops waiting, as a started
    /// async method of the original does.
    async fn run<T: Clone + 'static, F>(&self, work: impl FnOnce(Rc<Adapter>) -> F) -> Res<T>
    where
        F: Future<Output = Res<T>> + 'static,
    {
        Promise::start(work(self.0.clone())).await
    }
}

#[async_trait(?Send)]
impl EngineAdapter for KimiAcpAdapter {
    fn supports(&self, method: Method) -> bool {
        matches!(
            method,
            Method::GetAccountQuota
                | Method::ListTasks
                | Method::ValidateExternalSession
                | Method::ListExternalSessions
                | Method::GetHistoryState
                | Method::ForkHistory
                | Method::OpenSideSession
                | Method::OpenTitleSession
                | Method::RestartSession
                | Method::ListRestartTasks
        )
    }

    fn bridge_instruction_mode(&self) -> Option<InstructionMode> {
        Some(InstructionMode::GenericFileBlocks)
    }

    fn is_session_input_blocked(&self, session_id: &str) -> bool {
        let worker = self.0.workers.get(session_id).filter(|worker| !worker.removed.get());
        worker.is_some_and(|worker| self.0.background_continuation_turn_busy(&worker))
    }

    fn has_pending_native_work(&self) -> bool {
        !self.0.history_sessions.borrow().is_empty() || !self.0.history_controls.borrow().is_empty()
    }

    async fn create_session(&self, chat_id: i64) -> Res<String> {
        Ok(format!("tarobot-{chat_id}"))
    }

    async fn send_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        let session_id = session_id.to_owned();
        self.run(|adapter| async move { adapter.send_user_message(&session_id, Rc::new(input)).await }).await
    }

    async fn get_account_quota(&self, options: QuotaOptions) -> Res<QuotaResult> {
        self.run(|adapter| async move { adapter.get_account_quota(options).await }).await
    }

    async fn list_tasks(&self, session_id: &str) -> Res<TaskSnapshot> {
        Ok(self.0.list_tasks(session_id))
    }

    async fn validate_external_session(&self, session_id: &str, workspace_override: Option<&str>) -> Res<Option<ExternalSession>> {
        let (session_id, workspace) = (session_id.to_owned(), workspace_override.map(str::to_owned));
        self.run(|adapter| async move { adapter.validate_external_session(session_id, workspace).await.map(Some) }).await
    }

    async fn list_external_sessions(&self, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        let cwd = cwd.map(str::to_owned);
        self.run(|adapter| async move { adapter.list_external_sessions(cwd, limit).await }).await
    }

    async fn get_history_state(&self, session_id: &str, input: HistoryStateInput) -> Res<HistoryState> {
        let session_id = session_id.to_owned();
        self.run(|adapter| async move { Ok(adapter.get_history_state(&session_id, input).await) }).await
    }

    async fn fork_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        let session_id = session_id.to_owned();
        self.run(|adapter| async move { Ok(adapter.fork_history(&session_id, input).await) }).await
    }

    fn side_capability(&self, _workspace_override: Option<&str>, _inherit_tools: bool) -> SideCapability {
        // Images and text use ACP image/embedded-resource blocks when the runtime
        // advertises them. The fork refuses shell permission, so binary documents
        // cannot be decoded (verified with Kimi 2.3.0); ReadFile can still open text.
        SideCapability {
            native_context: true,
            concurrent: false,
            read_only: SideReadOnly::Enforced,
            inherits_tools: false,
            delivery: false,
            residue: SideResidue::DeletedOnClose,
            sees_in_progress_turn: false,
            attachments: Some(SideAttachments { images: true, any_file: false, paths: true }),
        }
    }

    async fn open_side_session(&self, input: OpenSideInput) -> Res<Rc<dyn SideSession>> {
        self.run(|adapter| async move { side::open_side_session(&adapter, input).await }).await
    }

    fn title_capability(&self) -> bool {
        true
    }

    async fn open_title_session(&self, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        self.run(|adapter| async move { title::open_title_session(&adapter, input).await }).await
    }

    async fn restart_session(&self, session_id: &str, options: RestartOptions) -> Res<RestartOutcome> {
        let session_id = session_id.to_owned();
        self.run(|adapter| async move { adapter.restart_session(&session_id, options).await }).await
    }

    fn session_restart_pending(&self, session_id: &str) -> Option<Promise<()>> {
        self.0.session_restart_pending(session_id)
    }

    async fn list_restart_tasks(&self, session_id: &str) -> Res<Vec<EngineTask>> {
        let session_id = session_id.to_owned();
        self.run(|adapter| async move { adapter.list_restart_tasks(&session_id).await }).await
    }

    async fn destroy(&self) -> Res {
        self.0.destroy().await
    }
}
