//! `src/codex/omp-rpc-adapter.ts`: the oh-my-pi (`omp --mode rpc-ui`) engine
//! adapter, aligned with Codex, Claude Code and Pi. By topic: `worker` (the
//! process of a conversation), `config` (model, effort, approvals and App tools
//! before a turn), `turn`, `events`, `ui` (dialogs), `speed`, `history`,
//! `goals`, `side`, `title` and `sessions`.
//!
//! Every operation that changes something runs in a promise of its own, so it
//! goes on when its caller stops waiting.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use tb_engine_api::*;
use tb_engine_kit::engine_timeouts::ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS;
use tb_engine_kit::literal_command_output::literal_command_output;
use tb_engine_kit::{Env, SpawnFn};
use tb_js::hash::uuid;
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::timer::{Timer, set_interval};
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, Value, json};

use crate::omp_bridge_host::{OmpBridgeConnection, OmpBridgeEndpoint, OpenOmpBridge, resolve_omp_bridge_extension_path};
use crate::omp_rpc_client::{KillProcessTreeFn, OmpLaunchSpec};
use crate::omp_session_store::OmpSessionStore;
use crate::omp_title::OmpTitleProcess;

mod config;
mod events;
mod goals;
mod history;
mod sessions;
mod side;
mod speed;
mod title;
mod turn;
mod types;
mod ui;
pub mod wire;
mod worker;

pub use side::OmpAsideOptions;
use types::{ActiveOmpTurn, Worker};
pub use wire::{map_omp_goal_status, unwrap_omp_goal};

pub type OpenOmpBridgeFn = Rc<dyn Fn(OpenOmpBridge) -> LocalFuture<'static, Res<OmpBridgeEndpoint>>>;

#[derive(Clone, Default)]
pub struct OmpRpcAdapterOptions {
    pub launch: OmpLaunchSpec,
    pub workspace_path: String,
    pub state_dir: String,
    pub child_env: Env,
    pub config_path: Option<String>,
    /// Compiled approval-gating extension. Defaults to the packaged one; `Some(None)` disables bridge gating (tests only).
    pub bridge_extension_path: Option<Option<String>>,
    pub open_bridge_fn: Option<OpenOmpBridgeFn>,
    pub carries_host_directives: Option<Rc<dyn Fn(&str) -> bool>>,
    pub spawn_fn: Option<SpawnFn>,
    pub kill_process_tree_fn: Option<KillProcessTreeFn>,
    pub startup_timeout_ms: Option<u64>,
    pub cancel_grace_ms: Option<u64>,
    /// `Some(None)`: a silent turn is never stopped.
    pub inactivity_timeout_ms: Option<Option<u64>>,
    pub idle_worker_ttl_ms: Option<u64>,
    /// 0 turns the sweep off.
    pub idle_sweep_interval_ms: Option<u64>,
}

const DEFAULT_CANCEL_GRACE_MS: u64 = 5_000;
const DEFAULT_IDLE_WORKER_TTL_MS: u64 = 15 * 60_000;
const DEFAULT_IDLE_SWEEP_INTERVAL_MS: u64 = 60_000;

/// omp goes on with a goal by itself only when this setting names RPC hosts. Only the process that works on a goal gets
/// it: any other that opens a session with an unfinished goal must not start working. The owner's settings stay as they are.
const OMP_GOAL_CONFIG: &str = "goal:\n  continuationModes: [interactive, rpc]\n";
const OMP_GOAL_WAIT_MS: u64 = 50;
const OMP_GOAL_BLOCKED: &str = "This OMP session still has work in the background. Send /goal again when it has finished";
const OMP_SESSION_IN_USE: &str = "This OMP session is still working in another conversation. Send the message again when it has finished";
const OMP_FOLDERS_IN_USE: &str = "This OMP session is still working with other project folders. Send the message again when it has finished";
const OMP_OTHER_WORKSPACE: &str = "OMP session is open in another workspace";
const OMP_TURN_IN_FLIGHT: &str = "omp session already has an in-flight turn";

const OMP_TURN_ABORTED: &str = "omp turn was aborted";

fn abort_error(message: &str) -> JsError {
    JsError::class(&["AbortError"], message)
}

