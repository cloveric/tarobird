//! Pi as a first-class engine: one long-lived `pi --mode rpc` process per
//! native session, plus the TaroBird bridge extension for what RPC does not
//! expose (tool approvals, App tools, host instructions, project trust, tree
//! navigation, reload). Sessions are ordinary Pi session files.
mod approvals;
mod choices;
mod controls;
mod events;
mod history;
mod live;
mod prompt;
mod session;
mod settings;
mod state;
mod steer;
mod sweep;
mod title;
mod turn;
mod workers;

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::errors::{Incomplete, incomplete};
use tb_engine_api::{
    AdapterResponse, ContextUsage, Engine, EngineAdapter, ExternalSession, HistoryChange, HistoryResult, HistoryState, HistoryStateInput, InstructionMode,
    Locale, Method, OpenTitleInput, PiLiveSession, QuotaOptions, QuotaResult, RestartOptions, RestartOutcome, SideSession, SteerInput, UserMessageInput,
};
use tb_engine_kit::account_quota::unavailable_quota;
use tb_engine_kit::engine_session_restart::EngineSessionRestarts;
use tb_engine_kit::engine_timeouts::{ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS, ENGINE_DEFAULT_TURN_TIMEOUT_MS};
use tb_engine_kit::{Env, SpawnFn};
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::timer::{Timer, set_interval};
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, Value, bail, hash, path, spawn, time};
use tb_media::native_search_mcp::NativeSearchMcpPlanner;

use crate::pi_bridge_host::{PiBridgeEndpoint, PiBridgeEndpointOptions, resolve_pi_bridge_extension_path};
use crate::pi_native_types::{PiNativeControls, PiNativeEvent};
use crate::pi_rpc_client::{KillProcessTreeFn, PiCatalogQuery, PiCatalogSnapshot, PiLaunchSpec, PiRequestOptions, PiRpcClient};
use crate::pi_rpc_protocol::PiModelRef;
use crate::pi_session_store::{PiSessionStore, PiSessionStoreOptions};
use crate::pi_title::PiTitleProcess;
use controls::NativeControls;
use state::{Registry, Startup, Worker};
use tb_config::pi_models::{PI_THINKING_LEVELS, encode_pi_model};

pub type OpenBridgeFn = Rc<dyn Fn(PiBridgeEndpointOptions) -> LocalFuture<'static, Res<PiBridgeEndpoint>>>;
pub type QueryCatalogFn = Rc<dyn Fn(PiCatalogQuery) -> LocalFuture<'static, Res<PiCatalogSnapshot>>>;

#[derive(Clone)]
pub struct PiRpcAdapterOptions {
    pub launch: PiLaunchSpec,
    pub workspace_path: String,
    /// Bot state directory. Sessions live in `<state_dir>/pi/sessions`.
    pub state_dir: String,
    /// Passed to Pi unchanged. Native `PI_CODING_AGENT_DIR`, sign-ins and settings are shared with the owner's own Pi.
    pub child_env: Env,
    /// Bot config read at every turn for approval mode, model and effort.
    pub config_path: Option<String>,
    /// Compiled bridge extension. Defaults to the packaged one; `Some(None)` runs without it (tests only).
    pub bridge_extension_path: Option<Option<String>>,
    /// Host-managed Search MCP. Registered per process through the bridge; its credentials go to the MCP child only.
    pub native_search_mcp: Option<NativeSearchMcpPlanner>,
    /// The Host's own test for text it would act on after a turn (file sends, tool and schedule tags).
    /// Those are a model's instructions to the Host. A reply this adapter writes itself for a native
    /// command is shown, never executed: when this says yes, the reply goes out as one literal block.
    pub carries_host_directives: Option<Rc<dyn Fn(&str) -> bool>>,
    pub spawn_fn: Option<SpawnFn>,
    pub kill_process_tree_fn: Option<KillProcessTreeFn>,
    pub open_bridge_fn: Option<OpenBridgeFn>,
    pub query_catalog_fn: Option<QueryCatalogFn>,
    /// `Some(None)` sets no limit.
    pub turn_timeout_ms: Option<Option<u64>>,
    pub inactivity_timeout_ms: Option<Option<u64>>,
    pub startup_timeout_ms: Option<u64>,
    /// How long a stop may wait for Pi to settle before the process is ended.
    pub cancel_grace_ms: Option<u64>,
    /// Deadline for one native model or thinking write. Default: the RPC client's 30 s.
    pub settings_write_timeout_ms: Option<u64>,
    pub idle_worker_ttl_ms: Option<u64>,
    /// 0 never sweeps.
    pub idle_sweep_interval_ms: Option<u64>,
    /// One-line diagnostics (idle-worker decisions). Default: stderr, which the Hub keeps as the Bot's log tail.
    pub log: Option<Rc<dyn Fn(&str)>>,
}

