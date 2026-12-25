//! Starting, replacing and ending the Pi process of a session.
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use tb_config::instance_config::{ReadOptions, read_validated_config_file};
use tb_engine_api::errors::{Incomplete, incomplete};
use tb_engine_api::{RestartOptions, RestartOutcome};
use tb_engine_kit::engine_session_restart::{RestartProcess, Step};
use tb_engine_kit::turn_cancellation::APP_STOP_PROCESS_GRACE_MS;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::time::{now_ms, sleep};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, bail, fs, path, spawn};

use super::approvals::BridgeHandler;
use super::state::{PiState, Startup, Worker};
use super::{Adapter, NOTICE_BACKLOG_LIMIT, abort_error, command, destroyed_error, same_workspace, until_aborted};
use crate::pi_bridge_host::{PiBridgeConnection, PiBridgeEndpoint, PiBridgeEndpointOptions, PiBridgeEvent, open_pi_bridge_endpoint};
use crate::pi_rpc_client::{PI_STARTUP, PiExit, PiRequestOptions, PiRpcClient, PiRpcClientOptions, is_pi_dialog, pi_exit_of, pi_startup_error};
use crate::pi_rpc_protocol::{PiExtensionUiRequest, PiExtensionUiResponse, PiSessionEvent, sanitize_pi_error_text};
use crate::pi_search_mcp::pi_managed_search_server;
use crate::pi_session_store::{is_safe_pi_session_id, pi_workspace_cwd};
use tb_config::pi_models::decode_pi_model;

/// The worker a new process will belong to, and what it reported before that worker existed.
#[derive(Default)]
pub(super) struct Slot {
    worker: RefCell<Weak<Worker>>,
    events: RefCell<Vec<PiBridgeEvent>>,
    ui: RefCell<Vec<PiExtensionUiRequest>>,
    errors: RefCell<Vec<PiSessionEvent>>,
}

impl Slot {
    /// Alive as long as its process is: the task that waits for the exit holds it.
    pub fn worker(&self) -> Option<Rc<Worker>> {
        self.worker.borrow().upgrade()
    }

    pub fn keep_event(&self, event: PiBridgeEvent) {
        self.events.borrow_mut().push(event);
    }
}

/// What a start has created so far.
#[derive(Default)]
struct Created {
    client: Option<PiRpcClient>,
    bridge: Option<PiBridgeConnection>,
    endpoint: Option<PiBridgeEndpoint>,
}

impl Created {
    fn discard(&self) {
        if let Some(client) = &self.client {
            client.terminate();
        }
        if let Some(bridge) = &self.bridge {
            bridge.close();
        }
        if let Some(endpoint) = &self.endpoint {
            endpoint.dispose();
        }
    }
}

fn startup_message(reason: &str, exit: Option<&PiExit>) -> String {
    match reason {
        "spawn" => "Pi could not be started. Check that Pi is installed and that the configured executable path is correct.".to_owned(),
        "timeout" => "Pi did not become ready in time.".to_owned(),
        _ => {
            let detail = sanitize_pi_error_text(exit.map_or("", |exit| &exit.stderr_tail), 400);
            if detail.is_empty() { "Pi exited during startup".to_owned() } else { format!("Pi exited during startup: {detail}") }
        }
    }
}

impl Adapter {
    pub(super) async fn resolve_workspace(&self, workspace: Option<&str>) -> Res<String> {
        if let Some(workspace) = workspace {
            return Ok(pi_workspace_cwd(workspace));
        }
        // Control calls such as /resume and /context have no turn-supplied override.
        // Read the current Bot configuration, just as ordinary messages do, rather
        // than using the factory's fallback directory after the workspace changes.
        if let Some(config_path) = self.options.config_path.as_deref().filter(|path| !path.is_empty()) {
            let config = read_validated_config_file(config_path, ReadOptions::execution()).await?;
            let configured = config.get("workspacePath").and_then(|path| path.as_str()).map(trim).filter(|path| !path.is_empty());
            let resumed = || config.get("resume")?.str_prop("workspacePath").filter(|path| !path.is_empty());
            if let Some(workspace) = configured.or_else(resumed) {
                return Ok(pi_workspace_cwd(workspace));
            }
        }
        Ok(pi_workspace_cwd(&self.options.workspace_path))
    }