fn interrupted_turn_error(turn: &ActiveOmpTurn) -> JsError {
    match turn.timed_out.borrow().as_deref() {
        Some(reason) => JsError::new(reason),
        None => abort_error("Turn aborted"),
    }
}

fn destroyed_error() -> JsError {
    JsError::new("omp adapter is destroyed")
}

fn throw_if_aborted_with(signal: Option<&AbortSignal>, message: &str) -> Res {
    if is_aborted(signal) { Err(abort_error(message)) } else { Ok(()) }
}

fn throw_if_aborted(signal: Option<&AbortSignal>) -> Res {
    throw_if_aborted_with(signal, OMP_TURN_ABORTED)
}

/// Resolves with `work`, or fails with `AbortError` as soon as `signal`
/// aborts. The work itself goes on.
async fn until_aborted<T: Clone + 'static>(work: impl Future<Output = Res<T>> + 'static, signal: Option<&AbortSignal>) -> Res<T> {
    let work = Promise::start(work);
    let Some(signal) = signal else { return work.await };
    if signal.is_aborted() {
        return Err(abort_error(OMP_TURN_ABORTED));
    }
    tokio::select! {
        biased;
        result = work => result,
        _ = signal.cancelled() => Err(abort_error(OMP_TURN_ABORTED)),
    }
}

/// `Promise.resolve().then(work).catch(() => undefined)`: not before the
/// frames that arrived together with the current one were handled.
fn soon(work: impl Future<Output = Res> + 'static) -> Promise<()> {
    Promise::start(async move {
        tb_js::next_turn().await;
        let _ = work.await;
        Ok(())
    })
}

struct AdvertisedCommand {
    name: String,
    description: String,
    aliases: Vec<String>,
}

struct Inner {
    options: OmpRpcAdapterOptions,
    store: OmpSessionStore,
    workers: RefCell<IndexMap<String, Worker>>,
    goal_changes: RefCell<IndexSet<String>>,
    starting: RefCell<IndexMap<String, Promise<Worker>>>,
    /// Session approvals by conversation, as `origin:tool name`.
    grants: RefCell<HashMap<String, IndexSet<String>>>,
    inactivity_timeout_ms: Option<u64>,
    idle_worker_ttl_ms: u64,
    bridge_extension_path: Option<String>,
    sweep_timer: RefCell<Option<Timer>>,
    cached_commands: RefCell<Vec<AdvertisedCommand>>,
    destroyed: Cell<bool>,
    /// Aborted by `destroy()`: any in-flight worker startup stops waiting and tears down immediately.
    retiring: AbortController,
    /// Title processes, from before they are spawned.
    titles: RefCell<IndexMap<String, Promise<OmpTitleProcess>>>,
    destroying: RefCell<Option<Promise<()>>>,
}

/// Cheap to clone. Its processes live until `destroy`.
#[derive(Clone)]
pub struct OmpRpcAdapter(Rc<Inner>);

impl OmpRpcAdapter {
    pub fn new(options: OmpRpcAdapterOptions) -> Self {
        let bridge_extension_path = match &options.bridge_extension_path {
            Some(path) => path.clone(),
            None if options.spawn_fn.is_some() && options.open_bridge_fn.is_none() => None,
            None => resolve_omp_bridge_extension_path(),
        };
        let sweep_ms = options.idle_sweep_interval_ms.unwrap_or(DEFAULT_IDLE_SWEEP_INTERVAL_MS);
        let adapter = Self(Rc::new(Inner {
            store: OmpSessionStore::new(&options.state_dir, options.child_env.clone(), None),
            workers: RefCell::default(),
            goal_changes: RefCell::default(),
            starting: RefCell::default(),
            grants: RefCell::default(),
            inactivity_timeout_ms: options.inactivity_timeout_ms.unwrap_or(Some(ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS)).filter(|ms| *ms > 0),
            idle_worker_ttl_ms: options.idle_worker_ttl_ms.unwrap_or(DEFAULT_IDLE_WORKER_TTL_MS),
            bridge_extension_path,
            sweep_timer: RefCell::default(),
            cached_commands: RefCell::default(),
            destroyed: Cell::new(false),
            retiring: AbortController::new(),
            titles: RefCell::default(),
            destroying: RefCell::default(),
            options,
        }));
        if sweep_ms > 0 {
            let weak = Rc::downgrade(&adapter.0);
            let timer = set_interval(sweep_ms, move || {
                if let Some(inner) = weak.upgrade() {
                    tb_js::spawn(Self(inner).sweep_idle_workers());
                }
            });
            *adapter.0.sweep_timer.borrow_mut() = Some(timer);
        }
        adapter
    }

