//! The omp process of a conversation: starting, sharing, idling and closing.
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use tb_config::instance_config::{ReadOptions, read_validated_config_file};
use tb_engine_api::SpeedTier;
use tb_engine_kit::engine_children::EngineChildren;
use tb_engine_kit::paths::HOST;
use tb_js::json::ValueExt;
use tb_js::{AbortSignal, JsError, Promise, Res, Value};
use tb_protocol::speed::normalize_omp_service_tier;

use super::types::{ActiveOmpTurn, OmpWorker, Worker, drop_pending_steers};
use super::wire::{omp_state_model, omp_thinking_selector};
use super::*;
use crate::omp_bridge_host::{OmpBridgeApproveRequest, OmpBridgeDecision, open_omp_bridge_endpoint};
use crate::omp_rpc_client::{OmpExit, OmpRpcClient, OmpRpcClientOptions};
use tb_engine_pi::pi_session_store::canonical_pi_workspace_path;

const WINDOWS: bool = cfg!(windows);

fn omp_workspace_identity(cwd: &str) -> String {
    let physical = canonical_pi_workspace_path(cwd);
    if WINDOWS { physical.to_lowercase() } else { physical }
}

/// `path.resolve(a) === path.resolve(b)`
pub fn is_same_file(a: &str, b: &str) -> bool {
    HOST.resolve(&[a]) == HOST.resolve(&[b])
}

/// Why the turn, the goal watch and the side questions of a worker end.
struct Endings<'a> {
    turn: &'a dyn Fn(&ActiveOmpTurn) -> JsError,
    watch: JsError,
    aside: JsError,
}

/// Counts a message turn off when it ends in any way.
pub struct HeldWorker(pub Option<Worker>);

impl Drop for HeldWorker {
    fn drop(&mut self) {
        if let Some(worker) = &self.0 {
            worker.message_turns.set(worker.message_turns.get() - 1);
        }
    }
}

/// What a worker that is still starting has opened so far.
#[derive(Default)]
struct Startup {
    worker: Option<Worker>,
    endpoint: Option<OmpBridgeEndpoint>,
    client: Option<OmpRpcClient>,
}

impl Startup {
    async fn discard(self) {
        if let Some(worker) = self.worker {
            worker.closed.set(true);
        }
        if let Some(endpoint) = self.endpoint {
            endpoint.dispose();
        }
        if let Some(client) = self.client
            && client.close().await.is_err()
        {
            client.terminate();
        }
    }
}

struct StartRequest {
    session_key: String,
    cwd: String,
    workspace_identity: String,
    signal: Option<AbortSignal>,
    /// Aborts with `signal` and when the adapter is destroyed.
    start_signal: AbortSignal,
    conversation_key: Option<String>,
    extra_workspaces: Vec<String>,
    pursues_goals: bool,
}

impl OmpRpcAdapter {
    fn unregister(&self, worker: &Worker) {
        let mut workers = self.0.workers.borrow_mut();
        if workers.get(&worker.session_key).is_some_and(|current| Rc::ptr_eq(current, worker)) {
            let removed = workers.shift_remove(&worker.session_key);
            drop(workers);
            drop(removed);
        }
    }

    /// Everything that waits for a process which is gone or about to go.
    fn end_worker(&self, worker: &Worker, endings: Endings) {
        self.unregister(worker);
        let waiting: Vec<_> = worker.host_tool_calls.take().into_values().chain(worker.pending_ui.take().into_values()).collect();
        waiting.iter().for_each(|waiting| waiting.abort());
        if let Some(turn) = worker.unsettled_turn() {
            drop_pending_steers(&turn.pending_steers, "engine_exit", None);
            turn.clear_timers();
            turn.abort_scope.abort();
            turn.settled.set(true);
            worker.active_turn.take();
            turn.reject(errors::with_failed_turn_usage((endings.turn)(&turn), turn.usage.borrow().as_ref()));
        }
        if let Some(watcher) = worker.unsettled_watcher() {
            watcher.settled.set(true);
            worker.goal_watcher.take();
            watcher.finish(Err(endings.watch), "engine_exit");
        }
        let asides = worker.active_btw.take();
        for waiter in asides.into_values() {
            waiter.done.reject(endings.aside.clone());
        }
        worker.buffered_btw_deltas.borrow_mut().clear();
    }