    pub(super) fn ensure_worker(self: &Rc<Self>, session_id: &str, cwd: &str, signal: Option<&AbortSignal>) -> Promise<Rc<Worker>> {
        if self.destroyed.get() {
            return Promise::rejected(destroyed_error());
        }
        if !is_safe_pi_session_id(session_id) {
            return Promise::rejected(JsError::new("Invalid Pi session id"));
        }
        if self.session_restarts.exiting(session_id).is_some() {
            return Promise::rejected(JsError::new("Pi's old process is still exiting"));
        }
        let elsewhere = format!("Pi session {session_id} is open in another workspace");
        if let Some(live) = self.workers.get(session_id).filter(|live| live.is_live()) {
            if !same_workspace(&live.cwd, cwd) {
                return Promise::rejected(JsError::new(elsewhere));
            }
            live.last_used_at.set(now_ms());
            return Promise::resolved(live);
        }
        if let Some(pending) = self.starting.get(session_id) {
            let (work, cwd) = (pending.work.promise(), cwd.to_owned());
            return Promise::start(async move {
                let worker = work.await?;
                if same_workspace(&worker.cwd, &cwd) { Ok(worker) } else { Err(JsError::new(elsewhere)) }
            });
        }
        let startup = Rc::new(Startup { controller: AbortController::new(), client: RefCell::default(), work: Deferred::new() });
        self.starting.set(session_id, startup.clone());
        let work = startup.work.promise();
        let (adapter, session_id, cwd, signal) = (self.clone(), session_id.to_owned(), cwd.to_owned(), signal.cloned());
        spawn(async move {
            let started = adapter.start_worker(&session_id, &cwd, signal, &startup).await;
            if adapter.starting.get(&session_id).is_some_and(|current| Rc::ptr_eq(&current, &startup)) {
                adapter.starting.remove(&session_id);
            }
            startup.work.settle(started);
        });
        work
    }