    fn assert_not_destroyed(&self) -> Res {
        if self.0.destroyed.get() { Err(destroyed_error()) } else { Ok(()) }
    }

    /// After every wait: the adapter, the process and the caller must all still be there.
    fn assert_usable(&self, worker: &Worker, signal: Option<&AbortSignal>) -> Res {
        self.assert_open(worker)?;
        throw_if_aborted(signal)
    }

    fn assert_open(&self, worker: &Worker) -> Res {
        if self.0.destroyed.get() || worker.closed.get() { Err(destroyed_error()) } else { Ok(()) }
    }

    fn worker(&self, session_key: &str) -> Option<Worker> {
        self.0.workers.borrow().get(session_key).cloned()
    }

    fn live_worker(&self, session_key: &str) -> Option<Worker> {
        self.worker(session_key).filter(|worker| worker.is_live())
    }

    fn all_workers(&self) -> Vec<Worker> {
        self.0.workers.borrow().values().cloned().collect()
    }

    fn present_command_output(&self, text: &str) -> String {
        literal_command_output(text, self.0.options.carries_host_directives.as_deref(), || "[OMP] Command output is unavailable.".to_owned())
    }

    /// `commands` is `OmpSlashCommand[]`.
    fn update_advertised_commands(&self, commands: Option<&Vec<Value>>) {
        let Some(commands) = commands else { return };
        let read = |command: &Value| {
            let name = command.str_prop("name").map(trim).filter(|name| !name.is_empty())?;
            let source = command.str_prop("source");
            if name.to_lowercase() == "fast" && source != Some("builtin") {
                return None;
            }
            let description = command.str_prop("description").map(trim).filter(|text| !text.is_empty()).or(source).unwrap_or_default();
            let aliases = command.arr_prop("aliases").into_iter().flatten().filter_map(Value::as_str).map(trim);
            Some(AdvertisedCommand {
                name: name.to_owned(),
                description: description.to_owned(),
                aliases: aliases.filter(|alias| !alias.is_empty()).map(str::to_owned).collect(),
            })
        };
        *self.0.cached_commands.borrow_mut() = commands.iter().filter_map(read).collect();
    }

    fn is_advertised_command(&self, name: &str) -> bool {
        let lower = name.to_lowercase();
        self.0
            .cached_commands
            .borrow()
            .iter()
            .any(|command| command.name.to_lowercase() == lower || command.aliases.iter().any(|alias| alias.to_lowercase() == lower))
    }

    /// omp neither lists nor refuses the commands of its terminal here: the model would get them as text and claim to have run them.
    async fn needs_terminal(&self, worker: &Worker, name: &str) -> bool {
        let Some(bridge) = worker.bridge().filter(OmpBridgeConnection::is_open) else { return false };
        let names = worker.terminal_commands.borrow_mut().get_or_insert_with(|| bridge.terminal_commands()).clone();
        names.await.is_ok_and(|names| names.contains(&name.to_lowercase()))
    }

    pub fn destroy(&self) -> Promise<()> {
        if let Some(destroying) = &*self.0.destroying.borrow() {
            return destroying.clone();
        }
        self.0.destroyed.set(true);
        self.0.retiring.abort_with(destroyed_error());
        drop(self.0.sweep_timer.take());
        let adapter = self.clone();
        let destroying = Promise::start(async move {
            // Close live workers and wait for all in-flight startups to abort and clean up
            // so no spawned omp process or bridge socket outlives destroy().
            let closing = adapter.close_registered();
            let starting: Vec<_> = adapter.0.starting.borrow().values().cloned().collect();
            let titles = adapter.end_titles();
            for closed in closing {
                closed.await?;
            }
            for startup in starting {
                let _ = startup.await;
            }
            for ended in titles {
                let _ = ended.await;
            }
            for closed in adapter.close_registered() {
                closed.await?;
            }
            Ok(())
        });
        *self.0.destroying.borrow_mut() = Some(destroying.clone());
        destroying
    }