    /// `terminate` ends the process tree at once instead of closing its input first.
    pub(super) fn close_worker(&self, worker: &Worker, close_error: Option<JsError>, terminate: bool) -> Promise<()> {
        let dispose = || worker.endpoint.iter().for_each(OmpBridgeEndpoint::dispose);
        if worker.closed.get() && !worker.client.alive() {
            dispose();
            return Promise::resolved(());
        }
        worker.closed.set(true);
        let error = |message: &str| close_error.clone().unwrap_or_else(|| JsError::new(message));
        self.end_worker(
            worker,
            Endings {
                turn: &|_| error("omp worker closed before turn settled"),
                watch: error("omp worker closed while watching goal"),
                aside: error("omp worker closed during side question"),
            },
        );
        dispose();
        let client = worker.client.clone();
        if terminate {
            client.terminate();
            return Promise::resolved(());
        }
        Promise::start(async move {
            if client.close().await.is_err() {
                client.terminate();
            }
            Ok(())
        })
    }

    fn on_exited(&self, worker: &Worker, exit: &OmpExit) {
        worker.closed.set(true);
        worker.children.end(!exit.expected && exit.code != Some(0));
        worker.endpoint.iter().for_each(OmpBridgeEndpoint::dispose);
        let error = |message: &str| exit.fatal_error.clone().unwrap_or_else(|| JsError::new(message));
        self.end_worker(
            worker,
            Endings {
                turn: &|turn| {
                    if turn.manual_compaction && turn.aborting.get() {
                        interrupted_turn_error(turn)
                    } else {
                        error("omp process exited unexpectedly before turn settled")
                    }
                },
                watch: error("omp process exited while watching goal"),
                aside: error("omp process exited during side question"),
            },
        );
    }

    /// `--add-dir` is fixed per process, so another folder list needs a new one on the same native session.
    async fn release_other_folders(&self, session_key: &str, extra_workspaces: &[String]) -> Res {
        // A process that is still starting belongs to the turn that started it. The caller compares its folders.
        if self.0.starting.borrow().contains_key(session_key) {
            return Ok(());
        }
        let Some(worker) = self.live_worker(session_key).filter(|worker| worker.extra_workspaces != extra_workspaces) else { return Ok(()) };
        if worker.is_in_use() {
            return Err(JsError::new(OMP_FOLDERS_IN_USE));
        }
        self.close_worker(&worker, None, false).await
    }

    /// Two processes cannot keep one session file: omp moves the second one to a new file. An idle holder gives it up first.
    async fn release_session_file(&self, session_key: &str, file: &str) -> Res {
        for worker in self.all_workers() {
            let holds = worker.state().str_prop("sessionFile").is_some_and(|held| !held.is_empty() && is_same_file(held, file));
            if worker.session_key == session_key || worker.closed.get() || !holds {
                continue;
            }
            if worker.is_in_use() {
                return Err(JsError::new(OMP_SESSION_IN_USE));
            }
            self.close_worker(&worker, None, false).await?;
        }
        Ok(())
    }

    pub(super) async fn sweep_idle_workers(self) {
        let ttl = self.0.idle_worker_ttl_ms as i64;
        if self.0.destroyed.get() || ttl <= 0 {
            return;
        }
        let now = tb_js::time::now_ms();
        for worker in self.all_workers() {
            if worker.closed.get() || worker.is_in_use() || now - worker.last_used_at.get() < ttl {
                continue;
            }
            let _ = self.close_worker(&worker, None, false).await;
        }
    }

