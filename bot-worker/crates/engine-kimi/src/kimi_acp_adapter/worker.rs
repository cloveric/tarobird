//! The Kimi processes of the adapter: their start, their settings and their end.
use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::{Rc, Weak};

use tb_config::instance_config::{ReadOptions, read_validated_config_file, resolve_engine_override};
use tb_config::kimi_models::read_kimi_model_config;
use tb_engine_api::errors::{kimi_prompt_busy, kimi_prompt_failure};
use tb_engine_api::{Engine, EngineOverride, HistoryRejection, RestartOptions, RestartOutcome};
use tb_engine_kit::acp_connection::{AcpClient, AcpConnection, PROTOCOL_VERSION};
use tb_engine_kit::acp_extra_workspaces::acp_extra_workspaces;
use tb_engine_kit::child::Signal;
use tb_engine_kit::command_invocation::build_command_invocation;
use tb_engine_kit::engine_process::spawn_engine;
use tb_engine_kit::env::Env;
use tb_engine_kit::{Platform, SpawnOptions, TextTail, Utf8Decoder};
use tb_js::json::{ValueExt, stringify, to_text};
use tb_js::string::trim;
use tb_js::time::now_ms;
use tb_js::timer::set_timeout;
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value, abort, bail, json, obj, spawn, warn};
use tb_media::search_mcp_server::{SearchMcpServerInvocation, resolve_search_mcp_server_invocation};
use tb_media::search_routing::{SEARCH_CREDENTIAL_FALLBACK, SEARCH_CREDENTIAL_KEYS, resolve_search_routing};
use tb_protocol::approval_mode::resolve_approval_mode_for_engine;
use tb_state::logical_session::is_logical_session_id;

use super::parse::{config_option_values, find_config_option, kimi_mode_for_approval_mode, kimi_streams_autonomous_turns, normalize_kimi_acp_error};
use super::types::{AcceptedUpdate, Field, StderrTail, Table, TimerSlot, Worker, or_rejected};
use super::{Adapter, HOOK_RELAY_DRAIN_TIMEOUT_MS, KIMI_VERSION_PROBE_TIMEOUT_MS, MAX_STDERR_TAIL_CHARS, NO_INPUT, PIPES, kimi_stream, with_timeout};
use crate::kimi_history::kimi_history_error;
use crate::kimi_hook_relay::{KIMI_HOOK_RELAY_URL_ENV, KimiHookRelayRuntime, OnKimiHookEvent, is_kimi_hook_relay_version_supported};

/// The managed search server every Kimi session gets, unless search routing is off.
pub fn resolve_default_kimi_mcp_servers(env: &Env) -> Vec<Value> {
    default_mcp_servers(env, resolve_search_mcp_server_invocation)
}

pub fn default_mcp_servers(env: &Env, resolve_invocation: impl Fn() -> Res<SearchMcpServerInvocation>) -> Vec<Value> {
    let routing = resolve_search_routing(env);
    if !routing.enabled {
        return Vec::new();
    }
    let Ok(SearchMcpServerInvocation { command, args }) = resolve_invocation() else {
        warn!("[search] Managed Search MCP entrypoint unavailable; keeping native search.");
        return Vec::new();
    };
    let names = SEARCH_CREDENTIAL_KEYS.iter().copied().chain([SEARCH_CREDENTIAL_FALLBACK, "HOME", "USERPROFILE", "CODEX_HOME"]);
    let env: Vec<_> = names.filter_map(|name| Some(json!({ "name": name, "value": routing.env.get(name)? }))).collect();
    vec![json!({ "name": "cctb_search", "command": command, "args": args, "env": env })]
}