    async fn start_worker(self: &Rc<Self>, session_id: &str, cwd: &str, signal: Option<AbortSignal>, startup: &Rc<Startup>) -> Res<Rc<Worker>> {
        // An ordinary turn stop can leave a handshaken worker for future input.
        // Explicit restart or destruction instead retires it at any setup stage.
        let restart_signal = startup.controller.signal();
        let startup_signal = AbortSignal::any([restart_signal.clone(), self.retiring.signal()]);
        let options = &self.options;
        self.store.ensure_dirs().await?;
        fs::mkdir_all(cwd, None).await?;
        let cwd = pi_workspace_cwd(cwd);
        let file = self.store.find(session_id, Some(&cwd)).await?;
        // Resuming by id from another directory makes Pi ask [y/N] on the terminal and read our first command as the answer.
        if file.as_ref().is_some_and(|file| !same_workspace(&file.cwd, &cwd)) {
            bail!("Pi session {session_id} belongs to another workspace");
        }
        let mut args = vec!["--session-dir".to_owned(), self.store.session_dir().to_owned()];
        args.extend(match file {
            Some(file) => ["--session".to_owned(), file.path],
            None => ["--session-id".to_owned(), session_id.to_owned()],
        });
        // The Bot's model scope. `--models` takes a comma-separated list, so a reference containing a comma cannot be passed.
        let scope = self.store.scoped_models().await?;
        let scope = scope.iter().filter_map(|model| decode_pi_model(model)).map(|(provider, model)| format!("{provider}/{model}"));
        let scope: Vec<String> = scope.filter(|reference| !reference.contains(',')).collect();
        if !scope.is_empty() {
            args.extend(["--models".to_owned(), scope.join(",")]);
        }
        let slot = Rc::new(Slot::default());
        let mut created = Created::default();
        if let Some(extension) = self.bridge_extension_path.as_deref().filter(|path| !path.is_empty()) {
            let handler = Rc::new(BridgeHandler { adapter: self.clone(), slot: slot.clone(), cwd: cwd.clone() });
            let input = PiBridgeEndpointOptions::new(options.state_dir.clone(), handler);
            let opened = match &options.open_bridge_fn {
                Some(open) => open(input).await,
                None => open_pi_bridge_endpoint(input).await,
            };
            if let Ok(endpoint) = opened {
                created.endpoint = Some(endpoint);
                args.extend(["-e".to_owned(), extension.to_owned()]);
            }
        }
        let managed_search = match (&created.endpoint, &options.native_search_mcp) {
            (Some(_), Some(plan)) => pi_managed_search_server(plan(), &options.child_env, &cwd, &path::home()).await,
            _ => None,
        };
        let started = async {
            tb_js::abort::check(signal.as_ref())?;
            self.assert_usable()?;
            let mut env = options.child_env.clone();
            for (name, value) in created.endpoint.iter().flat_map(PiBridgeEndpoint::env) {
                env.set(name, value);
            }
            let signal = match &signal {
                Some(signal) => AbortSignal::any([signal.clone(), startup_signal.clone()]),
                None => startup_signal.clone(),
            };
            let spawned = startup.clone();
            let ui_slot = slot.clone();
            let (adapter, event_slot) = (self.clone(), slot.clone());
            PiRpcClient::start(PiRpcClientOptions {
                args,
                signal: Some(signal),
                on_spawned: Some(Box::new(move |client| *spawned.client.borrow_mut() = Some(client.clone()))),
                // Nobody can answer a dialog an extension opens while Pi is still starting; notices are kept for the first turn.
                on_extension_ui: Some(Rc::new(move |request, peer| {
                    if ui_slot.worker().is_some() {
                        return;
                    }
                    if is_pi_dialog(request) {
                        peer.respond_extension_ui(&PiExtensionUiResponse::cancelled(&request.id));
                    } else {
                        ui_slot.ui.borrow_mut().push(request.clone());
                    }
                })),
                on_event: Some(Rc::new(move |event, _| {
                    if let Some(worker) = event_slot.worker() {
                        adapter.handle_event(&worker, event);
                    } else if event.kind() == "extension_error" {
                        let mut errors = event_slot.errors.borrow_mut();
                        errors.push(event.clone());
                        if errors.len() > NOTICE_BACKLOG_LIMIT {
                            errors.remove(0);
                        }
                    }
                })),
                startup_timeout_ms: options.startup_timeout_ms.filter(|limit| *limit > 0),
                spawn_fn: options.spawn_fn.clone(),
                kill_process_tree_fn: options.kill_process_tree_fn.clone(),
                ..PiRpcClientOptions::new(options.launch.clone(), cwd.clone(), env)
            })
            .await
        };
        let client = match started.await {
            Ok(client) => client,
            Err(error) => {
                created.discard();
                if self.destroyed.get() {
                    return Err(destroyed_error());
                }
                if signal.as_ref().is_some_and(AbortSignal::is_aborted) {
                    return Err(abort_error());
                }
                return Err(if error.is(PI_STARTUP) { reworded(&error) } else { error });
            }
        };
        created.client = Some(client.clone());
        if let Some(endpoint) = &created.endpoint {
            match until_aborted(endpoint.connection(), Some(&startup_signal)).await {
                Ok(bridge) => created.bridge = Some(bridge),
                Err(_) => endpoint.dispose(),
            }
        }
        let opened = async {
            let state = until_aborted(client.request(command("get_state"), PiRequestOptions::default()), Some(&startup_signal)).await?;
            let state = PiState::read(&state);
            if state.session_id != session_id {
                bail!("Pi opened a different session than requested");
            }
            // The adapter may have been retired, or the caller may have given up, while Pi was starting.
            self.assert_usable()?;
            if signal.as_ref().is_some_and(AbortSignal::is_aborted) {
                return Err(abort_error());
            }
            Ok(state)
        };
        let state = match opened.await {
            Ok(state) => state,
            Err(error) => {
                created.discard();
                return Err(if self.destroyed.get() { destroyed_error() } else { error });
            }
        };
        let worker = Rc::new(Worker::new(session_id, cwd.clone(), client.clone(), created.endpoint.clone(), created.bridge.clone(), state));
        // Before the worker can be found: its process holds on to it from here.
        let (adapter, current, exited) = (self.clone(), worker.clone(), client.exited());
        spawn(async move {
            if let Ok(exit) = exited.await {
                current.children.end(!exit.expected && exit.code != Some(0));
                adapter.handle_exit(&current);
            }
        });
        *slot.worker.borrow_mut() = Rc::downgrade(&worker);
        for event in slot.events.take() {
            if let PiBridgeEvent::SessionStart { trusted: Some(trusted), .. } = event {
                worker.trusted.set(Some(trusted));
            }
        }
        for event in slot.errors.take() {
            self.handle_event(&worker, &event);
        }
        let (adapter, current) = (self.clone(), Rc::downgrade(&worker));
        client.on_extension_ui(move |request| {
            if let Some(worker) = current.upgrade() {
                adapter.handle_extension_ui(&worker, request);
            }
        });
        // Pi's own state, applied where it sits in the stream: a reply read while a run was going must not
        // overwrite the agent_settled that followed it in the same chunk (the awaited reply resumes after it).
        let current = Rc::downgrade(&worker);
        client.on_response(move |command, data| {
            let Some(worker) = current.upgrade() else { return };
            if command == "get_state" && !worker.closed.get() {
                *worker.state.borrow_mut() = PiState::read(data);
            }
            if command == "prompt"
                && let Some(turn) = worker.turn()
                && turn.prompt_outcome.borrow().is_some()
            {
                turn.prompt_answered.set(true);
            }
        });
        for request in slot.ui.take() {
            self.handle_extension_ui(&worker, &request);
        }
        if let Some(bridge) = &created.bridge {
            let (adapter, current, closed) = (self.clone(), Rc::downgrade(&worker), bridge.closed());
            spawn(async move {
                let _ = closed.await;
                if let Some(worker) = current.upgrade().filter(|worker| !worker.closed.get()) {
                    *worker.bridge.borrow_mut() = None;
                    *worker.managed_search_prefix.borrow_mut() = None;
                    adapter.publish_state(&worker);
                }
            });
        }
        if let (Some(bridge), Some(search)) = (worker.open_bridge(), managed_search) {
            let servers = vec![(search.name.clone(), search.config)];
            // Search is an extra; the session works without it.
            let registered = until_aborted(async move { bridge.set_mcp_servers(&servers).await }, Some(&startup_signal)).await;
            if registered.is_ok_and(|names| names.contains(&search.name)) {
                *worker.managed_search_prefix.borrow_mut() = Some(search.tool_prefix);
            }
        }
        // That registration waited on Pi. The adapter may have been retired meanwhile, or the process may
        // have ended: neither is handed out, or filed, as this session's live process.
        if self.destroyed.get() {
            created.discard();
            return Err(destroyed_error());
        }
        if restart_signal.is_aborted() {
            created.discard();
            return Err(abort_error());
        }
        if worker.closed.get() {
            let exit = client.exited().await?;
            return Err(pi_startup_error(startup_message("exit", Some(&exit)), "exit", Some(exit)));
        }
        self.workers.set(session_id, worker.clone());
        Ok(worker)
    }