    fn close_registered(&self) -> Vec<Promise<()>> {
        let workers = self.0.workers.take();
        workers.values().map(|worker| self.close_worker(worker, Some(destroyed_error()), false)).collect()
    }
}

/// Runs an operation of the trait to its end, whether or not the caller keeps
/// waiting.
macro_rules! start {
    ($adapter:expr, $method:ident($($argument:expr),*)) => {{
        let adapter = $adapter.clone();
        Promise::start(async move { adapter.$method($($argument),*).await })
    }};
}

fn owned(text: Option<&str>) -> Option<String> {
    text.map(str::to_owned)
}

#[async_trait(?Send)]
impl EngineAdapter for OmpRpcAdapter {
    fn supports(&self, method: Method) -> bool {
        use Method::*;
        matches!(
            method,
            GetAccountQuota
                | SteerActiveTurn
                | ListTasks
                | StopTask
                | ValidateExternalSession
                | ListExternalSessions
                | GetContextUsage
                | GetThreadGoal
                | SetThreadGoal
                | UpdateThreadGoal
                | WatchThreadGoal
                | ClearThreadGoal
                | GetHistoryState
                | ForkHistory
                | RewindHistory
                | OpenSideSession
                | OpenTitleSession
                | GetSpeedState
                | SetSpeedState
        )
    }

    fn turn_runtime_limit_ms(&self) -> Option<Option<u64>> {
        Some(None)
    }

    /// The original does not say, which the bridge takes as "supported".
    fn supports_turn_scoped_env(&self) -> bool {
        true
    }

    fn steers_in_flight_sends(&self) -> bool {
        true
    }

    fn reports_steer_outcome(&self) -> bool {
        true
    }

    fn steer_model_accepts_images(&self, session_id: &str) -> bool {
        self.live_worker(session_id).is_some_and(|worker| worker.model_accepts_images())
    }

    fn supports_session_steering(&self, session_id: &str) -> Option<bool> {
        let turn = self.live_worker(session_id).and_then(|worker| worker.active_turn());
        Some(turn.is_some_and(|turn| turn.session_publication.borrow().is_some() && !turn.is_over()))
    }

    fn goal_dispatch_ready(&self, session_id: &str, source_message_id: &str) -> bool {
        self.live_worker(session_id)
            .and_then(|worker| worker.steerable_goal())
            .is_some_and(|watcher| watcher.source_message_id.as_deref() == Some(source_message_id) && watcher.started.get() && watcher.is_active())
    }

    fn supports_goal_steering(&self, session_id: &str) -> bool {
        self.live_worker(session_id).is_some_and(|worker| worker.steerable_goal().is_some())
    }

    fn has_pending_native_work(&self) -> bool {
        let working = |worker: &Worker| {
            worker.has_pending_aside() || worker.unsettled_turn().is_some() || worker.goal_watcher.borrow().is_some() || worker.has_running_subagent()
        };
        !self.0.goal_changes.borrow().is_empty()
            || !self.0.starting.borrow().is_empty()
            || self.0.workers.borrow().values().any(|worker| !worker.closed.get() && working(worker))
    }

    async fn create_session(&self, _chat_id: i64) -> Res<String> {
        self.assert_not_destroyed()?;
        Ok(format!("omp_{}", uuid()))
    }

