//! Antigravity through its official ACP server (`agy acp`). One process serves
//! one session. Before any process is ended, every session it holds is closed
//! with session/close: only that stops the background commands and subagents
//! the session started; ending stdin or the process leaves them running.
//!
//! From `src/codex/antigravity-acp-adapter.ts`, one file per topic. Work that
//! the original lets run on whatever its caller does (a start, a close, a
//! history read) is a `Promise` here, so a caller that is dropped never cuts
//! it off in the middle.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::join_all;
use indexmap::IndexMap;
use tb_config::antigravity_acp_support::apply_antigravity_child_env;
use tb_config::antigravity_models::{ANTIGRAVITY_MODELS_TIMEOUT_MS, AntigravityQuotaScope, discover_antigravity_models_with};
use tb_config::instance_config::{ANTIGRAVITY_EFFORT_LEVELS, ReadOptions, read_validated_config_file};
use tb_engine_api::{
    AdapterResponse, ContextUsage, Effort, Engine, EngineAdapter, HistoryChange, HistoryResult, HistoryState, HistoryStateInput, InstructionMode, Method,
    OpenSideInput, OpenTitleInput, QuotaOptions, QuotaResult, RestartOptions, RestartOutcome, SideCapability, SideSession, SteerInput, StopBackground,
    StopBackgroundResult, TaskSnapshot, UserMessageInput, errors,
};
use tb_engine_kit::account_quota::CatalogModel;
use tb_engine_kit::acp_connection::request_error_code;
use tb_engine_kit::adapter_account_quota::{AdapterQuotaCache, QuotaCacheOptions};
use tb_engine_kit::child::SpawnFn;
use tb_engine_kit::engine_session_restart::{EngineSessionRestarts, RestartProcess, observe_engine_process_exit};
use tb_engine_kit::process_tree::{KillOptions, kill_process_tree};
use tb_engine_kit::turn_cancellation::APP_STOP_PROCESS_GRACE_MS;
use tb_engine_kit::{Env, Platform, spawn_engine_fn};
use tb_js::json::ValueExt;
use tb_js::path::{dirname, join};
use tb_js::string::trim;
use tb_js::timer::{self, Timer};
use tb_js::{AbortController, Deferred, JsError, Promise, Res, Value, bail, hash, json, spawn, time};
use tb_protocol::approval_mode::{DEFAULT_APPROVAL_MODE, normalize_approval_mode};
use tb_state::json_store::JsonStore;
use tb_state::session_folder_grants::{SessionFolderGrants, session_folder_grants};

use crate::antigravity_account_quota::{AntigravityQuotaRead, ModelCatalogFn, QuotaMemory, read_owned_antigravity_quota};
use crate::antigravity_local_server::AntigravityLocalProbeDeps;
use crate::antigravity_side::AgySide;
use crate::antigravity_swarm::resolve_antigravity_brain_dir;
use crate::antigravity_title::ListListenersFn;

mod elicitation;
mod history;
pub(crate) mod parse;
mod permission;
mod probe;
mod prompt;
mod swarm;
mod tasks;
mod title;
mod tools;
mod turn;
mod types;
mod updates;
mod worker;

pub use probe::{AcpResumeProbe, probe_antigravity_acp_resume};
pub use types::KillTreeFn;
pub(crate) use types::engine_children;

use parse::STOPPED_BY_USER;
use title::Titles;
use types::{Admission, RuntimeConfig, Worker};

const MAX_ACP_LINE_BYTES: usize = 64 * 1024 * 1024;
const MAX_STDERR_TAIL_CHARS: usize = 8_000;
const MAX_ENDED_SWARMS: usize = 200;
const DEFAULT_INITIALIZE_TIMEOUT_MS: u64 = 60_000;
const DEFAULT_CLOSE_TIMEOUT_MS: u64 = 3_000;
const DEFAULT_CANCEL_GRACE_MS: u64 = 10_000;
const DEFAULT_WAKE_QUIET_MS: u64 = 3_000;
const DEFAULT_IDLE_WORKER_TTL_MS: u64 = 2 * 60 * 60_000;
const DEFAULT_IDLE_SWEEP_INTERVAL_MS: u64 = 60_000;
pub const ANTIGRAVITY_ACP_TURN_TIMEOUT_MS: u64 = 6 * 60 * 60_000;
pub const ANTIGRAVITY_ACP_INACTIVITY_TIMEOUT_MS: u64 = 30 * 60_000;
const ANTIGRAVITY_ACP_SILENT_WAIT_TIMEOUT_MS: u64 = ANTIGRAVITY_ACP_TURN_TIMEOUT_MS;
pub const ANTIGRAVITY_ACP_SWARM_MAX_DURATION_MS: u64 = 6 * 60 * 60_000;
/// Finish before the Hub's 10 s steer RPC deadline (STEER_CALL_TIMEOUT_MS /
/// BOT_RPC_TIMEOUT_MS), leaving transport and receipt-fsync headroom so an
/// unanswered admission returns terminal unknown/uncertain in the original call.
pub const ANTIGRAVITY_ACP_STEER_ADMISSION_TIMEOUT_MS: u64 = 8_000;
const DEFAULT_COMMANDS_ADVERTISE_TIMEOUT_MS: u64 = 750;