    fn handle_exit(self: &Rc<Self>, worker: &Rc<Worker>) {
        let expected = worker.closed.replace(true);
        self.forget_worker(worker);
        if let Some(bridge) = &*worker.bridge.borrow() {
            bridge.close();
        }
        if let Some(endpoint) = &worker.endpoint {
            endpoint.dispose();
        }
        let Some(turn) = worker.turn().filter(|turn| Rc::ptr_eq(&turn.worker(), worker) && !turn.done.is_settled()) else { return };
        if expected || turn.stop_requested.get() {
            turn.done.resolve(());
        } else {
            turn.done.reject(incomplete("Pi exited before the turn finished", Incomplete::INTERRUPTED));
        }
    }

    /// Takes the worker out of the sessions, if it is the one filed there.
    pub(super) fn forget_worker(&self, worker: &Rc<Worker>) {
        let session_id = worker.session_id();
        if self.workers.get(&session_id).is_some_and(|current| Rc::ptr_eq(&current, worker)) {
            self.workers.remove(&session_id);
        }
    }

    /// `closeWorker(worker, { graceMs })`
    pub(super) async fn close_worker(&self, worker: &Rc<Worker>, grace_ms: u64) {
        self.end_worker(worker, Some(grace_ms)).await;
    }

    /// `closeWorker(worker, { terminate: true })`
    pub(super) async fn terminate_worker(&self, worker: &Rc<Worker>) {
        self.end_worker(worker, None).await;
    }