async fn probe_kimi_hook_relay_compatibility(command: &str, env: &Env) -> Res<bool> {
    let (command, args) = build_command_invocation(command, &["--version"], Platform::current());
    let options = SpawnOptions { env: Some(env.clone()), stdio: NO_INPUT.to_vec(), windows_hide: true, ..SpawnOptions::default() };
    let child = spawn_engine(&command, &args, options)?;
    let output = Rc::new(RefCell::new(TextTail::new(4_096)));
    for pipe in [child.stdout(), child.stderr()] {
        let output = output.clone();
        pipe.on_data(move |bytes| output.borrow_mut().push_str(&String::from_utf8_lossy(bytes)));
    }
    let supported = Deferred::new();
    let failed = supported.clone();
    child.on_error(move |_| {
        failed.resolve(false);
    });
    let ended = supported.clone();
    child.on_close(move |_| {
        ended.resolve(is_kimi_hook_relay_version_supported(output.borrow().text()));
    });
    let late = supported.clone();
    let _timeout = set_timeout(KIMI_VERSION_PROBE_TIMEOUT_MS, move || {
        child.kill(Signal::SIGKILL);
        late.resolve(false);
    });
    supported.promise().await
}

/// How the Bot is configured, or one message of it.
#[derive(Clone, Default)]
pub struct RuntimeOptions {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<&'static str>,
}

pub fn validate_initialize_response(response: &Value) -> Res {
    let version = response.prop("protocolVersion");
    if version.and_then(Value::as_f64) != Some(f64::from(PROTOCOL_VERSION)) {
        bail!("Kimi ACP negotiated unsupported protocol version {} (expected {PROTOCOL_VERSION})", to_text(version));
    }
    Ok(())
}

/// `response.configOptions ?? []`
pub fn config_options(response: &Value) -> Vec<Value> {
    response.arr_prop("configOptions").cloned().unwrap_or_default()
}

/// `agentCapabilities.<path>` is there and not empty.
pub fn has_capability(initialized: &Value, path: &str) -> bool {
    initialized.pointer("/agentCapabilities").and_then(|capabilities| capabilities.pointer(path)).is_some_and(ValueExt::truthy)
}

/// The way from the handlers of a connection back to its worker. They do not
/// keep the worker alive.
#[derive(Clone)]
struct Link {
    adapter: Weak<Adapter>,
    worker: Rc<RefCell<Weak<Worker>>>,
}

impl Link {
    fn get(&self) -> Option<(Rc<Adapter>, Rc<Worker>)> {
        Some((self.adapter.upgrade()?, self.worker.borrow().upgrade()?))
    }

    fn live(&self) -> Res<(Rc<Adapter>, Rc<Worker>)> {
        self.get().ok_or_else(|| JsError::new("Kimi ACP worker was removed"))
    }
}

fn worker_client(link: &Link) -> AcpClient {
    macro_rules! answer {
        (|$adapter:ident, $worker:ident, $params:ident| $answer:expr) => {{
            let link = link.clone();
            move |$params: Value| {
                let link = link.clone();
                async move {
                    let ($adapter, $worker) = link.live()?;
                    $answer
                }
            }
        }};
    }
    let updated = link.clone();
    AcpClient::default()
        .on_request("session/request_permission", answer!(|adapter, worker, params| adapter.handle_permission_request(&worker, params).await))
        .on_request("elicitation/create", answer!(|adapter, worker, params| adapter.handle_elicitation_request(&worker, params).await))
        .on_session_update(move |notification| {
            let Some((adapter, worker)) = updated.get() else { return Ok(()) };
            // Capture admission at arrival so idle and late updates cannot join
            // a later prompt while the delivery queue or hook relay catches up.
            let pending = worker.pending_turn.get().filter(|current| current.prompt_sent.get() && !current.prompt_returned.get());
            adapter.queue_kimi_session_update(&worker, AcceptedUpdate { notification, pending, at: now_ms() });
            Ok(())
        })
        .on_request("terminal/create", answer!(|adapter, worker, params| adapter.create_acp_terminal(&worker, params).await))
        .on_request("terminal/output", answer!(|adapter, worker, params| adapter.read_acp_terminal(&worker, &params)))
        .on_request("terminal/wait_for_exit", answer!(|adapter, worker, params| adapter.wait_for_acp_terminal(&worker, &params).await))
        .on_request("terminal/kill", answer!(|adapter, worker, params| adapter.kill_acp_terminal(&worker, &params)))
        .on_request("terminal/release", answer!(|adapter, worker, params| adapter.release_acp_terminal(&worker, &params)))
}