/// Everything but `workspace_path` may stay at its default.
#[derive(Clone, Default)]
pub struct AntigravityAcpAdapterOptions {
    pub child_env: Option<Env>,
    pub config_path: Option<String>,
    pub workspace_path: String,
    /// Override Antigravity brain directory (default: ~/.gemini/antigravity-cli/brain).
    pub brain_dir: Option<String>,
    /// Optional version capability check override for `/swarm` availability.
    pub supports_swarm_fn: Option<Rc<dyn Fn() -> Promise<bool>>>,
    pub spawn_fn: Option<SpawnFn>,
    /// Starts the one-shot account quota read; never the ACP server.
    pub quota_spawn_fn: Option<SpawnFn>,
    /// `Some(None)` turns the local probe off.
    pub local_quota_probe: Option<Option<AntigravityLocalProbeDeps>>,
    pub kill_process_tree_fn: Option<KillTreeFn>,
    pub initialize_timeout_ms: Option<u64>,
    /// Bound for each session/close before the process is ended anyway.
    pub close_timeout_ms: Option<u64>,
    /// How long a user stop waits for `cancelled` before the session is closed.
    pub cancel_grace_ms: Option<u64>,
    /// Quiet period after an idle session's last usage_update.
    pub wake_quiet_ms: Option<u64>,
    /// How long a steer waits for agy to take it over before it is reported as uncertain.
    pub steer_admission_timeout_ms: Option<u64>,
    /// How long a first-turn `/swarm` waits for initial `available_commands_update` before continuing.
    pub commands_advertise_timeout_ms: Option<u64>,
    pub idle_worker_ttl_ms: Option<u64>,
    pub idle_sweep_interval_ms: Option<u64>,
    /// `Some(None)` is no limit, as is `Some(Some(0))`.
    pub turn_timeout_ms: Option<Option<u64>>,
    pub inactivity_timeout_ms: Option<Option<u64>>,
    /// Hard total wall-clock ceiling for an active swarm (default: 6h, aligned with `turn_timeout_ms`).
    pub swarm_max_duration_ms: Option<u64>,
    /// `agy conversations clean …`; tests have their own.
    pub side_cleanup_fn: Option<Rc<dyn Fn(&[&str]) -> Promise<String>>>,
    /// The listeners of a title process; tests have their own.
    pub title_listeners_fn: Option<ListListenersFn>,
    /// `Date.now`; tests have their own.
    pub now: Option<Rc<dyn Fn() -> f64>>,
}

struct HistoryLock {
    cancel: AbortController,
    done: Promise<()>,
}

/// Why the active swarm of a session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwarmEnd {
    Stopped,
    Timeout,
}

impl SwarmEnd {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Timeout => "timeout",
        }
    }
}

/// Nothing without the file: no swarm was ended yet.
fn read_ended_swarms(file: &str) -> IndexMap<String, SwarmEnd> {
    let record = std::fs::read_to_string(file).ok().and_then(|text| tb_js::json::parse(&text).ok()).unwrap_or_default();
    let reason = |value: &Value| [SwarmEnd::Stopped, SwarmEnd::Timeout].into_iter().find(|reason| value.as_str() == Some(reason.as_str()));
    let sessions = record.prop("sessions").and_then(Value::as_object).into_iter().flatten();
    sessions.filter_map(|(id, value)| Some((id.clone(), reason(value)?))).collect()
}