    async fn end_worker(&self, worker: &Rc<Worker>, grace_ms: Option<u64>) {
        if worker.closed.get() && !worker.client.is_alive() {
            return;
        }
        worker.closed.set(true);
        self.forget_worker(worker);
        match grace_ms {
            Some(grace_ms) => {
                let _ = worker.client.close(Some(grace_ms)).await;
            }
            None => worker.client.terminate(),
        }
        tokio::select! {
            biased;
            _ = worker.client.exited() => {}
            () = sleep(8_000) => {}
        }
        if let Some(bridge) = &*worker.bridge.borrow() {
            bridge.close();
        }
        if let Some(endpoint) = &worker.endpoint {
            endpoint.dispose();
        }
    }

    /// Close an idle process and start a new one for the same session, so that
    /// trust, model scope or other startup-only inputs take effect. A turn that
    /// is in progress (it has not prompted yet) moves to the new process.
    pub(super) async fn restart_worker(self: &Rc<Self>, worker: &Rc<Worker>) -> Res<Rc<Worker>> {
        let (turn, session_id) = (worker.turn(), worker.session_id());
        worker.set_turn(None);
        self.close_worker(worker, 3_000).await;
        let starting = self.ensure_worker(&session_id, &worker.cwd, None);
        let Some(turn) = turn else { return starting.await };
        let restarted = turn.unless_stopped(starting).await?;
        // From here on a stop, a timeout and every event of this turn belong to the new process.
        turn.move_to(&restarted);
        restarted.set_turn(Some(turn.clone()));
        restarted.gate.set(None);
        self.note_activity(&turn);
        Ok(restarted)
    }

    /// Ends this session's Pi process; the next turn starts a new one on the same session file.
    pub(super) async fn restart_session(self: &Rc<Self>, session_id: &str, options: RestartOptions) -> Res<RestartOutcome> {
        let worker = self.workers.get(session_id);
        let startup = self.starting.get(session_id);
        let client = match &worker {
            Some(worker) => Some(worker.client.clone()),
            None => startup.as_ref().and_then(|startup| startup.client.borrow().clone()),
        };
        let process = client.filter(|client| client.is_alive() && self.session_restarts.exiting(session_id).is_none()).map(|client| {
            let exited = client.exited();
            let adapter = self.clone();
            RestartProcess {
                exited: Promise::start(async move { exited.await.map(drop) }),
                stop: Rc::new(move || {
                    let (adapter, worker, client) = (adapter.clone(), worker.clone(), client.clone());
                    Box::pin(async move {
                        if let Some(worker) = worker.filter(|worker| !worker.closed.get()) {
                            if let Some(turn) = worker.turn().filter(|turn| !turn.done.is_settled()) {
                                turn.stop_requested.set(true);
                            }
                            adapter.close_worker(&worker, APP_STOP_PROCESS_GRACE_MS).await;
                        } else if client.is_alive() {
                            client.terminate();
                        }
                        Ok(())
                    })
                }),
            }
        });
        let before_stop = options.before_stop.map(|step| -> Step { Box::new(move || Box::pin(async move { step().await.map(drop) })) });
        let closing = self.session_restarts.close(session_id, process, before_stop);
        if let Some(startup) = startup {
            startup.controller.abort();
            let _ = startup.work.promise().await;
        }
        closing.await
    }
}

/// The same startup failure in words the owner can act on.
fn reworded(error: &JsError) -> JsError {
    let reason = match error.get_str("reason").as_deref() {
        Some("spawn") => "spawn",
        Some("timeout") => "timeout",
        Some("protocol") => "protocol",
        _ => "exit",
    };
    let exit = pi_exit_of(error);
    pi_startup_error(startup_message(reason, exit), reason, exit.cloned())
}