    /// `extra_workspaces` is only compared for a caller that states its folders.
    fn worker_in_workspace(&self, worker: &Worker, workspace_identity: &str, extra_workspaces: Option<&[String]>) -> Res {
        if extra_workspaces.is_some_and(|folders| worker.extra_workspaces != folders) {
            return Err(JsError::new(OMP_FOLDERS_IN_USE));
        }
        if worker.workspace_identity != workspace_identity || (WINDOWS && omp_workspace_identity(&worker.cwd) != worker.workspace_identity) {
            return Err(JsError::new(OMP_OTHER_WORKSPACE));
        }
        Ok(())
    }

    pub(super) fn requested_cwd(&self, workspace_override: Option<&str>) -> String {
        workspace_override.filter(|path| !path.is_empty()).unwrap_or(&self.0.options.workspace_path).to_owned()
    }

    /// The worker of a session that has one or was saved by an earlier one.
    pub(super) async fn ensure_worker_for_existing_session(
        &self,
        session_id: &str,
        workspace_override: Option<&str>,
        signal: Option<&AbortSignal>,
    ) -> Res<Option<Worker>> {
        if self.0.destroyed.get() {
            return Ok(None);
        }
        if let Some(existing) = self.live_worker(session_id) {
            self.worker_in_workspace(&existing, &omp_workspace_identity(&self.requested_cwd(workspace_override)), None)?;
            return Ok(Some(existing));
        }
        let persisted = self.0.store.resolve_persisted_session_file(session_id).await?;
        if self.0.destroyed.get() || persisted.is_none() {
            return Ok(None);
        }
        self.get_or_start_worker(session_id, workspace_override, signal, None, None, None).await.map(Some)
    }

    /// The same for callers that treat every failure as "no session".
    pub(super) async fn existing_worker(&self, session_id: &str, workspace_override: Option<&str>, signal: Option<&AbortSignal>) -> Option<Worker> {
        self.ensure_worker_for_existing_session(session_id, workspace_override, signal).await.ok().flatten()
    }

    /// A message turn states its exact folders (`[]` for none) and must give
    /// the worker back with a `HeldWorker`. Other callers keep the running process.
    /// `goal_folders` is set for a goal: a process started by this call has these
    /// folders and goes on with the goal by itself.
    pub(super) async fn get_or_start_worker(
        &self,
        session_key: &str,
        workspace_override: Option<&str>,
        signal: Option<&AbortSignal>,
        conversation_key: Option<&str>,
        extra_workspaces: Option<&[String]>,
        goal_folders: Option<&[String]>,
    ) -> Res<Worker> {
        self.assert_not_destroyed()?;
        throw_if_aborted(signal)?;
        if let Some(folders) = extra_workspaces {
            self.release_other_folders(session_key, folders).await?;
        }
        let requested_cwd = self.requested_cwd(workspace_override);
        let workspace_identity = omp_workspace_identity(&requested_cwd);
        // Pin the POSIX launch path itself. Keep the logical path on Windows for
        // native session handling, while fencing it against an altered junction.
        let cwd = if WINDOWS { HOST.resolve(&[&requested_cwd]) } else { workspace_identity.clone() };
        // A message turn counts itself in the same step that hands out the worker, so no other
        // turn can find it idle and close it for a different folder list.
        let acquired = |worker: Worker| -> Res<Worker> {
            self.worker_in_workspace(&worker, &workspace_identity, extra_workspaces)?;
            if extra_workspaces.is_some() {
                worker.message_turns.set(worker.message_turns.get() + 1);
            }
            Ok(worker)
        };
        if let Some(existing) = self.live_worker(session_key) {
            return acquired(existing);
        }
        let retiring = self.0.retiring.signal();
        let wait_signal = match signal {
            Some(signal) => AbortSignal::any([signal.clone(), retiring]),
            None => retiring,
        };
        let inflight = self.0.starting.borrow().get(session_key).cloned();
        if let Some(inflight) = inflight {
            let worker = match until_aborted(inflight, Some(&wait_signal)).await {
                Ok(worker) => worker,
                Err(error) => {
                    self.assert_not_destroyed()?;
                    throw_if_aborted(signal)?;
                    return Err(error);
                }
            };
            self.assert_usable(&worker, signal)?;
            return acquired(worker);
        }

        let request = StartRequest {
            session_key: session_key.to_owned(),
            cwd,
            workspace_identity: workspace_identity.clone(),
            signal: signal.cloned(),
            start_signal: wait_signal,
            conversation_key: conversation_key.map(str::to_owned),
            extra_workspaces: extra_workspaces.or(goal_folders).unwrap_or_default().to_vec(),
            pursues_goals: goal_folders.is_some(),
        };
        let adapter = self.clone();
        let work = Promise::start(async move { adapter.start_worker(request).await });
        self.0.starting.borrow_mut().insert(session_key.to_owned(), work.clone());
        let worker = work.clone().await.and_then(acquired);
        let mut starting = self.0.starting.borrow_mut();
        if starting.get(session_key).is_some_and(|current| current.same(&work)) {
            starting.shift_remove(session_key);
        }
        worker
    }