struct Adapter {
    this: Weak<Adapter>,
    executable: String,
    options: AntigravityAcpAdapterOptions,
    child_env: Rc<Env>,
    brain_dir: String,
    spawn_fn: SpawnFn,
    kill_process_tree: KillTreeFn,
    now: Rc<dyn Fn() -> f64>,
    workers: RefCell<IndexMap<String, Rc<Worker>>>,
    session_restarts: EngineSessionRestarts,
    pending_workers: RefCell<IndexMap<String, Promise<Rc<Worker>>>>,
    history_sessions: RefCell<IndexMap<String, HistoryLock>>,
    side_sessions: RefCell<Vec<Rc<AgySide>>>,
    opening_sides: RefCell<Vec<Promise<Rc<AgySide>>>>,
    titles: Titles,
    initialize_timeout_ms: u64,
    close_timeout_ms: u64,
    cancel_grace_ms: u64,
    wake_quiet_ms: u64,
    steer_admission_timeout_ms: u64,
    commands_advertise_timeout_ms: u64,
    idle_worker_ttl_ms: u64,
    /// `None` is no limit.
    turn_timeout_ms: Option<u64>,
    inactivity_timeout_ms: Option<u64>,
    swarm_max_duration_ms: u64,
    sweep_timer: RefCell<Option<Timer>>,
    reaping: Cell<bool>,
    destroy_promise: RefCell<Option<Promise<()>>>,
    destroyed: Cell<bool>,
    /// The newest available_commands_update as names and descriptions; every session of this Bot shares the CLI and workspace.
    commands: RefCell<Vec<(String, String)>>,
    commands_received: Deferred<()>,
    swarm_version_supported: RefCell<Option<Promise<bool>>>,
    /// Sessions whose active swarm was stopped or timed out, surviving worker close so list_tasks reflects ended state over stale files.
    ended_swarm_sessions: RefCell<HashMap<String, SwarmEnd>>,
    /// Those that are ended over a restart of the Bot too, as in the file.
    kept_swarm_ends: RefCell<IndexMap<String, SwarmEnd>>,
    ended_swarm_store: Option<JsonStore<Value>>,
    ended_swarms_saved: RefCell<Promise<()>>,
    quota_cache: Rc<AdapterQuotaCache>,
    quota_memory: Rc<QuotaMemory>,
    folder_grants: Rc<SessionFolderGrants>,
}

/// `AcpTimeoutError`: a request that got no answer in time; agy may still
/// carry it out later.
const ACP_TIMEOUT: &str = "AcpTimeoutError";

async fn with_timeout<T>(ms: u64, message: impl Into<String>, work: impl Future<Output = Res<T>>) -> Res<T> {
    tokio::time::timeout(Duration::from_millis(ms), work).await.unwrap_or_else(|_| Err(JsError::class(&[ACP_TIMEOUT], message)))
}

/// Settles only with the rejection: a `Promise<never>`.
async fn rejection(promise: Promise<()>) -> JsError {
    match promise.await {
        Err(error) => error,
        Ok(()) => std::future::pending().await,
    }
}

fn stopped_by_user() -> JsError {
    JsError::new(STOPPED_BY_USER)
}

fn no_worker() -> JsError {
    JsError::new("Antigravity ACP worker is no longer available")
}