/// What a worker is started with.
struct NewWorker {
    session_id: String,
    workspace_path: String,
    runtime_options: RuntimeOptions,
    settings_key: String,
    signal: Option<AbortSignal>,
    extra_workspaces: Vec<String>,
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// Claims the worker for the calling foreground turn.
fn claim(worker: Rc<Worker>) -> Rc<Worker> {
    worker.turn_reservations.set(worker.turn_reservations.get() + 1);
    worker
}

impl Adapter {
    pub(super) async fn load_runtime_options(&self, requested: Option<&EngineOverride>) -> Res<RuntimeOptions> {
        let Some(config_path) = self.config_path.as_deref().filter(|path| !path.is_empty()) else {
            let (model, effort) = resolve_engine_override(Engine::Kimi, (None, None), requested)?;
            return Ok(RuntimeOptions { model, effort, mode: None });
        };
        let parsed = Value::Object(read_validated_config_file(config_path, ReadOptions::execution()).await?);
        let native = read_kimi_model_config(&self.child_env, self.engine_home_path.as_deref()).await;
        let configured = parsed.str_prop("model").map(trim).filter(|model| !model.is_empty()).map(str::to_owned);
        // The override joins the worker settings key, so only that session is reconfigured.
        let (model, effort) =
            resolve_engine_override(Engine::Kimi, (configured.or(native.default_model), parsed.str_prop("effort").map(str::to_owned)), requested)?;
        let acknowledged = parsed.bool_prop("kimiAutoNeverAskAcknowledged").unwrap_or_default();
        let approval_mode = resolve_approval_mode_for_engine("kimi", parsed.prop("approvalMode"), acknowledged);
        // ACP load/model switching can retain a previous session's effort. Apply
        // the selected model's native default when the Bot has no explicit override.
        let effort = effort.or_else(|| native.models.iter().find(|entry| Some(&entry.id) == model.as_ref())?.default_thinking.clone());
        Ok(RuntimeOptions { model, effort, mode: Some(kimi_mode_for_approval_mode(approval_mode.as_str())) })
    }

    /// The hook relay when this Kimi can use one.
    async fn hook_relay(self: &Rc<Self>) -> Res<Option<Rc<dyn KimiHookRelayRuntime>>> {
        let Some(engine_home) = self.engine_home_path.clone().filter(|home| !home.is_empty() && self.hook_relay_enabled) else {
            return Ok(None);
        };
        if self.hook_relay_version_probe_required {
            let compatible = self.hook_relay_compatibility.get().unwrap_or_else(|| {
                let (command, env) = (self.kimi_executable.clone(), self.child_env.clone());
                let probing = Promise::start(async move {
                    let compatible = probe_kimi_hook_relay_compatibility(&command, &env).await?;
                    if !compatible {
                        warn!("Kimi background-task hooks require Kimi Code 0.32 or newer; continuing with ACP only.");
                    }
                    Ok(compatible)
                });
                self.hook_relay_compatibility.set(Some(probing.clone()));
                probing
            });
            if !compatible.await? {
                return Ok(None);
            }
        }
        let starting = self.hook_relay.get().unwrap_or_else(|| {
            let receiver = Rc::downgrade(self);
            let on_event: OnKimiHookEvent = Rc::new(move |event| {
                let receiver = receiver.upgrade();
                Box::pin(async move {
                    match receiver {
                        Some(adapter) => adapter.handle_kimi_hook_event(event).await,
                        None => Ok(()),
                    }
                })
            });
            let adapter = self.clone();
            let starting = Promise::start(async move {
                Ok(match (adapter.start_hook_relay)(engine_home, on_event).await {
                    Ok(runtime) if adapter.destroyed.get() => {
                        let _ = runtime.close().await;
                        None
                    }
                    Ok(runtime) => {
                        adapter.hook_relay_runtime.set(Some(runtime.clone()));
                        Some(runtime)
                    }
                    Err(error) => {
                        warn!("Kimi background-task hook relay is unavailable; continuing without out-of-band task notifications: {}", error.message());
                        None
                    }
                })
            });
            self.hook_relay.set(Some(starting.clone()));
            starting
        });
        starting.await
    }