    async fn start_worker(self, request: StartRequest) -> Res<Worker> {
        let mut startup = Startup::default();
        match self.launch(&request, &mut startup).await {
            Ok(worker) => Ok(worker),
            Err(error) => {
                startup.discard().await;
                self.assert_starting(&request)?;
                Err(error)
            }
        }
    }

    fn assert_starting(&self, request: &StartRequest) -> Res {
        self.assert_not_destroyed()?;
        throw_if_aborted(request.signal.as_ref())
    }

    /// Opens the approval bridge. The process starts without one when that
    /// fails; normal mode then fails closed in `apply_gate`.
    async fn open_bridge(&self, request: &StartRequest, worker: Rc<RefCell<Weak<OmpWorker>>>) -> Res<Option<OmpBridgeEndpoint>> {
        let options = &self.0.options;
        let adapter = self.clone();
        let handler = Rc::new(move |approval: OmpBridgeApproveRequest, signal: AbortSignal| -> LocalFuture<'static, Res<OmpBridgeDecision>> {
            let (adapter, worker) = (adapter.clone(), worker.borrow().upgrade());
            Box::pin(async move {
                match worker {
                    Some(worker) => {
                        let command = approval.input.str_prop("command").map(|_| approval.tool_call_id.clone());
                        let decision = adapter.request_tool_approval(&worker, approval, signal).await;
                        if let Some(id) = command.filter(|_| decision.allow) {
                            worker.children.started(&id, false);
                        }
                        Ok(decision)
                    }
                    None => Ok(OmpBridgeDecision { allow: false, reason: Some("The omp session is still starting.".to_owned()) }),
                }
            })
        });
        let input = OpenOmpBridge { state_dir: options.state_dir.clone(), initial_gate: Some(true), handler: Some(handler), ..OpenOmpBridge::default() };
        let opening = Promise::start(match &options.open_bridge_fn {
            Some(open) => open(input),
            None => Box::pin(open_omp_bridge_endpoint(input)),
        });
        let abandoned = Rc::new(Cell::new(false));
        // If the bridge opens after the start signal aborted or failed, dispose immediately so no socket leaks.
        let (late, is_abandoned) = (opening.clone(), abandoned.clone());
        tb_js::spawn(async move {
            if let Ok(endpoint) = late.await
                && is_abandoned.get()
            {
                endpoint.dispose();
            }
        });
        match until_aborted(opening.clone(), Some(&request.start_signal)).await {
            Ok(endpoint) => Ok(Some(endpoint)),
            Err(error) => {
                abandoned.set(true);
                if let Some(Ok(endpoint)) = opening.peek() {
                    endpoint.dispose();
                }
                if self.0.destroyed.get() || is_aborted(request.signal.as_ref()) { Err(error) } else { Ok(None) }
            }
        }
    }

    async fn launch(&self, request: &StartRequest, startup: &mut Startup) -> Res<Worker> {
        let StartRequest { session_key, cwd, workspace_identity, start_signal, extra_workspaces, .. } = request;
        let options = &self.0.options;
        let store = &self.0.store;
        let start_signal = Some(start_signal);
        self.assert_starting(request)?;
        let session_dir = store.session_dir_for(session_key);
        let directory = session_dir.clone();
        until_aborted(async move { tb_js::fs::mkdir_all(&directory, None).await }, start_signal).await?;
        self.assert_starting(request)?;

        let mut extra_args: Vec<String> = extra_workspaces.iter().map(|folder| format!("--add-dir={folder}")).collect();
        let mut env = options.child_env.clone();

        // Resolve conversation-scoped persisted speed tier (with Bot-default fallback).
        // Never pass --service-tier when unset so untouched sessions and older CLIs keep defaults.
        let saved_tier = |key: String| {
            let store = store.clone();
            let read = async move {
                let record = store.get_record(&key).await?;
                Ok(record.and_then(|record| SpeedTier::from_name(record.service_tier().filter(|tier| !tier.is_empty())?)))
            };
            until_aborted(read, start_signal)
        };
        let session_tier = saved_tier(session_key.clone()).await?;
        let mut launch_tier = session_tier;
        if launch_tier.is_none()
            && let Some(key) = request.conversation_key.as_ref().filter(|key| !key.is_empty() && *key != session_key)
        {
            launch_tier = saved_tier(key.clone()).await?;
        }
        if launch_tier.is_none()
            && let Some(config_path) = options.config_path.clone().filter(|path| !path.is_empty())
        {
            let read = async move { read_validated_config_file(&config_path, ReadOptions::execution()).await };
            let config = until_aborted(read, start_signal).await?;
            launch_tier = normalize_omp_service_tier(config.get("ompServiceTier"));
        }
        if let Some(tier) = launch_tier {
            extra_args.push(format!("--service-tier={}", if tier == SpeedTier::Default { "none" } else { tier.as_str() }));
        }
        self.assert_starting(request)?;
        if request.pursues_goals {
            let goal_config = HOST.join(&[store.root_dir(), "goal.yml"]);
            let path = goal_config.clone();
            until_aborted(async move { tb_js::fs::write(&path, OMP_GOAL_CONFIG, Some(0o600), tb_js::fs::Flag::Replace).await }, start_signal).await?;
            extra_args.extend(["--config".to_owned(), goal_config]);
        }
        self.assert_starting(request)?;

        let bound = Rc::new(RefCell::new(Weak::new()));
        if self.0.bridge_extension_path.is_some() || options.open_bridge_fn.is_some() {
            startup.endpoint = self.open_bridge(request, bound.clone()).await?;
            if let Some(endpoint) = &startup.endpoint {
                env.assign(endpoint.env());
                if let Some(extension) = self.0.bridge_extension_path.as_deref().filter(|path| !path.is_empty()) {
                    extra_args.extend(["--extension".to_owned(), extension.to_owned()]);
                }
            }
        }
        self.assert_starting(request)?;
        if WINDOWS && omp_workspace_identity(cwd) != *workspace_identity {
            return Err(JsError::new(OMP_OTHER_WORKSPACE));
        }

        let client = OmpRpcClient::start(OmpRpcClientOptions {
            launch: options.launch.clone(),
            cwd: cwd.clone(),
            env,
            mode: Some("rpc-ui"),
            args: extra_args,
            startup_timeout_ms: options.startup_timeout_ms,
            signal: start_signal.cloned(),
            on_event: None,
            spawn_fn: options.spawn_fn.clone(),
            kill_process_tree_fn: options.kill_process_tree_fn.clone(),
        })
        .await?;
        startup.client = Some(client.clone());
        self.assert_starting(request)?;

        let initial_state = until_aborted(client.get_state(None), start_signal).await?;
        self.assert_starting(request)?;

        let worker: Worker = Rc::new(OmpWorker {
            session_key: session_key.clone(),
            session_dir: session_dir.clone(),
            cwd: cwd.clone(),
            workspace_identity: workspace_identity.clone(),
            extra_workspaces: extra_workspaces.clone(),
            pursues_goals: request.pursues_goals,
            message_turns: Cell::new(0),
            client: client.clone(),
            children: EngineChildren::of_own_shell(client.pid()),
            endpoint: startup.endpoint.clone(),
            gate: Cell::new(None),
            bridge_host_tools: RefCell::default(),
            state: RefCell::new(initial_state),
            initial_model: RefCell::default(),
            initial_thinking_level: RefCell::default(),
            active_speed_tier: Cell::new(None),
            launch_speed_pending: Cell::new(false),
            builtin_commands: RefCell::default(),
            startup_commands: RefCell::default(),
            terminal_commands: RefCell::default(),
            applied_model_override: Cell::new(false),
            applied_effort_override: Cell::new(false),
            subagents: RefCell::default(),
            pending_btw_operations: Cell::new(0),
            active_btw: RefCell::default(),
            buffered_btw_deltas: RefCell::default(),
            completed_btw: RefCell::default(),
            host_tool_calls: RefCell::default(),
            pending_ui: RefCell::default(),
            registered_host_tools_key: RefCell::default(),
            active_app_tools: RefCell::default(),
            active_turn: RefCell::default(),
            goal_watcher: RefCell::default(),
            compaction: RefCell::default(),
            last_used_at: Cell::new(tb_js::time::now_ms()),
            closed: Cell::new(false),
        });
        *bound.borrow_mut() = Rc::downgrade(&worker);
        startup.worker = Some(worker.clone());

        // Subscribe to native OMP subagents and enable structured ask dialogs.
        until_aborted(quiet(client.set_subagent_subscription("events")), start_signal).await?;
        self.assert_starting(request)?;
        until_aborted(quiet(client.set_ask_dialog(true)), start_signal).await?;
        self.assert_starting(request)?;

        // Keep the worker on the requested file or the conversation's own directory.
        let (saved, key) = (store.clone(), session_key.clone());
        let bound_path = until_aborted(async move { saved.resolve_persisted_session_file(&key).await }, start_signal).await?;
        self.assert_starting(request)?;
        if let Some(path) = &bound_path {
            self.release_session_file(session_key, path).await?;
            self.assert_starting(request)?;
        }
        let binding = match &bound_path {
            Some(path) => until_aborted(client.switch_session(path), start_signal).await?,
            None => until_aborted(client.open_session(&session_dir), start_signal).await?,
        };
        self.assert_starting(request)?;
        if is_cancelled(&binding) {
            return Err(JsError::new("omp cancelled opening the conversation session"));
        }

        let state = until_aborted(client.get_state(None), start_signal).await?;
        worker.set_state(state.clone());
        self.assert_starting(request)?;
        let session_file = state.str_prop("sessionFile").filter(|file| !file.is_empty());
        if bound_path.is_some_and(|path| !session_file.is_some_and(|file| is_same_file(file, &path))) {
            return Err(JsError::new("omp did not open the requested conversation session"));
        }
        let tier = launch_tier.map(|tier| Value::from(tier.as_str()));
        let patch = match session_file {
            Some(file) => {
                let mut patch = vec![("sessionFile", Some(Value::from(file))), ("cwd", Some(Value::from(cwd.as_str())))];
                patch.extend(tier.map(|tier| ("serviceTier", Some(tier))));
                Some(patch)
            }
            None if session_tier.is_none() => tier.map(|tier| vec![("serviceTier", Some(tier))]),
            None => None,
        };
        if let Some(patch) = patch {
            let (saved, key) = (store.clone(), session_key.clone());
            until_aborted(quiet(async move { saved.set_record(&key, patch).await }), start_signal).await?;
            self.assert_starting(request)?;
        }
        if launch_tier.is_some() {
            worker.active_speed_tier.set(launch_tier);
            worker.launch_speed_pending.set(true);
        }
        if !client.alive() {
            return Err(JsError::new("omp process exited during startup"));
        }
        *worker.initial_model.borrow_mut() = omp_state_model(&state).map(|(provider, id)| (provider.to_owned(), id.to_owned()));
        *worker.initial_thinking_level.borrow_mut() = Some(omp_thinking_selector(&state).to_owned());

        self.listen(&worker);
        let (adapter, gone, exited) = (self.clone(), worker.clone(), client.exited());
        tb_js::spawn(async move {
            if let Ok(exit) = exited.await {
                adapter.on_exited(&gone, &exit);
            }
        });

        // Final synchronous check right before registering so destroy() can never race past registration.
        self.assert_starting(request)?;
        self.worker_in_workspace(&worker, workspace_identity, None)?;
        self.0.workers.borrow_mut().insert(session_key.clone(), worker.clone());
        let (adapter, asking, commands) = (self.clone(), worker.clone(), client.get_available_commands(None));
        *worker.startup_commands.borrow_mut() = Some(Promise::start(async move {
            if let Ok(answer) = commands.await
                && !adapter.0.destroyed.get()
                && !asking.closed.get()
            {
                asking.set_builtin_commands(answer.arr_prop("commands"));
                adapter.update_advertised_commands(answer.arr_prop("commands"));
            }
            Ok(())
        }));
        Ok(worker)
    }

    fn listen(&self, worker: &Worker) {
        let client = &worker.client;
        macro_rules! on {
            ($register:ident, |$adapter:ident, $worker:ident, $frame:ident| $handle:expr) => {{
                let ($adapter, $worker) = (self.clone(), worker.clone());
                client.$register(move |$frame: &Value| $handle);
            }};
        }
        on!(on_event, |adapter, worker, event| adapter.handle_event(&worker, event));
        on!(on_prompt_result, |adapter, worker, frame| adapter.handle_prompt_result(&worker, frame));
        on!(on_session_settled, |adapter, worker, _frame| adapter.handle_session_settled(&worker));
        on!(on_queue_update, |adapter, worker, _frame| adapter.note_turn_activity(&worker));
        on!(on_subagent_lifecycle, |adapter, worker, frame| adapter.handle_subagent_lifecycle(&worker, frame));
        on!(on_subagent_progress, |adapter, worker, frame| adapter.handle_subagent_progress(&worker, frame));
        on!(on_subagent_event, |adapter, worker, frame| adapter.handle_subagent_event(&worker, frame));
        on!(on_btw_record, |adapter, worker, frame| adapter.handle_btw_record(&worker, frame));
        on!(on_btw_delta, |adapter, worker, frame| adapter.handle_btw_delta(&worker, frame));
        on!(on_extension_ui, |adapter, worker, request| tb_js::spawn(adapter.clone().handle_extension_ui(worker.clone(), request.clone())));
        on!(on_commands_update, |adapter, worker, frame| {
            worker.set_builtin_commands(frame.arr_prop("commands"));
            adapter.update_advertised_commands(frame.arr_prop("commands"));
        });
        on!(on_host_tool_call, |adapter, worker, frame| tb_js::spawn(adapter.clone().handle_host_tool_call(worker.clone(), frame.clone())));
        on!(on_host_tool_cancel, |adapter, worker, frame| adapter.handle_host_tool_cancel(&worker, frame));
        on!(on_goal_updated, |adapter, worker, frame| adapter.handle_goal_updated(&worker, frame));
    }
}

impl OmpWorker {
    pub fn is_in_use(&self) -> bool {
        self.message_turns.get() > 0
            || self.active_turn.borrow().is_some()
            || self.goal_watcher.borrow().is_some()
            || self.has_pending_aside()
            || self.has_pending_ui()
            || self.has_running_subagent()
    }
}

/// `answer.cancelled`
pub fn is_cancelled(answer: &Value) -> bool {
    answer.prop("cancelled").is_some_and(ValueExt::truthy)
}

/// `promise.catch(() => undefined)`
async fn quiet<T>(work: impl Future<Output = Res<T>>) -> Res {
    let _ = work.await;
    Ok(())
}