impl Adapter {
    fn new(executable: String, options: AntigravityAcpAdapterOptions) -> Rc<Self> {
        let env = options.child_env.clone().unwrap_or_else(Env::current);
        let child_env = Rc::new(apply_antigravity_child_env(&env, Platform::current()));
        // Ordinary Antigravity turns have no elapsed wall-time ceiling by default;
        // verifiable progress keeps active turns running while the inactivity watchdog
        // catches stalled work. An explicit positive turn_timeout_ms is still enforced.
        let turn_timeout_ms = options.turn_timeout_ms.flatten().filter(|ms| *ms > 0);
        let inactivity_timeout_ms = options.inactivity_timeout_ms.unwrap_or(Some(ANTIGRAVITY_ACP_INACTIVITY_TIMEOUT_MS)).filter(|ms| *ms > 0);
        let longest_swarm = turn_timeout_ms.map_or(ANTIGRAVITY_ACP_SWARM_MAX_DURATION_MS, |ms| ms.min(ANTIGRAVITY_ACP_SWARM_MAX_DURATION_MS));
        let quota_cache = AdapterQuotaCache::new(
            Engine::Antigravity,
            executable.clone(),
            child_env.clone(),
            QuotaCacheOptions {
                cwd: Some(options.workspace_path.clone()),
                config_path: options.config_path.clone(),
                platform: Platform::current(),
                proof_key: hash::random_bytes(32),
            },
        );
        let config_path = options.config_path.as_deref().filter(|path| !path.is_empty());
        let ended_swarm_store = config_path.map(|path| JsonStore::untyped(join(&[&dirname(path), "antigravity-ended-swarms.json"])));
        let kept_swarm_ends = ended_swarm_store.as_ref().map(|store| read_ended_swarms(store.file_path())).unwrap_or_default();
        let adapter = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            brain_dir: resolve_antigravity_brain_dir(Some(&child_env), options.brain_dir.as_deref()),
            child_env,
            spawn_fn: options.spawn_fn.clone().unwrap_or_else(spawn_engine_fn),
            kill_process_tree: options.kill_process_tree_fn.clone().unwrap_or_else(|| Rc::new(kill_process_tree)),
            now: options.now.clone().unwrap_or_else(|| Rc::new(|| time::now_ms() as f64)),
            workers: RefCell::default(),
            session_restarts: EngineSessionRestarts::new(),
            pending_workers: RefCell::default(),
            history_sessions: RefCell::default(),
            side_sessions: RefCell::default(),
            opening_sides: RefCell::default(),
            titles: Titles::default(),
            initialize_timeout_ms: options.initialize_timeout_ms.unwrap_or(DEFAULT_INITIALIZE_TIMEOUT_MS),
            close_timeout_ms: options.close_timeout_ms.unwrap_or(DEFAULT_CLOSE_TIMEOUT_MS),
            cancel_grace_ms: options.cancel_grace_ms.unwrap_or(DEFAULT_CANCEL_GRACE_MS),
            wake_quiet_ms: options.wake_quiet_ms.unwrap_or(DEFAULT_WAKE_QUIET_MS),
            steer_admission_timeout_ms: options.steer_admission_timeout_ms.unwrap_or(ANTIGRAVITY_ACP_STEER_ADMISSION_TIMEOUT_MS),
            commands_advertise_timeout_ms: options.commands_advertise_timeout_ms.unwrap_or(DEFAULT_COMMANDS_ADVERTISE_TIMEOUT_MS),
            idle_worker_ttl_ms: options.idle_worker_ttl_ms.unwrap_or(DEFAULT_IDLE_WORKER_TTL_MS),
            turn_timeout_ms,
            inactivity_timeout_ms,
            swarm_max_duration_ms: options.swarm_max_duration_ms.filter(|ms| *ms > 0).unwrap_or(longest_swarm),
            sweep_timer: RefCell::default(),
            reaping: Cell::new(false),
            destroy_promise: RefCell::default(),
            destroyed: Cell::new(false),
            commands: RefCell::default(),
            commands_received: Deferred::new(),
            swarm_version_supported: RefCell::default(),
            ended_swarm_sessions: RefCell::new(kept_swarm_ends.iter().map(|(id, reason)| (id.clone(), *reason)).collect()),
            kept_swarm_ends: RefCell::new(kept_swarm_ends),
            ended_swarm_store,
            ended_swarms_saved: RefCell::new(Promise::resolved(())),
            quota_cache: Rc::new(quota_cache),
            quota_memory: Rc::default(),
            folder_grants: Rc::new(session_folder_grants(options.config_path.as_deref())),
            executable,
            options,
        });
        let interval = adapter.options.idle_sweep_interval_ms.unwrap_or(DEFAULT_IDLE_SWEEP_INTERVAL_MS);
        if adapter.idle_worker_ttl_ms > 0 && interval > 0 {
            let this = adapter.this.clone();
            let sweep = timer::set_interval(interval, move || {
                if let Some(adapter) = this.upgrade() {
                    spawn(async move { adapter.reap_idle_workers().await });
                }
            });
            *adapter.sweep_timer.borrow_mut() = Some(sweep);
        }
        adapter
    }

    /// For work that outlives the call that starts it.
    fn this(&self) -> Rc<Self> {
        self.this.upgrade().expect("an adapter in use is alive")
    }

    fn now(&self) -> f64 {
        (self.now)()
    }

    fn live_worker(&self, session_id: &str) -> Option<Rc<Worker>> {
        self.workers.borrow().get(session_id).filter(|worker| !worker.removed.get()).cloned()
    }

    /// `new Set(this.workers.values())`
    fn all_workers(&self) -> Vec<Rc<Worker>> {
        let mut workers: Vec<Rc<Worker>> = Vec::new();
        for worker in self.workers.borrow().values() {
            if !workers.iter().any(|known| Rc::ptr_eq(known, worker)) {
                workers.push(worker.clone());
            }
        }
        workers
    }

    fn session_restart_pending(&self, session_id: &str) -> Option<Promise<()>> {
        self.session_restarts.exiting(session_id)
    }

    fn commands_were_received(&self) -> bool {
        self.commands_received.is_settled()
    }

    async fn load_runtime_config(&self) -> Res<RuntimeConfig> {
        let Some(path) = self.options.config_path.as_deref().filter(|path| !path.is_empty()) else {
            return Ok(RuntimeConfig {
                approval_mode: tb_protocol::approval_mode::ApprovalMode::Normal,
                legacy_turn_approval: false,
                model: None,
                effort: None,
            });
        };
        let parsed = read_validated_config_file(path, ReadOptions::execution()).await?;
        let text = |key: &str| parsed.get(key).and_then(Value::as_str);
        Ok(RuntimeConfig {
            approval_mode: normalize_approval_mode(parsed.get("approvalMode")).unwrap_or(DEFAULT_APPROVAL_MODE),
            legacy_turn_approval: text("antigravityRuntime") == Some("acp") && parsed.get("antigravityAcpLegacyTurnApproval") == Some(&Value::Bool(true)),
            model: text("model").map(trim).filter(|model| !model.is_empty()).map(str::to_owned),
            effort: text("effort").and_then(Effort::from_name).filter(|effort| ANTIGRAVITY_EFFORT_LEVELS.contains(effort)),
        })
    }

    /// Quota belongs to the login, not to the runtime: prefers the running `agy acp` / local Antigravity
    /// language server (zero new processes), falling back to the version-appropriate quota command.
    async fn get_account_quota(self: &Rc<Self>, options: QuotaOptions) -> Res<QuotaResult> {
        let cache = self.quota_cache.clone();
        let capture_scope = Rc::new(move || cache.capture("process"));
        let scope = capture_scope();
        if self.destroyed.get() {
            return Ok(self.quota_cache.failure(&scope, "cancelled"));
        }
        let credential = scope.credential_revision.clone();
        let eligible = move |worker: &Rc<Worker>| !worker.is_gone() && !worker.child.has_exited() && worker.quota_credential_at_spawn == credential;
        let workers: Vec<_> = self.workers.borrow().values().filter(|worker| eligible(worker)).cloned().collect();
        let real_spawns = self.options.quota_spawn_fn.is_none() && self.options.spawn_fn.is_none();
        // Keep unit tests with injected fake spawners hermetic unless `local_quota_probe` is explicitly supplied.
        let local_probe = self.options.local_quota_probe.clone().unwrap_or_else(|| real_spawns.then(AntigravityLocalProbeDeps::default));
        let cwd = self.options.workspace_path.clone();
        // Real spawners only, like the local probe: injected fakes stay hermetic.
        let model_catalog = real_spawns.then(|| {
            let env = self.child_env.clone();
            let quota_scope =
                AntigravityQuotaScope { executable: self.executable.clone(), credential_revision: scope.credential_revision.clone(), cwd: cwd.clone() };
            catalog_reader(env, quota_scope)
        });
        read_owned_antigravity_quota(AntigravityQuotaRead {
            executable: self.executable.clone(),
            cwd,
            env: self.child_env.clone(),
            spawn: self.options.quota_spawn_fn.clone().unwrap_or_else(spawn_engine_fn),
            cache: self.quota_cache.clone(),
            memory: self.quota_memory.clone(),
            scope,
            options,
            capture_scope,
            preferred_pids: workers.iter().filter_map(|worker| worker.child.pid()).filter(|pid| *pid != 0).collect(),
            is_preferred_pid_live: Some(Rc::new(move |pid| workers.iter().any(|worker| worker.child.pid() == Some(pid) && eligible(worker)))),
            local_probe,
            model_catalog,
            now: Rc::new(time::now_ms),
        })
        .await
    }

    /// agy accepts a session/prompt while one is running: the running prompt
    /// returns end_turn at once and the new one carries the rest of the run. It
    /// is read at the next model boundary; a running tool is not interrupted.
    /// A prompt sent while an approval is unanswered is refused (-32603), so
    /// that case is refused here, never queued as a later turn.
    async fn steer_active_turn(self: &Rc<Self>, session_id: &str, input: SteerInput) -> Res<bool> {
        let refuse = |reason| if input.throw_on_error { Err(errors::steering_rejected(reason)) } else { Ok(false) };
        let Some(worker) = self.live_worker(session_id).filter(|worker| !worker.closing.is_some()) else { return refuse("stale") };
        let Some(turn) = worker.turn.get().filter(|turn| !turn.done.get() && !turn.stop_requested.get()) else { return refuse("stale") };
        if turn.whole_turn_approval {
            return refuse("not_ready");
        }
        let text = trim(&input.text);
        if text.is_empty() || turn.prompts.borrow().iter().all(|entry| entry.settled.get()) {
            return refuse("not_ready");
        }
        if worker.pending_permissions.get() > 0 {
            return refuse("not_ready");
        }
        let admission = Deferred::new();
        let entry = self.send_prompt(&turn, vec![json!({ "type": "text", "text": text })], Some(admission.clone()));
        let limit = Duration::from_millis(self.steer_admission_timeout_ms);
        let admitted = tokio::time::timeout(limit, admission.promise()).await;
        entry.admission.take();
        match admitted.ok().and_then(Result::ok).flatten() {
            Some(Admission::Admitted) => Ok(true),
            Some(Admission::Refused(error)) if request_error_code(&error) == Some(-32603) => refuse("not_ready"),
            // No answer, or an unexpected one: whether agy took the input is unknown.
            _ if input.throw_on_error => bail!("Antigravity did not confirm the steering input"),
            _ => Ok(false),
        }
    }

    fn has_pending_native_work(&self) -> bool {
        if !self.history_sessions.borrow().is_empty() {
            return true;
        }
        let now = self.now();
        self.all_workers().iter().filter(|worker| !worker.removed.get() && !worker.closing.is_some()).any(|worker| {
            worker.turn.is_some()
                || worker.reserved.get()
                || worker.pending_permissions.get() > 0
                || worker.wake.borrow().is_some()
                || worker.has_active_scopes()
                || self.has_executing_swarm(worker, now)
                || worker.has_open_background_tools()
        })
    }

    /// session/close, then the `agy acp` process tree of this session only; the next turn loads the session again.
    fn restart_session(self: &Rc<Self>, session_id: &str, options: RestartOptions) -> Promise<RestartOutcome> {
        let worker = self.live_worker(session_id).filter(|_| self.session_restart_pending(session_id).is_none());
        let process = worker.map(|worker| {
            let adapter = self.clone();
            RestartProcess {
                exited: if worker.exited.get() { Promise::resolved(()) } else { observe_engine_process_exit(&worker.child) },
                stop: Rc::new(move || {
                    let grace = KillOptions::grace(APP_STOP_PROCESS_GRACE_MS);
                    let stopped = if worker.exited.get() {
                        Promise::resolved(())
                    } else if worker.removed.get() {
                        (adapter.kill_process_tree)(worker.child.pid(), grace)
                    } else {
                        adapter.close_worker(&worker, Some(stopped_by_user()), Some(grace))
                    };
                    Box::pin(stopped)
                }),
            }
        });
        let before_stop = options.before_stop.map(|before| -> tb_engine_kit::engine_session_restart::Step {
            Box::new(move || {
                Box::pin(async move {
                    before().await?;
                    Ok(())
                })
            })
        });
        self.session_restarts.close(session_id, process, before_stop)
    }

    async fn reap_idle_workers(self: &Rc<Self>) {
        if self.reaping.replace(true) {
            return;
        }
        struct Reaping<'a>(&'a Cell<bool>);
        impl Drop for Reaping<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _reaping = Reaping(&self.reaping);
        let now = self.now();
        for worker in self.all_workers() {
            let reserved_for_history = || worker.session_id.get().is_some_and(|id| self.history_sessions.borrow().contains_key(&id));
            if worker.removed.get() || worker.turn.is_some() || worker.reserved.get() || reserved_for_history() {
                continue;
            }
            if let Some(started_at) = self.expired_swarm(&worker, now) {
                self.on_swarm_hard_timeout(&worker, started_at).await;
                continue;
            }
            let last_activity = worker.last_activity_at.get();
            let idle = || {
                !self.destroyed.get()
                    && !worker.is_gone()
                    && !worker.child.has_exited()
                    && !worker.turn.is_some()
                    && !worker.reserved.get()
                    && !reserved_for_history()
                    && worker.pending_permissions.get() == 0
                    && worker.wake.borrow().as_ref().is_none_or(|wake| wake.open_tools.is_empty() && wake.text.is_empty())
                    && !worker.has_open_background_tools()
                    && !worker.has_active_scopes()
                    && worker.last_activity_at.get() == last_activity
            };
            if now - last_activity < self.idle_worker_ttl_ms as f64 || !idle() {
                continue;
            }
            // Reading the swarm board yields. A new owner or even a completed
            // turn can invalidate the original idle decision in that interval.
            if self.has_genuinely_active_swarm_within_cap(&worker).await
                || !idle()
                || self.now() - last_activity < self.idle_worker_ttl_ms as f64
                || !self.workers.borrow().values().any(|current| Rc::ptr_eq(current, &worker))
            {
                continue;
            }
            if worker.swarm_is_running() {
                self.mark_swarm_ended(&worker, SwarmEnd::Timeout, true);
                self.clear_swarm_ceiling_timer(&worker);
            }
            self.close_worker(&worker, None, None);
        }
    }

    fn destroy(self: &Rc<Self>) -> Promise<()> {
        let known = self.destroy_promise.borrow().clone();
        known.unwrap_or_else(|| {
            self.destroyed.set(true);
            let adapter = self.clone();
            let destroyed = Promise::start(async move {
                adapter.destroy_internal().await;
                Ok(())
            });
            self.destroy_promise.borrow_mut().get_or_insert(destroyed).clone()
        })
    }

    async fn destroy_internal(self: &Rc<Self>) {
        self.sweep_timer.take();
        let opening = self.opening_sides.borrow().clone();
        let open = self.side_sessions.borrow().clone();
        let side_cleanup = Promise::start(async move {
            let opening = opening.into_iter().map(|pending| {
                Promise::start(async move {
                    let side = pending.await?;
                    side.dispose().await
                })
            });
            let open = open.into_iter().map(|side| Promise::start(async move { side.dispose().await }));
            join_all(opening.chain(open).collect::<Vec<_>>()).await;
            Ok(())
        });
        let titles_closed = self.close_titles();
        let history_reads: Vec<_> = self.history_sessions.borrow().values().map(|history| (history.cancel.clone(), history.done.clone())).collect();
        for (cancel, _) in &history_reads {
            cancel.abort();
        }
        let quota_cache = self.quota_cache.clone();
        let quota_reads = Promise::start(async move { quota_cache.cancel_owned_reads().await });
        self.quota_cache.invalidate();
        // A process that is still starting is ended now; its start then fails at once instead of timing out.
        let destroyed = || JsError::new("Adapter destroyed");
        for worker in self.all_workers() {
            if worker.reject_start.is_some() {
                self.close_worker(&worker, Some(destroyed()), None);
            }
        }
        let pending: Vec<_> = self.pending_workers.borrow().values().cloned().collect();
        let created = join_all(pending).await;
        let mut workers = self.all_workers();
        for worker in created.into_iter().flatten() {
            if !workers.iter().any(|known| Rc::ptr_eq(known, &worker)) {
                workers.push(worker);
            }
        }
        join_all(workers.iter().map(|worker| self.close_worker(worker, Some(destroyed()), None)).collect::<Vec<_>>()).await;
        let _ = side_cleanup.await;
        let _ = titles_closed.await;
        self.side_sessions.borrow_mut().clear();
        self.workers.borrow_mut().clear();
        self.pending_workers.borrow_mut().clear();
        for (_, done) in history_reads {
            let _ = done.await;
        }
        let _ = quota_reads.await;
        let saved = self.ended_swarms_saved.borrow().clone();
        let _ = saved.await;
    }
}