    async fn resolve_worker_child_env(self: &Rc<Self>) -> Res<Env> {
        let mut env = self.child_env.clone();
        if let Some(runtime) = self.hook_relay().await? {
            for (name, value) in runtime.env() {
                env.set(name, value);
            }
        }
        Ok(env)
    }

    /// Returns the worker already claimed for the calling foreground turn
    /// (`turn_reservations`), with no await between selection and claim. The
    /// caller releases the claim when its turn settles.
    pub(super) async fn get_or_create_worker(
        self: &Rc<Self>,
        mut session_id: String,
        workspace_path: &str,
        runtime_options: &RuntimeOptions,
        instruction_settings_key: &str,
        signal: Option<&AbortSignal>,
        extra_workspaces: &[String],
    ) -> Res<Rc<Worker>> {
        let RuntimeOptions { model, effort, mode } = runtime_options;
        let options = obj! { "model" ?: model.clone(), "effort" ?: effort.clone(), "mode" ?: *mode };
        let settings_key = stringify(&json!({ "runtimeOptions": options, "instructionSettingsKey": instruction_settings_key }));
        loop {
            self.wait_for_history_read(&session_id, signal).await?;
            if self.history_sessions.borrow().contains(&session_id) {
                return Err(kimi_history_error(HistoryRejection::Busy));
            }
            if self.session_restart_pending(&session_id).is_some() {
                bail!("Kimi session restart is pending");
            }
            let Some(existing) = self.workers.get(&session_id) else { break };
            if existing.history_settings_uncertain.get() {
                // A new process must reload the settings, but the old process owns
                // the session lock until exit. Keep the restart fence on timeout.
                if existing.pending_turn.is_some()
                    || existing.turn_reservations.get() > 0
                    || self.restart_session(&session_id, RestartOptions::default()).await? != RestartOutcome::Closed
                {
                    return Err(kimi_prompt_busy(None));
                }
                abort::check(signal)?;
                session_id = existing.session_id().unwrap_or(session_id);
                continue;
            }
            let same_place = existing.workspace_path == workspace_path && existing.extra_workspaces == extra_workspaces;
            if same_place && existing.settings_key == settings_key {
                existing.deferred_settings_key.set(None);
                existing.deferred_settings_notice.set(None);
                return Ok(claim(existing));
            }
            if existing.pending_turn.is_some() || existing.turn_reservations.get() > 0 {
                bail!("Cannot reconfigure Kimi session while a turn is in flight");
            }
            // The relay replies 202 before its async event handler finishes. A late
            // task-origin TurnStarted can therefore be accepted while ownership is
            // still being recovered from wire/tombstone state and before it appears
            // in either background map. Killing the worker in that window orphans the
            // review and lets its ACP text leak into the replacement worker's turn.
            if let Some(relay) = self.hook_relay_runtime.get().filter(|_| existing.hook_relay_active) {
                let message = "Kimi Hook relay did not settle before reconfiguring the session";
                with_timeout(HOOK_RELAY_DRAIN_TIMEOUT_MS, message, relay.drain_accepted_events()).await?;
                abort::check(signal)?;
                if existing.removed.get() || !self.workers.get(&session_id).is_some_and(|current| Rc::ptr_eq(&current, &existing)) {
                    continue;
                }
                if existing.pending_turn.is_some()
                    || existing.turn_reservations.get() > 0
                    || self.history_sessions.borrow().contains(&session_id)
                    || self.session_restart_pending(&session_id).is_some()
                {
                    return Err(kimi_prompt_busy(None));
                }
            }
            let now = now_ms();
            self.prune_expired_background_tasks(&existing, now);
            let count = existing.background_tasks.keys().into_iter().chain(existing.background_continuations.keys()).collect::<HashSet<_>>().len();
            if existing.ignored_hook_turn.get().is_some_and(|ignored| ignored.native_autonomous) && self.is_ignored_kimi_hook_turn_running(&existing, now) {
                return Err(kimi_prompt_busy(None));
            }
            if count > 0 {
                let still = format!("Kimi session has {count} background task{} still running or being reviewed", plural(count));
                let retry = if count == 1 { "it finishes" } else { "they finish" };
                if !same_place {
                    bail!("{still}, so its workspace cannot be changed yet. Retry once {retry}, or send /reset to start a fresh session.");
                }
                if existing.runtime_mode != runtime_options.mode.unwrap_or("default") {
                    bail!("{still}, so its approval mode cannot be changed yet. Retry once {retry}, or send /reset to start a fresh session.");
                }
                if !existing.deferred_settings_key.is(&settings_key) {
                    existing.deferred_settings_key.set(Some(settings_key));
                    warn!(
                        "Deferring Kimi engine settings for session {} until {count} background task{} finish.",
                        existing.session_id().unwrap_or(session_id),
                        plural(count)
                    );
                    // Deferring keeps the session usable (the previous behavior failed
                    // every later turn), but a silent defer reads as "my /model did
                    // nothing". Tell the operator once, on the reply they are already
                    // waiting for.
                    existing.deferred_settings_notice.set(Some(count));
                }
                return Ok(claim(existing));
            }
            // The old process holds the native session lock until exit. Use
            // the same exit fence as a history reload, including on timeout.
            if self.has_kimi_owned_work(&existing, now) || self.restart_session(&session_id, RestartOptions::default()).await? != RestartOutcome::Closed {
                return Err(kimi_prompt_busy(None));
            }
            abort::check(signal)?;
            session_id = existing.session_id().unwrap_or(session_id);
        }

        if let Some(pending) = self.pending_workers.get(&session_id) {
            let started = pending.await?;
            if started.extra_workspaces != extra_workspaces {
                bail!("Kimi project folders changed while the session was starting; send the message again");
            }
            return Ok(claim(started));
        }

        abort::check(signal)?;
        let wanted = NewWorker {
            session_id: session_id.clone(),
            workspace_path: workspace_path.to_owned(),
            runtime_options: runtime_options.clone(),
            settings_key,
            signal: signal.cloned(),
            extra_workspaces: extra_workspaces.to_vec(),
        };
        let adapter = self.clone();
        let creation = Promise::start(async move { adapter.create_worker(wanted).await });
        self.pending_workers.set(&session_id, creation.clone());
        let created = creation.clone().await.map(claim);
        if self.pending_workers.get(&session_id).is_some_and(|current| current.same(&creation)) {
            self.pending_workers.delete(&session_id);
        }
        created
    }