    async fn send_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        let session_id = session_id.to_owned();
        start!(self, run_user_message(session_id, input)).await
    }

    /// OMP supports multiple BYOK/OAuth providers and does not expose a native quota RPC command.
    async fn get_account_quota(&self, _options: QuotaOptions) -> Res<QuotaResult> {
        Ok(QuotaResult {
            revision: "omp-unsupported".to_owned(),
            snapshot: json!({
                "authMode": "unknown",
                "capability": { "mode": "unsupported", "reason": "not_adapted" },
                "state": "unsupported",
                "reason": "not_adapted",
                "availability": "unknown",
                "pools": [],
                "constraints": [],
            }),
            proof: None,
        })
    }

    async fn steer_active_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        let session_id = session_id.to_owned();
        start!(self, steer_turn(session_id, input)).await
    }

    async fn steer_goal_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        let session_id = session_id.to_owned();
        start!(self, steer_goal(session_id, input)).await
    }

    fn advertised_commands(&self) -> Option<Vec<(String, String)>> {
        Some(self.0.cached_commands.borrow().iter().map(|command| (command.name.clone(), command.description.clone())).collect())
    }

    async fn list_tasks(&self, session_id: &str) -> Res<TaskSnapshot> {
        self.read_tasks(session_id).await
    }

    async fn stop_task(&self, session_id: &str, task_id: &str, _source_input_id: Option<&str>) -> Res<TaskControlResult> {
        self.cancel_task(session_id, task_id).await
    }

    async fn validate_external_session(&self, session_id: &str, workspace_override: Option<&str>) -> Res<Option<ExternalSession>> {
        let (session_id, workspace) = (session_id.to_owned(), owned(workspace_override));
        start!(self, adopt_external_session(session_id, workspace)).await.map(Some)
    }

    async fn list_external_sessions(&self, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        self.read_external_sessions(cwd, limit).await
    }

    async fn get_context_usage(&self, session_id: &str, workspace_override: Option<&str>, passive: bool) -> Res<Option<ContextUsage>> {
        if passive {
            return Ok(self.passive_context_usage(session_id));
        }
        let (session_id, workspace) = (session_id.to_owned(), owned(workspace_override));
        start!(self, read_context_usage(session_id, workspace)).await
    }

    async fn get_thread_goal(&self, session_id: &str, workspace_override: Option<&str>) -> Res<ThreadGoalResponse> {
        let (session_id, workspace) = (session_id.to_owned(), owned(workspace_override));
        start!(self, read_goal(session_id, workspace)).await
    }

    async fn set_thread_goal(&self, session_id: &str, input: SetGoal) -> Res<ThreadGoalResponse> {
        let session_id = session_id.to_owned();
        start!(self, create_goal(session_id, input)).await
    }

    async fn update_thread_goal(&self, session_id: &str, input: UpdateGoal) -> Res<ThreadGoalResponse> {
        let session_id = session_id.to_owned();
        start!(self, change_goal(session_id, input)).await
    }

    async fn watch_thread_goal(&self, session_id: &str, input: WatchGoal) -> Res<ThreadGoalResponse> {
        let session_id = session_id.to_owned();
        start!(self, watch_goal(session_id, input)).await
    }

    async fn clear_thread_goal(&self, session_id: &str, input: ClearGoal) -> Res<(bool, Option<String>)> {
        let session_id = session_id.to_owned();
        start!(self, drop_goal(session_id, input)).await
    }

    async fn get_history_state(&self, session_id: &str, input: HistoryStateInput) -> Res<HistoryState> {
        let session_id = session_id.to_owned();
        start!(self, read_history_state(session_id, input)).await
    }

    async fn fork_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        let session_id = session_id.to_owned();
        start!(self, fork_session(session_id, input)).await
    }

    async fn rewind_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        let session_id = session_id.to_owned();
        start!(self, rewind_session(session_id, input)).await
    }

    /// Since OMP 19.8.2 `/btw` can run `read`, `grep` and `glob`; OMP refuses every other tool there.
    fn side_capability(&self, _workspace_override: Option<&str>, _inherit_tools: bool) -> SideCapability {
        SideCapability {
            native_context: true,
            concurrent: true,
            sees_in_progress_turn: true,
            read_only: SideReadOnly::Enforced,
            residue: SideResidue::None,
            ..SideCapability::NONE
        }
    }

    fn accepts_host_session_key_for_side(&self) -> bool {
        true
    }

    async fn open_side_session(&self, input: OpenSideInput) -> Res<Rc<dyn SideSession>> {
        start!(self, open_aside(input)).await
    }

    /// A title is an OMP process of its own with nothing loaded (`omp_title`), never `/btw` in this session.
    fn title_capability(&self) -> bool {
        true
    }

    async fn open_title_session(&self, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        start!(self, open_title(input)).await
    }

    async fn get_speed_state(&self, session_id: Option<&str>, conversation_key: Option<&str>) -> Res<Option<ObservedSpeed>> {
        self.read_speed_state(session_id, conversation_key).await
    }

    async fn set_speed_state(&self, session_id: Option<&str>, input: SetSpeed) -> Res<Result<ObservedSpeed, SpeedFailure>> {
        let session_id = owned(session_id);
        start!(self, change_speed_state(session_id, input)).await
    }

    async fn destroy(&self) -> Res {
        OmpRpcAdapter::destroy(self).await
    }
}