/// The names the quota reading adds to its models.
pub(crate) fn catalog_reader(env: Rc<Env>, scope: AntigravityQuotaScope) -> ModelCatalogFn {
    Rc::new(move || {
        let models = discover_antigravity_models_with(&env, false, ANTIGRAVITY_MODELS_TIMEOUT_MS, Some(&scope));
        Promise::start(async move {
            let models = models.await?;
            Ok(models.into_iter().map(|model| CatalogModel { id: model.id, label: model.label }).collect())
        })
    })
}

/// The ACP runtime of one Bot. Cheap to clone.
#[derive(Clone)]
pub struct AntigravityAcpAdapter(Rc<Adapter>);

impl AntigravityAcpAdapter {
    pub fn new(executable: impl Into<String>, options: AntigravityAcpAdapterOptions) -> Self {
        Self(Adapter::new(executable.into(), options))
    }
}

#[async_trait(?Send)]
impl EngineAdapter for AntigravityAcpAdapter {
    fn supports(&self, method: Method) -> bool {
        matches!(
            method,
            Method::GetAccountQuota
                | Method::SteerActiveTurn
                | Method::StopBackgroundWork
                | Method::ListTasks
                | Method::GetTaskDetail
                | Method::GetContextUsage
                | Method::GetHistoryState
                | Method::ForkHistory
                | Method::OpenSideSession
                | Method::OpenTitleSession
                | Method::RestartSession
        )
    }