    async fn create_worker(self: &Rc<Self>, wanted: NewWorker) -> Res<Rc<Worker>> {
        let child_env = self.resolve_worker_child_env().await?;
        abort::check(wanted.signal.as_ref())?;
        if self.destroyed.get() {
            bail!("Adapter destroyed");
        }
        let hook_relay_active = child_env.get(KIMI_HOOK_RELAY_URL_ENV).is_some_and(|url| !url.is_empty());
        let child = self.spawn_acp(child_env, &wanted.workspace_path)?;

        let link = Link { adapter: Rc::downgrade(self), worker: Rc::default() };
        let activity = link.clone();
        let connection = worker_client(&link).connect(
            child.stdout(),
            child.stdin(),
            kimi_stream(move || {
                if let Some((adapter, worker)) = activity.get() {
                    adapter.mark_activity(&worker);
                }
            }),
        );
        let worker = Rc::new(Worker {
            initialized: Field::default(),
            streams_autonomous_turns: Cell::new(false),
            config_options: Field::default(),
            history_settings_uncertain: Cell::new(false),
            child: child.clone(),
            connection: connection.clone(),
            requested_session_id: wanted.session_id.clone(),
            current_session_id: Field::default(),
            workspace_path: wanted.workspace_path.clone(),
            settings_key: wanted.settings_key.clone(),
            model: wanted.runtime_options.model.clone().filter(|model| !model.is_empty()),
            extra_workspaces: wanted.extra_workspaces.clone(),
            runtime_mode: wanted.runtime_options.mode.unwrap_or("default"),
            deferred_settings_key: Field::default(),
            deferred_settings_notice: Cell::new(None),
            hook_relay_active,
            stderr: RefCell::new(StderrTail { decoder: Utf8Decoder::default(), text: TextTail::new(MAX_STDERR_TAIL_CHARS) }),
            pending_turn: Field::default(),
            foreground_plan_owner: Field::default(),
            turn_reservations: Cell::new(0),
            session_update_tail: Field::new(Promise::resolved(())),
            pending_session_updates: Cell::new(0),
            on_engine_event: Field::default(),
            tools: Table::default(),
            background_tasks: Table::default(),
            background_continuations: Table::default(),
            background_continuation_waiters: RefCell::default(),
            abandoned_queued_prompts: RefCell::default(),
            detached_questions: Table::default(),
            detached_approvals: Table::default(),
            terminal_background_tasks: Table::default(),
            task_list_entries: Table::default(),
            terminals: Table::default(),
            conversation_work: Field::default(),
            active_hook_turn: Field::default(),
            ignored_hook_turn: Field::default(),
            pending_hook_terminal: Field::default(),
            ignored_hook_terminal_starts: RefCell::new(VecDeque::new()),
            kimi_turn_watch_timer: TimerSlot::default(),
            last_activity_at: Cell::new(now_ms()),
            removed: Cell::new(false),
            failure_error: Field::default(),
            failure: Deferred::new(),
            question_signals: RefCell::default(),
        });
        *link.worker.borrow_mut() = Rc::downgrade(&worker);
        self.workers.set(&wanted.session_id, worker.clone());
        self.watch_process(&worker);

        match self.start_session(&worker, &wanted).await {
            Ok(()) => Ok(worker),
            Err(error) => {
                self.kill(child.pid());
                self.remove_worker(&worker);
                let normalized = normalize_kimi_acp_error(&error);
                // Only a prompt gets the code of this refusal, a setting just its words.
                if normalized.message().contains("This session is in use by another ") {
                    return Err(kimi_prompt_failure("session.occupied", normalized));
                }
                Err(self.with_diagnostics(&worker, normalized))
            }
        }
    }