impl PiRpcAdapterOptions {
    pub fn new(launch: PiLaunchSpec, workspace_path: impl Into<String>, state_dir: impl Into<String>, child_env: Env) -> Self {
        Self {
            launch,
            workspace_path: workspace_path.into(),
            state_dir: state_dir.into(),
            child_env,
            config_path: None,
            bridge_extension_path: None,
            native_search_mcp: None,
            carries_host_directives: None,
            spawn_fn: None,
            kill_process_tree_fn: None,
            open_bridge_fn: None,
            query_catalog_fn: None,
            turn_timeout_ms: None,
            inactivity_timeout_ms: None,
            startup_timeout_ms: None,
            cancel_grace_ms: None,
            settings_write_timeout_ms: None,
            idle_worker_ttl_ms: None,
            idle_sweep_interval_ms: None,
            log: None,
        }
    }
}

/// Built-ins that may run while a model run is in progress; the rest need an idle session.
const AUTO_ALLOWED_TOOLS: [&str; 6] = ["read", "grep", "find", "ls", "tool_search", "codemode"];
const SESSION_GRANT_LIMIT: usize = 128;
/// The shared question card holds this much editor text; more would be cut, and the extension would get the cut text back as the edit.
const EDITOR_PREFILL_LIMIT: usize = 16_000;
const IMPORT_MAX_BYTES: u64 = 512 * 1024 * 1024;
const NOTICE_BACKLOG_LIMIT: usize = 20;
/// Head of a Pi session that exists and has no entries on its current branch.
const PI_EMPTY_HISTORY_HEAD: &str = "empty";

/// The result of `work`. It goes on to its end even when this wait is dropped.
fn detached<T: 'static>(work: impl Future<Output = Res<T>> + 'static) -> impl Future<Output = Res<T>> + 'static {
    let (done, result) = tokio::sync::oneshot::channel();
    spawn(async move {
        let _ = done.send(work.await);
    });
    async move { result.await.unwrap_or_else(|_| Err(JsError::new("Pi work ended without a result"))) }
}

/// `work`, or an AbortError as soon as `signal` aborts. The work itself goes on.
async fn until_aborted<T: 'static>(work: impl Future<Output = Res<T>> + 'static, signal: Option<&AbortSignal>) -> Res<T> {
    let work = detached(work);
    let Some(signal) = signal else { return work.await };
    tokio::select! {
        biased;
        _ = signal.cancelled() => Err(abort_error()),
        result = work => result,
    }
}

fn abort_error() -> JsError {
    JsError::class(&["AbortError"], "Pi turn was aborted")
}

/// The adapter was retired under a turn that had not finished. Whatever it produced so far is not an answer.
fn destroyed_turn_error() -> JsError {
    incomplete("Pi adapter was destroyed before the turn finished", Incomplete::INTERRUPTED)
}

fn destroyed_error() -> JsError {
    JsError::new("Pi adapter has been destroyed")
}

fn is_thinking_level(value: &str) -> bool {
    PI_THINKING_LEVELS.contains(&value)
}

/// The Host's canonical form: no whitespace, so the settings-error reader can take the identity whole, and the same value the Bot setting shows.
fn model_label(model: &PiModelRef) -> String {
    encode_pi_model(&model.provider, &model.model_id)
}

fn command(kind: &str) -> Value {
    tb_js::json!({ "type": kind })
}

fn timeout(ms: u64) -> PiRequestOptions {
    PiRequestOptions::timeout(ms)
}