    fn bridge_instruction_mode(&self) -> Option<InstructionMode> {
        Some(InstructionMode::OutputDirectory)
    }

    /// A message sent during a reply can join it as another session/prompt.
    fn steers_in_flight_sends(&self) -> bool {
        true
    }

    fn supports_session_steering(&self, session_id: &str) -> Option<bool> {
        let worker = self.0.live_worker(session_id).filter(|worker| !worker.is_gone());
        Some(worker.is_some_and(|worker| !worker.turn.get().is_some_and(|turn| turn.whole_turn_approval)))
    }

    fn has_pending_native_work(&self) -> bool {
        self.0.has_pending_native_work()
    }

    async fn create_session(&self, chat_id: i64) -> Res<String> {
        Ok(format!("tarobot-{chat_id}"))
    }

    async fn send_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        let (adapter, session_id) = (self.0.clone(), session_id.to_owned());
        Promise::start(async move { adapter.send_user_message(&session_id, input).await }).await
    }

    async fn get_account_quota(&self, options: QuotaOptions) -> Res<QuotaResult> {
        self.0.get_account_quota(options).await
    }

    async fn steer_active_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        self.0.steer_active_turn(session_id, input).await
    }

    /// Native slash commands and skills agy advertised, for the App command menu.
    fn advertised_commands(&self) -> Option<Vec<(String, String)>> {
        Some(self.0.commands.borrow().clone())
    }

    fn has_received_advertised_commands(&self) -> Option<bool> {
        Some(self.0.commands_were_received())
    }

    async fn stop_background_work(&self, session_id: &str, input: StopBackground) -> Res<StopBackgroundResult> {
        let (adapter, session_id) = (self.0.clone(), session_id.to_owned());
        Promise::start(async move { adapter.stop_background_work(&session_id, input).await }).await
    }

    async fn list_tasks(&self, session_id: &str) -> Res<TaskSnapshot> {
        Ok(self.0.list_tasks(session_id).await)
    }

    async fn get_task_detail(&self, session_id: &str, task_id: &str) -> Res<Option<Value>> {
        Ok(self.0.get_task_detail(session_id, task_id).await)
    }

    async fn get_context_usage(&self, session_id: &str, _workspace_override: Option<&str>, _passive: bool) -> Res<Option<ContextUsage>> {
        let usage = self.0.live_worker(session_id).and_then(|worker| worker.context_usage.get());
        Ok(usage.map(|(used, size)| ContextUsage { pressure_tokens: Some(used as u64), context_window: Some(size as u64), ..ContextUsage::default() }))
    }

    fn can_interrupt_history_snapshot(&self) -> bool {
        true
    }

    async fn get_history_state(&self, session_id: &str, input: HistoryStateInput) -> Res<HistoryState> {
        let (adapter, session_id) = (self.0.clone(), session_id.to_owned());
        Promise::start(async move { Ok(adapter.get_history_state(&session_id, input).await) }).await
    }

    async fn fork_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        let (adapter, session_id) = (self.0.clone(), session_id.to_owned());
        Promise::start(async move { Ok(adapter.fork_history(&session_id, input).await) }).await
    }

    fn side_capability(&self, _workspace_override: Option<&str>, inherit_tools: bool) -> SideCapability {
        self.0.side_capability(inherit_tools)
    }

    async fn open_side_session(&self, input: OpenSideInput) -> Res<Rc<dyn SideSession>> {
        let adapter = self.0.clone();
        Promise::start(async move { adapter.open_side_session(input).await }).await
    }

    fn title_capability(&self) -> bool {
        true
    }

    async fn open_title_session(&self, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        let adapter = self.0.clone();
        Promise::start(async move { adapter.open_title_session(input).await }).await
    }

    async fn restart_session(&self, session_id: &str, options: RestartOptions) -> Res<RestartOutcome> {
        self.0.restart_session(session_id, options).await
    }

    fn session_restart_pending(&self, session_id: &str) -> Option<Promise<()>> {
        self.0.session_restart_pending(session_id)
    }

    async fn destroy(&self) -> Res {
        self.0.destroy().await
    }
}