    /// `kimi acp`; its three pipes are always there.
    pub(super) fn spawn_acp(&self, env: Env, cwd: &str) -> Res<tb_engine_kit::ChildProcess> {
        let (command, args) = build_command_invocation(&self.kimi_executable, &["acp"], Platform::current());
        let options = SpawnOptions { cwd: Some(cwd.to_owned()), env: Some(env), stdio: PIPES.to_vec(), windows_hide: true, ..SpawnOptions::default() };
        (self.spawn_kimi)(&command, &args, options)
    }

    fn watch_process(self: &Rc<Self>, worker: &Rc<Worker>) {
        let child = &worker.child;
        let (adapter, owner) = (self.clone(), worker.clone());
        child.stderr().on_data(move |bytes| {
            adapter.mark_activity(&owner);
            let mut stderr = owner.stderr.borrow_mut();
            let text = stderr.decoder.write(bytes);
            stderr.text.push_str(&text);
        });
        let (adapter, owner) = (self.clone(), worker.clone());
        let broken = Rc::new(move |error: &JsError| {
            adapter.fail_worker(&owner, adapter.with_diagnostics(&owner, error.clone()));
            adapter.kill(owner.child.pid());
            adapter.remove_worker(&owner);
        });
        let input_broken = broken.clone();
        child.stdin().on_error(move |error| input_broken(error));
        child.on_error(move |error| broken(error));
        let (adapter, owner) = (self.clone(), worker.clone());
        child.on_close(move |exit| {
            {
                let mut stderr = owner.stderr.borrow_mut();
                let text = stderr.decoder.end();
                stderr.text.push_str(&text);
            }
            adapter.fail_worker(&owner, adapter.with_diagnostics(&owner, exit_error(exit)));
            adapter.remove_worker(&owner);
        });
        let (adapter, owner) = (self.clone(), worker.clone());
        spawn(async move {
            let _ = owner.connection.closed().await;
            if owner.removed.get() {
                return;
            }
            let error = owner.connection.close_reason().unwrap_or_else(|| JsError::new("Kimi ACP connection closed"));
            if owner.pending_turn.is_some() {
                adapter.fail_worker(&owner, adapter.with_diagnostics(&owner, error));
            }
            adapter.kill(owner.child.pid());
            adapter.remove_worker(&owner);
        });
    }