/// The levels Pi offers for the model it runs now.
fn thinking_levels(reply: &Value) -> Vec<String> {
    reply.arr_prop("levels").into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

/// A second process making a fork, from before it is spawned until it has exited.
struct HistoryHelper {
    /// Cancels one that is still starting.
    starting: AbortController,
    work: Promise<()>,
}

type Listener = Rc<dyn Fn(&PiNativeEvent)>;

pub(crate) struct Adapter {
    options: PiRpcAdapterOptions,
    store: PiSessionStore,
    workers: Registry<Rc<Worker>>,
    starting: Registry<Rc<Startup>>,
    session_restarts: EngineSessionRestarts,
    /// Second processes making a fork. They belong to no session of this
    /// adapter, so nothing else would wait for or end them.
    history_helpers: Registry<Rc<HistoryHelper>>,
    history_helper_clients: RefCell<Vec<PiRpcClient>>,
    /// Title processes, from before they are spawned. They belong to no session, so `destroy` ends them itself.
    titles: Registry<Promise<PiTitleProcess>>,
    subscribers: RefCell<Vec<(String, u64, Listener)>>,
    next_subscriber: Cell<u64>,
    /// Session-scoped tool approvals, oldest first. Memory only: a Host restart asks again.
    grants: RefCell<std::collections::HashMap<String, Vec<String>>>,
    turn_runtime_limit_ms: Option<u64>,
    inactivity_timeout_ms: Option<u64>,
    cancel_grace_ms: u64,
    idle_worker_ttl_ms: u64,
    sweep_timer: RefCell<Option<Timer>>,
    /// The sweep in progress: one at a time, however long its closes take.
    sweeping: RefCell<Option<Promise<()>>>,
    bridge_extension_path: Option<String>,
    destroyed: Cell<bool>,
    /// Aborted by `destroy`: a start still waiting on Pi stops waiting, so destroy does not wait out its deadlines.
    retiring: AbortController,
    quota_revision: String,
}

#[derive(Clone)]
pub struct PiRpcAdapter(Rc<Adapter>);

impl PiRpcAdapter {
    pub fn new(options: PiRpcAdapterOptions) -> Self {
        let home_dir = Some(path::home());
        let store = PiSessionStore::new(PiSessionStoreOptions { state_dir: options.state_dir.clone(), child_env: options.child_env.clone(), home_dir });
        let interval = options.idle_sweep_interval_ms.unwrap_or(60_000);
        let adapter = Rc::new(Adapter {
            store,
            workers: Registry::default(),
            starting: Registry::default(),
            session_restarts: EngineSessionRestarts::new(),
            history_helpers: Registry::default(),
            history_helper_clients: RefCell::default(),
            titles: Registry::default(),
            subscribers: RefCell::default(),
            next_subscriber: Cell::new(0),
            grants: RefCell::default(),
            turn_runtime_limit_ms: options.turn_timeout_ms.unwrap_or(Some(ENGINE_DEFAULT_TURN_TIMEOUT_MS)),
            inactivity_timeout_ms: options.inactivity_timeout_ms.unwrap_or(Some(ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS)),
            cancel_grace_ms: options.cancel_grace_ms.unwrap_or(10_000),
            idle_worker_ttl_ms: options.idle_worker_ttl_ms.unwrap_or(15 * 60_000),
            sweep_timer: RefCell::default(),
            sweeping: RefCell::default(),
            bridge_extension_path: options.bridge_extension_path.clone().unwrap_or_else(|| Some(resolve_pi_bridge_extension_path())),
            destroyed: Cell::new(false),
            retiring: AbortController::new(),
            quota_revision: hash::uuid(),
            options,
        });
        if interval > 0 {
            let owner = Rc::downgrade(&adapter);
            *adapter.sweep_timer.borrow_mut() = Some(set_interval(interval, move || {
                if let Some(adapter) = owner.upgrade() {
                    drop(adapter.sweep_idle_workers());
                }
            }));
        }
        Self(adapter)
    }

    /// Pi-native session controls (`piNative`).
    pub fn native(&self) -> Rc<dyn PiNativeControls> {
        self.0.native_controls()
    }

    /// Closes the workers idle past their time. The timer calls this; tests may too.
    pub fn sweep_idle_workers(&self) -> Promise<()> {
        self.0.sweep_idle_workers()
    }
}

impl Adapter {
    fn native_controls(self: &Rc<Self>) -> Rc<dyn PiNativeControls> {
        Rc::new(NativeControls { adapter: self.clone(), on_user_bash: None })
    }

    fn assert_usable(&self) -> Res {
        if self.destroyed.get() { Err(destroyed_error()) } else { Ok(()) }
    }

    async fn validate_external_session(self: &Rc<Self>, session_id: &str, workspace_override: Option<&str>) -> Res<ExternalSession> {
        self.assert_usable()?;
        let cwd = self.resolve_workspace(workspace_override).await?;
        let another = || JsError::new(format!("Pi session {session_id} belongs to another workspace"));
        if let Some(live) = self.workers.get(session_id).filter(|live| !live.closed.get()) {
            if !same_workspace(&live.cwd, &cwd) {
                return Err(another());
            }
            let title = live.state.borrow().session_name.clone();
            return Ok(ExternalSession { session_id: session_id.to_owned(), cwd: live.cwd.clone(), title, updated_at: None });
        }
        let Some(file) = self.store.find(session_id, Some(&cwd)).await? else { bail!("Pi session {session_id} was not found for this workspace") };
        if !same_workspace(&file.cwd, &cwd) {
            return Err(another());
        }
        if file.is_native() {
            self.store.update_record(session_id, vec![("externalPath", Some(file.path.as_str().into()))]).await?;
        }
        Ok(ExternalSession { session_id: session_id.to_owned(), cwd: file.cwd, title: file.name, updated_at: Some(file.updated_at) })
    }

    async fn list_external_sessions(self: &Rc<Self>, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        self.assert_usable()?;
        let cwd = self.resolve_workspace(cwd).await?;
        let sessions = self.store.list(&cwd, limit.filter(|limit| *limit > 0)).await;
        let described = sessions.into_iter().map(|session| ExternalSession {
            session_id: session.session_id,
            cwd: session.cwd,
            title: session.name,
            updated_at: Some(session.updated_at),
        });
        Ok(described.collect())
    }

    async fn get_context_usage(self: &Rc<Self>, session_id: &str, workspace_override: Option<&str>, passive: bool) -> Res<Option<ContextUsage>> {
        self.assert_usable()?;
        async fn read(worker: &Worker) -> Res<Option<ContextUsage>> {
            let stats = worker.client.request(command("get_session_stats"), PiRequestOptions::default()).await?;
            let Some(context) = stats.prop("contextUsage").filter(|context| !context.is_null()) else { return Ok(None) };
            let count = |key: &str| context.f64_prop(key).map(|value| value as u64);
            Ok(Some(ContextUsage { pressure_tokens: count("tokens"), context_window: count("contextWindow"), ..ContextUsage::default() }))
        }
        if passive {
            // A reading for display asks only a process that is already running, does not count as using it,
            // and has no answer when that process cannot give one (it may be ending).
            let Some(live) = self.workers.get(session_id).filter(|live| live.is_live()) else { return Ok(None) };
            return Ok(read(&live).await.unwrap_or(None));
        }
        let cwd = self.resolve_workspace(workspace_override).await?;
        let worker = self.ensure_worker(session_id, &cwd, None).await?;
        worker.touch("a context usage read");
        read(&worker).await
    }

    async fn destroy(self: &Rc<Self>) -> Res {
        if self.destroyed.replace(true) {
            return Ok(());
        }
        self.retiring.abort();
        *self.sweep_timer.borrow_mut() = None;
        self.end_titles().await;
        // A start in flight sees `destroyed` and closes what it created; wait so no process outlives the adapter.
        for startup in self.starting.values() {
            let _ = startup.work.promise().await;
        }
        // A fork in a second process is cut short: its caller reports an unknown outcome and writes nothing more.
        // One still starting is cancelled; one that started is ended the way a worker is.
        for helper in self.history_helpers.values() {
            helper.starting.abort_with(destroyed_error());
        }
        let clients = self.history_helper_clients.borrow().clone();
        futures_util::future::join_all(clients.iter().map(|client| client.close(Some(3_000)))).await;
        for helper in self.history_helpers.values() {
            let _ = helper.work.clone().await;
        }
        let workers = self.workers.take();
        // Ending a process under a running turn is not that turn finishing: what it streamed so far is not an answer.
        for worker in &workers {
            if let Some(turn) = worker.turn() {
                turn.done.reject(destroyed_turn_error());
            }
        }
        futures_util::future::join_all(workers.iter().map(|worker| self.close_worker(worker, 3_000))).await;
        Ok(())
    }

    fn log(&self, line: &str) {
        match &self.options.log {
            Some(log) => log(line),
            None => tb_js::warn!("{line}"),
        }
    }
}

fn same_workspace(left: &str, right: &str) -> bool {
    crate::pi_session_store::same_pi_workspace(left, right)
}

#[async_trait(?Send)]
impl EngineAdapter for PiRpcAdapter {
    fn supports(&self, method: Method) -> bool {
        use Method::*;
        matches!(
            method,
            GetAccountQuota
                | SteerActiveTurn
                | ValidateExternalSession
                | ListExternalSessions
                | GetContextUsage
                | GetHistoryState
                | ForkHistory
                | RestartSession
                | OpenTitleSession
                | Method::PiLiveSession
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

    fn steer_model_accepts_images(&self, session_id: &str) -> bool {
        self.0.workers.get(session_id).is_some_and(|worker| worker.is_live() && worker.state.borrow().accepts_images())
    }

    fn supports_session_steering(&self, session_id: &str) -> Option<bool> {
        Some(self.0.workers.get(session_id).is_some_and(|worker| worker.is_live()))
    }

    fn has_pending_native_work(&self) -> bool {
        let busy = |worker: &Rc<Worker>| {
            let state = worker.state.borrow();
            !worker.closed.get() && (worker.turn().is_some() || state.is_streaming || state.is_compacting)
        };
        !self.0.starting.is_empty() || !self.0.history_helpers.is_empty() || self.0.workers.values().iter().any(busy)
    }

    /// Pi accepts a Host-chosen session id (`--session-id`), so the real native id exists before the first message.
    async fn create_session(&self, _chat_id: i64) -> Res<String> {
        self.0.assert_usable()?;
        Ok(hash::uuid())
    }

    async fn send_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        let (adapter, session_id) = (self.0.clone(), session_id.to_owned());
        detached(async move { adapter.send_user_message(&session_id, input).await }).await
    }

    /// Pi 1.6.x exposes only local session token/cost stats (`get_session_stats`) and no provider account
    /// quota RPC; report `mode_not_supported` explicitly rather than "not yet implemented".
    async fn get_account_quota(&self, _options: QuotaOptions) -> Res<QuotaResult> {
        Ok(QuotaResult {
            revision: self.0.quota_revision.clone(),
            snapshot: unavailable_quota(Engine::Pi, "mode_not_supported", time::now_ms(), "other"),
            proof: None,
        })
    }

    async fn steer_active_turn(&self, session_id: &str, input: SteerInput) -> Res<bool> {
        let (adapter, session_id) = (self.0.clone(), session_id.to_owned());
        detached(async move { adapter.steer_active_turn(&session_id, input).await }).await
    }

    async fn validate_external_session(&self, session_id: &str, workspace_override: Option<&str>) -> Res<Option<ExternalSession>> {
        self.0.validate_external_session(session_id, workspace_override).await.map(Some)
    }

    async fn list_external_sessions(&self, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        self.0.list_external_sessions(cwd, limit).await
    }

    async fn get_context_usage(&self, session_id: &str, workspace_override: Option<&str>, passive: bool) -> Res<Option<ContextUsage>> {
        self.0.get_context_usage(session_id, workspace_override, passive).await
    }

    async fn get_history_state(&self, session_id: &str, input: HistoryStateInput) -> Res<HistoryState> {
        Ok(self.0.get_history_state(session_id, input).await)
    }

    async fn fork_history(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        let (adapter, session_id) = (self.0.clone(), session_id.to_owned());
        detached(async move { Ok(adapter.fork_history(&session_id, input).await) }).await
    }

    async fn restart_session(&self, session_id: &str, options: RestartOptions) -> Res<RestartOutcome> {
        let (adapter, session_id) = (self.0.clone(), session_id.to_owned());
        detached(async move { adapter.restart_session(&session_id, options).await }).await
    }

    fn session_restart_pending(&self, session_id: &str) -> Option<Promise<()>> {
        self.0.session_restarts.exiting(session_id)
    }

    fn pi_live_session(&self, session_id: &str) -> Option<Rc<dyn PiLiveSession>> {
        self.0.live_session(session_id)
    }

    /// A title is a Pi process of its own with nothing loaded (`pi_title`), never this session's worker.
    fn title_capability(&self) -> bool {
        true
    }

    async fn open_title_session(&self, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        let adapter = self.0.clone();
        detached(async move { adapter.open_title_session(input).await }).await
    }

    async fn destroy(&self) -> Res {
        let adapter = self.0.clone();
        detached(async move { adapter.destroy().await }).await
    }
}

fn locale_or_en(locale: Option<Locale>) -> Locale {
    locale.unwrap_or(Locale::En)
}