    async fn start_session(self: &Rc<Self>, worker: &Rc<Worker>, wanted: &NewWorker) -> Res {
        let limit = self.initialize_timeout_ms;
        let request = |method, params, label: &str| {
            let reply = worker.connection.request(method, params);
            with_timeout(limit, format!("Kimi ACP {label} timed out after {limit}ms"), worker.or_failure(reply))
        };
        let hello = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "clientInfo": { "name": "tarocub", "version": "0.1.0" },
            "clientCapabilities": { "terminal": true, "elicitation": { "form": {} }, "session": { "notices": {} } },
        });
        let initialized = Rc::new(request("initialize", hello, "initialize").await?);
        validate_initialize_response(&initialized)?;
        worker.streams_autonomous_turns.set(kimi_streams_autonomous_turns(Some(&initialized)));
        worker.initialized.set(Some(initialized.clone()));
        let folders = acp_extra_workspaces(&initialized, &wanted.extra_workspaces)?;
        let session = |session_id: Option<&str>| {
            let mut params = obj! { "sessionId" ?: session_id, "cwd": wanted.workspace_path, "mcpServers": self.mcp_servers };
            if let Value::Object(params) = &mut params {
                params.extend(folders.clone());
            }
            params
        };

        let result = if is_logical_session_id(&wanted.session_id) {
            let result = request("session/new", session(None), "session/new").await?;
            worker.current_session_id.set(result.str_prop("sessionId").filter(|id| !id.is_empty()).map(str::to_owned));
            result
        } else {
            if initialized.pointer("/agentCapabilities/loadSession") != Some(&Value::Bool(true)) {
                bail!("This Kimi ACP version does not support session/load");
            }
            let result = request("session/load", session(Some(&wanted.session_id)), "session/load").await?;
            worker.current_session_id.set(Some(wanted.session_id.clone()));
            result
        };
        let Some(session_id) = worker.session_id() else { bail!("Kimi ACP session/new returned no session id") };
        let options =
            self.apply_session_config_options(&worker.connection, &session_id, &worker.failure, config_options(&result), &wanted.runtime_options).await?;
        worker.config_options.set(Some(Rc::new(options)));
        self.rekey_worker(worker, &session_id);
        Ok(())
    }

    pub(super) async fn apply_session_config_options(
        &self,
        connection: &AcpConnection,
        session_id: &str,
        failure: &Deferred<()>,
        initial: Vec<Value>,
        requested: &RuntimeOptions,
    ) -> Res<Vec<Value>> {
        let mut options = initial;
        let selections = [
            ("model", "model", "model", requested.model.as_deref()),
            ("effort", "thought_level", "thinking", requested.effort.as_deref()),
            ("approval mode", "mode", "mode", requested.mode),
        ];
        for (label, category, fallback_id, value) in selections {
            let Some(value) = value else { continue };
            let Some(option) = find_config_option(&options, category, fallback_id).filter(|option| option.str_prop("type") == Some("select")) else {
                bail!("Kimi ACP did not advertise a configurable {label}; update Kimi Code CLI or reset that override.");
            };
            let available = config_option_values(option);
            if !available.contains(&value) {
                let listed = available.join(", ");
                bail!("Kimi does not advertise {label} {value}. Available values: {}.", if listed.is_empty() { "none" } else { &listed });
            }
            if option.str_prop("currentValue") == Some(value) {
                continue;
            }
            let reply =
                connection.request("session/set_config_option", obj! { "sessionId": session_id, "configId" ?: option.prop("id").cloned(), "value": value });
            let limit = self.initialize_timeout_ms;
            let message = format!("Kimi ACP {label} configuration timed out after {limit}ms");
            options = config_options(&with_timeout(limit, message, or_rejected(reply, failure)).await?);
        }
        Ok(options)
    }

    pub(super) fn rekey_worker(&self, worker: &Rc<Worker>, session_id: &str) {
        if worker.removed.get() {
            return;
        }
        for (key, candidate) in self.workers.entries() {
            if Rc::ptr_eq(&candidate, worker) && key != session_id {
                self.workers.delete(&key);
            }
        }
        self.workers.set(session_id, worker.clone());
    }

    /// Something keeps this worker busy although no turn waits for it.
    pub(super) fn has_kimi_owned_work(&self, worker: &Worker, now: i64) -> bool {
        !worker.background_tasks.is_empty()
            || !worker.background_continuations.is_empty()
            || !worker.detached_questions.is_empty()
            || !worker.detached_approvals.is_empty()
            || worker.active_hook_turn.get().is_some_and(|turn| turn.is_task())
            || self.is_ignored_kimi_hook_turn_running(worker, now)
    }

    pub(super) fn reap_idle_workers(self: &Rc<Self>) {
        let now = now_ms();
        let mut seen: Vec<Rc<Worker>> = Vec::new();
        for worker in self.workers.values() {
            if seen.iter().any(|known| Rc::ptr_eq(known, &worker)) {
                continue;
            }
            seen.push(worker.clone());
            self.prune_expired_background_tasks(&worker, now);
            if worker.pending_turn.is_some()
                || worker.turn_reservations.get() > 0
                || self.has_kimi_owned_work(&worker, now)
                || now - worker.last_activity_at.get() < self.idle_worker_ttl_ms
            {
                continue;
            }
            self.kill(worker.child.pid());
            self.remove_worker(&worker);
        }
    }

    pub(super) fn fail_worker(&self, worker: &Rc<Worker>, error: JsError) {
        worker.failure_error.fill(Some(error.clone()));
        worker.reject_failure(error.clone());
        self.reject_background_continuation_waiters(worker, &error);
        drop(self.fail_background_tasks(worker));
        let Some(pending) = worker.pending_turn.get() else { return };
        pending.stop_error.fill(Some(error.clone()));
        pending.reject_failure(pending.stop_error.get().unwrap_or(error));
        self.finish_pending_turn(worker, &pending);
    }

    pub(super) fn remove_worker(&self, worker: &Rc<Worker>) {
        // Any path that removes the worker also ends its detached work. Emit a
        // terminal event before marking it removed so timeline restart guards do
        // not retain dead tasks until the six-hour stale cutoff.
        drop(self.fail_background_tasks(worker));
        self.release_all_acp_terminals(worker);
        worker.removed.set(true);
        let removed = || JsError::new("Kimi ACP worker was removed");
        self.reject_background_continuation_waiters(worker, &removed());
        for task in worker.background_tasks.values() {
            task.notification_timer.clear();
        }
        worker.background_tasks.clear();
        for continuation in worker.background_continuations.values() {
            continuation.fallback_timer.clear();
            continuation.terminal_timer.clear();
            continuation.approval_abort.abort();
        }
        worker.background_continuations.clear();
        worker.detached_questions.clear();
        for approval in worker.detached_approvals.values() {
            approval.controller.abort_with(removed());
        }
        worker.detached_approvals.clear();
        worker.terminal_background_tasks.clear();
        worker.active_hook_turn.set(None);
        worker.pending_hook_terminal.set(None);
        worker.ignored_hook_terminal_starts.borrow_mut().clear();
        worker.kimi_turn_watch_timer.clear();
        for (key, candidate) in self.workers.entries() {
            if Rc::ptr_eq(&candidate, worker) {
                self.workers.delete(&key);
            }
        }
    }
}

pub fn exit_error(exit: tb_engine_kit::child::Exit) -> JsError {
    let code = exit.code.map_or_else(|| "null".to_owned(), |code| code.to_string());
    let suffix = exit.signal.map(|signal| format!(" (signal {signal})")).unwrap_or_default();
    JsError::new(format!("Kimi ACP exited with code {code}{suffix}"))
}
