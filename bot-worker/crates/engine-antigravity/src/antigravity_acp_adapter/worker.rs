//! Starting, configuring and ending an `agy acp` process.
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use tb_engine_api::TaskStatus;
use tb_engine_api::errors::{EXTRA_WORKSPACES_UNSUPPORTED, Incomplete, extra_workspaces_unsupported, incomplete};
use tb_engine_kit::acp_connection::{AcpClient, PROTOCOL_VERSION, StreamOptions, session_capability};
use tb_engine_kit::acp_extra_workspaces::acp_extra_workspaces;
use tb_engine_kit::child::{Exit, SpawnOptions, Stdio};
use tb_engine_kit::command_invocation::build_command_invocation;
use tb_engine_kit::process_tree::KillOptions;
use tb_engine_kit::turn_cancellation::app_stop_kill_options;
use tb_engine_kit::{ChildProcess, Platform, TextTail};
use tb_js::json::{ValueExt, stringify, to_text};
use tb_js::string::trim;
use tb_js::{AbortSignal, Deferred, JsError, Map, Promise, Res, Value, bail, json, spawn};
use tb_protocol::antigravity_presets::antigravity_preset;
use tb_protocol::approval_mode::ApprovalMode;
use tb_state::logical_session::is_logical_session_id;

use super::parse::{STOPPED_BY_USER, find_option, permission_flags, read_select_options};
use super::types::{RuntimeConfig, Worker, engine_children};
use super::{Adapter, MAX_ACP_LINE_BYTES, MAX_STDERR_TAIL_CHARS, no_worker, rejection, stopped_by_user, with_timeout};
use crate::antigravity_scoped_events::{AntigravityScopedMonitor, ScopedMonitorOptions};
use crate::fields::Field;
use crate::start_failure::start_failure_or;

/// What a worker process is started with.
#[derive(Clone)]
pub struct Launch {
    pub workspace: String,
    /// Folders, flags and workspace: a turn with another key needs another process.
    pub key: String,
    pub approval_mode: ApprovalMode,
    pub extra_workspaces: Rc<Vec<String>>,
}

pub fn stream_options(on_activity: Rc<dyn Fn()>, on_failure: Box<dyn Fn(&JsError)>) -> StreamOptions {
    StreamOptions {
        max_frame_bytes: MAX_ACP_LINE_BYTES,
        overflow_message: "Antigravity ACP output exceeded the maximum line size".to_owned(),
        invalid_json_message: Box::new(|_| "Antigravity ACP emitted invalid JSON".to_owned()),
        on_activity,
        on_failure: Some(on_failure),
    }
}

fn format_exit(stderr: &str, exit: Exit) -> String {
    let ended = match exit.signal {
        Some(signal) => format!("Antigravity ACP exited with signal {}", signal.name()),
        None => format!("Antigravity ACP exited with code {}", exit.code.map_or_else(|| "null".to_owned(), |code| code.to_string())),
    };
    match trim(stderr) {
        "" => ended,
        diagnostic => format!("{diagnostic}\n{ended}"),
    }
}

fn session_id_of(result: &Value) -> Option<&str> {
    result.str_prop("sessionId").filter(|id| !id.is_empty())
}

/// Ends the wait for a start when the worker is removed.
struct Starting {
    removed: Promise<()>,
}

impl Starting {
    async fn wait<T: Clone + 'static>(&self, request: impl Future<Output = Res<T>>) -> Res<T> {
        tokio::select! {
            biased;
            result = request => result,
            error = rejection(self.removed.clone()) => Err(error),
        }
    }
}

impl Adapter {
    pub fn spawn_acp(&self, args: &[&str], workspace: &str) -> Res<ChildProcess> {
        let (command, args) = build_command_invocation(&self.executable, args, Platform::current());
        let options = SpawnOptions {
            stdio: vec![Stdio::Pipe; 3],
            env: Some((*self.child_env).clone()),
            cwd: Some(workspace.to_owned()),
            windows_hide: true,
            ..SpawnOptions::default()
        };
        (self.spawn_fn)(&command, &args, options)
    }

    /// The worker for a message. A stop while agy acp is still starting ends that process and the message.
    pub async fn started_worker(self: &Rc<Self>, requested_id: &str, launch: Launch, signal: Option<AbortSignal>) -> Res<Rc<Worker>> {
        if signal.as_ref().is_some_and(AbortSignal::is_aborted) {
            return Err(stopped_by_user());
        }
        let creation = {
            let (adapter, requested_id, signal) = (self.clone(), requested_id.to_owned(), signal.clone());
            Promise::start(async move { adapter.get_or_create_worker(requested_id, launch, signal).await })
        };
        let Some(signal) = signal else { return creation.await };
        let stopped = Deferred::new();
        let _listener = {
            let (adapter, requested_id, stopped, source) = (self.clone(), requested_id.to_owned(), stopped.clone(), signal.clone());
            signal.on_abort(move |_| {
                let starting = adapter.workers.borrow().get(&requested_id).filter(|worker| worker.reject_start.is_some()).cloned();
                if let Some(starting) = starting {
                    adapter.close_worker(&starting, Some(stopped_by_user()), app_stop_kill_options(Some(&source)));
                }
                stopped.reject(stopped_by_user());
            })
        };
        tokio::select! {
            biased;
            worker = creation => worker,
            error = rejection(stopped.promise()) => Err(error),
        }
    }

    async fn get_or_create_worker(self: &Rc<Self>, requested_id: String, launch: Launch, signal: Option<AbortSignal>) -> Res<Rc<Worker>> {
        let is_stopped = || signal.as_ref().is_some_and(AbortSignal::is_aborted);
        let mut session_id = requested_id;
        loop {
            if is_stopped() {
                return Err(stopped_by_user());
            }
            if self.destroyed.get() {
                bail!("Adapter destroyed");
            }
            if self.history_sessions.borrow().contains_key(&session_id) {
                return Err(super::history::history_error(tb_engine_api::HistoryRejection::Busy));
            }
            if self.session_restart_pending(&session_id).is_some() {
                bail!("Antigravity's old process is still exiting");
            }
            let is_pending = |id: &str| self.pending_workers.borrow().get(id).cloned();
            if let Some(existing) = self.live_worker(&session_id)
                && (existing.launch_key != launch.key || is_pending(&session_id).is_none())
            {
                if existing.launch_key == launch.key && !existing.closing.is_some() {
                    return Ok(existing);
                }
                if existing.turn.is_some() || existing.reserved.get() {
                    bail!("Cannot reconfigure Antigravity session while a turn is in flight");
                }
                if let Some(native) = existing.session_id.get() {
                    session_id = native;
                }
                let _ = self.close_worker(&existing, None, None).await;
            }
            if let Some(pending) = is_pending(&session_id) {
                // Another message started this process, maybe with other approval flags or another workspace.
                match pending.clone().await {
                    Ok(started) if started.launch_key == launch.key => return Ok(started),
                    Ok(_) => bail!("Antigravity approval or workspace settings changed while agy acp was starting; send the message again"),
                    Err(error) => {
                        // Only the owner of the cancelled startup was stopped. No input was admitted.
                        let owner_stopped = error.message().split('\n').next() == Some(STOPPED_BY_USER);
                        let still_current = is_pending(&session_id).is_some_and(|current| current.same(&pending));
                        if !owner_stopped || is_stopped() || still_current {
                            return Err(error);
                        }
                        continue;
                    }
                }
            }
            if is_stopped() {
                return Err(stopped_by_user());
            }
            // The entry goes before the promise settles: a caller that waits for this
            // start may be woken before the one that owns it.
            let creation: Deferred<Rc<Worker>> = Deferred::new();
            self.pending_workers.borrow_mut().insert(session_id.clone(), creation.promise());
            let started = {
                let (adapter, session_id, launch) = (self.clone(), session_id.clone(), launch.clone());
                Promise::start(async move { adapter.create_worker(&session_id, launch).await })
            };
            let (adapter, own, created) = (self.clone(), creation.promise(), creation.promise());
            tb_js::spawn(async move {
                let result = started.await;
                {
                    let mut pending = adapter.pending_workers.borrow_mut();
                    if pending.get(&session_id).is_some_and(|current| current.same(&own)) {
                        pending.shift_remove(&session_id);
                    }
                }
                creation.settle(result);
            });
            return created.await;
        }
    }

    async fn create_worker(self: &Rc<Self>, requested_id: &str, launch: Launch) -> Res<Rc<Worker>> {
        if self.destroyed.get() {
            bail!("Adapter destroyed");
        }
        let mut args = vec!["acp"];
        args.extend(permission_flags(launch.approval_mode));
        for folder in std::iter::once(&launch.workspace).chain(launch.extra_workspaces.iter()) {
            args.extend(["--add-dir", folder]);
        }
        let quota_credential_at_spawn = self.quota_cache.capture("spawn").credential_revision;
        let child = self.spawn_acp(&args, &launch.workspace)?;
        if [0, 1, 2].iter().any(|index| child.stdio(*index).is_none()) {
            (self.kill_process_tree)(child.pid(), KillOptions::default());
            bail!("Antigravity ACP subprocess did not expose stdio pipes");
        }
        let worker = self.connect_worker(requested_id, &launch, child, quota_credential_at_spawn);
        let removed = Deferred::new();
        worker.reject_start.set(Some(removed.clone()));
        // A stop, destroy or a dead process must not wait out the start-up timeouts.
        let started = self.start_session(&worker, requested_id, &launch, &Starting { removed: removed.promise() }).await;
        worker.reject_start.set(None);
        let Err(failure) = started else { return Ok(worker) };
        let failure = start_failure_or(&worker.child, failure).await;
        let _ = self.close_worker(&worker, Some(failure.clone()), None).await;
        Err(if failure.is(EXTRA_WORKSPACES_UNSUPPORTED) { failure } else { worker.stderr_tail.borrow().explain(failure, "Antigravity") })
    }

    fn connect_worker(self: &Rc<Self>, requested_id: &str, launch: &Launch, child: ChildProcess, quota_credential_at_spawn: String) -> Rc<Worker> {
        let link: Rc<RefCell<Weak<Worker>>> = Rc::default();
        let (adapter, current) = (Rc::downgrade(self), link.clone());
        let known = move || Some((adapter.upgrade()?, current.borrow().upgrade()?));
        // Raw transport traffic (pings, whitespace, non-progress notifications) must not
        // reset an active turn's inactivity watchdog; only track idle worker liveness here.
        let active = known.clone();
        let on_activity = move || {
            if let Some((adapter, worker)) = active()
                && !worker.turn.is_some()
            {
                worker.last_activity_at.set(adapter.now());
            }
        };
        let failed = known.clone();
        let on_failure = move |error: &JsError| {
            if let Some((adapter, worker)) = failed() {
                adapter.fail_worker(&worker, error.clone());
            }
        };
        let (updated, asked, questioned) = (known.clone(), known.clone(), known);
        let connection = AcpClient::default()
            .on_session_update(move |notification| {
                if let Some((adapter, worker)) = updated() {
                    adapter.handle_update(&worker, &notification);
                }
                Ok(())
            })
            .on_request_permission(move |request| {
                let known = asked();
                async move {
                    let Some((adapter, worker)) = known else { return Ok(json!({ "outcome": { "outcome": "cancelled" } })) };
                    Ok(adapter.handle_permission(&worker, &request).await)
                }
            })
            .on_create_elicitation(move |request| {
                let known = questioned();
                async move {
                    let Some((adapter, worker)) = known else { return Ok(json!({ "action": "cancel" })) };
                    Ok(adapter.handle_elicitation(&worker, &request).await)
                }
            })
            .connect(child.stdout(), child.stdin(), stream_options(Rc::new(on_activity), Box::new(on_failure)));
        let now = self.now();
        let worker = Rc::new(Worker {
            child: child.clone(),
            children: engine_children(&child, &self.kill_process_tree),
            connection,
            initialized: Field::default(),
            session_id: Field::default(),
            workspace_path: launch.workspace.clone(),
            launch_key: launch.key.clone(),
            config_key: Field::default(),
            config_options: RefCell::default(),
            default_selection: Field::default(),
            current_mode_id: Field::default(),
            plan_mode_requested: Cell::new(false),
            announce_session: Cell::new(false),
            turn: Field::default(),
            stopped_message_id: Field::default(),
            reserved: Cell::new(false),
            last_turn_handler: Field::default(),
            swarm: RefCell::default(),
            swarm_timer: RefCell::default(),
            swarm_file_cache: RefCell::default(),
            scoped_monitor: Field::default(),
            gone: Deferred::new(),
            wake: RefCell::default(),
            prompt_seq: Cell::new(0),
            tools: RefCell::default(),
            finished_tools: RefCell::default(),
            last_task_markdown: Field::default(),
            pending_permissions: Cell::new(0),
            context_usage: Cell::new(None),
            stderr_tail: RefCell::new(TextTail::new(MAX_STDERR_TAIL_CHARS)),
            last_activity_at: Cell::new(now),
            started_at: now,
            quota_credential_at_spawn,
            removed: Cell::new(false),
            reject_start: Field::default(),
            closing: Field::default(),
            exited: Cell::new(false),
            failure: Field::default(),
        });
        *link.borrow_mut() = Rc::downgrade(&worker);
        // A worker that starts for the same id takes the place of a removed one.
        let replaced = self.workers.borrow_mut().insert(requested_id.to_owned(), worker.clone());
        drop(replaced);

        let told = worker.clone();
        child.stderr().on_data(move |chunk| told.stderr_tail.borrow_mut().push(chunk));
        let fail = |worker: &Rc<Worker>| {
            let (adapter, worker) = (self.clone(), worker.clone());
            move |error: &JsError| adapter.fail_worker(&worker, error.clone())
        };
        let (fail_input, children) = (fail(&worker), worker.children.clone());
        child.stdin().on_error(move |error| {
            // The write that failed may be the first sign that agy is gone.
            children.end(true);
            fail_input(error);
        });
        child.on_error(fail(&worker));
        let (adapter, ended) = (self.clone(), worker.clone());
        child.on_close(move |exit| {
            ended.exited.set(true);
            // Only a death nobody asked for: `close_worker` ends the whole tree.
            ended.children.end(!ended.closing.is_some() && exit.code != Some(0));
            let error = JsError::new(format_exit(ended.stderr_tail.borrow().text(), exit));
            let awaits_answer = ended.reject_start.is_some() || ended.turn.get().is_some_and(|turn| !turn.done.get());
            if !awaits_answer {
                return adapter.fail_worker(&ended, error);
            }
            // In Node the end of the output closes the connection, and tells
            // whoever waits for an answer, before the process reports its close.
            let (adapter, ended) = (adapter.clone(), ended.clone());
            spawn(async move {
                let _ = ended.connection.closed().await;
                tb_js::next_turn().await;
                adapter.fail_worker(&ended, error);
            });
        });
        worker
    }

    async fn start_session(self: &Rc<Self>, worker: &Rc<Worker>, requested_id: &str, launch: &Launch, starting: &Starting) -> Res {
        let limit = self.initialize_timeout_ms;
        let ask = async |method: &'static str, label: &str, params: Value| {
            let request = worker.connection.request(method, params);
            starting.wait(with_timeout(limit, format!("Antigravity ACP {label} timed out after {limit}ms"), request)).await
        };
        let hello = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "clientInfo": { "name": "tarobird", "version": "1" },
            "clientCapabilities": { "elicitation": { "form": {} } },
        });
        let initialized = ask("initialize", "initialize", hello).await?;
        if initialized.f64_prop("protocolVersion") != Some(f64::from(PROTOCOL_VERSION)) {
            let version = to_text(initialized.prop("protocolVersion"));
            bail!("Antigravity ACP negotiated unsupported protocol version {version}");
        }
        worker.initialized.set(Some(Rc::new(initialized.clone())));
        let params = |session_id: Option<&str>, extra: Map<String, Value>| {
            let mut params = Map::new();
            if let Some(session_id) = session_id {
                params.insert("sessionId".to_owned(), session_id.into());
            }
            params.insert("cwd".to_owned(), launch.workspace.as_str().into());
            params.insert("mcpServers".to_owned(), json!([]));
            params.extend(extra);
            Value::Object(params)
        };
        let extra_workspaces = &launch.extra_workspaces;
        // Only session/fork leaves a conversation's earlier extra folders behind. Without it a later
        // turn could not drop these, so they are not given in the first place.
        let extra_directories = acp_extra_workspaces(&initialized, extra_workspaces)?;
        let can_fork = session_capability(&initialized, "fork");
        if !extra_workspaces.is_empty() && !can_fork {
            return Err(extra_workspaces_unsupported("cli_version"));
        }
        let is_new = is_logical_session_id(requested_id);
        let grant = async |session_id: &str| {
            let (grants, session_id, folders) = (self.folder_grants.clone(), session_id.to_owned(), extra_workspaces.clone());
            starting.wait(Promise::start(async move { grants.add(&session_id, &folders).await })).await
        };
        let granted = if is_new {
            None
        } else {
            let (grants, session_id) = (self.folder_grants.clone(), requested_id.to_owned());
            starting.wait(Promise::start(async move { Ok(grants.read(&session_id).await) })).await?
        };
        let result = if is_new {
            let result = ask("session/new", "session/new", params(None, Map::new())).await?;
            let Some(created) = session_id_of(&result) else { bail!("Antigravity ACP session/new returned no session id") };
            grant(created).await?;
            worker.session_id.set(Some(created.to_owned()));
            worker.announce_session.set(true);
            result
        } else if !granted.is_some_and(|granted| granted.iter().all(|folder| *folder == launch.workspace || extra_workspaces.contains(folder))) {
            // The conversation still holds a folder this turn must not have. Continue in a copy that has
            // the same context and only this turn's folders.
            if !can_fork {
                return Err(extra_workspaces_unsupported("cli_version"));
            }
            let result = ask("session/fork", "session/fork", params(Some(requested_id), extra_directories)).await?;
            let copy = session_id_of(&result).filter(|copy| *copy != requested_id && !is_logical_session_id(copy));
            let Some(copy) = copy else { bail!("Antigravity ACP session/fork returned no new session id") };
            grant(copy).await?;
            worker.session_id.set(Some(copy.to_owned()));
            worker.announce_session.set(true);
            result
        } else {
            // session/load would replay the whole history as fresh updates.
            if !session_capability(&initialized, "resume") {
                bail!("This Antigravity CLI does not support ACP session/resume");
            }
            grant(requested_id).await?;
            worker.session_id.set(Some(requested_id.to_owned()));
            ask("session/resume", "session/resume", params(Some(requested_id), Map::new())).await?
        };
        let options = read_select_options(result.prop("configOptions"));
        if let Some(model) = find_option(&options, "model").and_then(|option| option.current_value.clone()).filter(|model| !model.is_empty()) {
            let effort = find_option(&options, "thought_level").and_then(|option| option.current_value.clone());
            worker.default_selection.set(Some((model, effort)));
        }
        *worker.config_options.borrow_mut() = options;
        if let Some(mode) = result.prop("modes").and_then(|modes| modes.str_prop("currentModeId")) {
            worker.current_mode_id.set(Some(mode.to_owned()));
        }
        let check = || if worker.removed.get() { Err(worker.failure.get().unwrap_or_else(no_worker)) } else { Ok(()) };
        check()?;
        worker.reject_start.set(None);
        let session_id = worker.session_id.get().unwrap_or_default();
        self.rekey(worker, &session_id)?;
        if !worker.announce_session.get() {
            self.sync_swarm_from_files_sync(worker);
        }
        // Snapshot pre-existing subagent/task files before any turn runs so newly
        // spawned children/workflows never race with lazy baseline initialization.
        self.ensure_scoped_monitor(worker).prepare_baseline().await?;
        check()
    }

    fn rekey(&self, worker: &Rc<Worker>, session_id: &str) -> Res {
        let mut workers = self.workers.borrow_mut();
        workers.retain(|key, candidate| key == session_id || !Rc::ptr_eq(candidate, worker));
        if workers.get(session_id).is_some_and(|owner| !Rc::ptr_eq(owner, worker) && !owner.removed.get()) {
            bail!("Antigravity conversation {session_id} is already owned by another live worker");
        }
        workers.insert(session_id.to_owned(), worker.clone());
        Ok(())
    }

    /// Bot model/effort/mode for this session through ACP session config.
    pub async fn apply_session_config(&self, worker: &Rc<Worker>, config: &RuntimeConfig, enters_plan_mode: bool) -> Res {
        let key = stringify(&json!([config.model, config.effort]));
        let session_id = worker.session_id.get().unwrap_or_default();
        if !worker.config_key.is(&key) {
            let (model_option, available) = {
                let options = worker.config_options.borrow();
                let option = find_option(&options, "model");
                (option.map(|option| (option.id.clone(), option.current_value.clone())), option.map(|option| option.options.clone()).unwrap_or_default())
            };
            let current_model = model_option.as_ref().and_then(|(_, current)| current.clone());
            let mut model = None;
            let mut level = config.effort.map(|effort| effort.as_str().to_owned());
            if let Some(wanted) = &config.model {
                if available.contains(wanted) {
                    model = Some(wanted.clone());
                } else {
                    let preset = antigravity_preset(wanted).filter(|(family, _)| available.iter().any(|value| value == family));
                    let Some((family, effort)) = preset else { bail!("Antigravity model {wanted} is not available in this CLI") };
                    if let Some(level) = level.filter(|level| level != effort.as_str()) {
                        bail!("Invalid model selection: --model {wanted} conflicts with --effort={level}");
                    }
                    model = Some(family.to_owned());
                    level = Some(effort.as_str().to_owned());
                }
            } else if let Some((default_model, default_effort)) = worker.default_selection.get() {
                // AGY reports its default selection at new/resume. Restore it in an
                // existing worker when the Bot follows the CLI default.
                model = Some(default_model);
                level = level.or(default_effort);
            }
            if let Some(model) = model.as_ref().filter(|model| current_model.as_ref() != Some(model)) {
                let id = model_option.as_ref().map_or("model", |(id, _)| id);
                self.set_config_option(worker, id, model).await?;
            }
            if let Some(level) = level.filter(|level| !level.is_empty()) {
                // Changing the model returns that model's own thinking levels.
                let levels = find_option(&worker.config_options.borrow(), "thought_level").cloned();
                // A model without thinking levels (agy drops the option, e.g. for
                // gpt-oss-120b-medium) runs with the model alone; the effort is skipped.
                if let Some(levels) = levels {
                    if !levels.options.contains(&level) {
                        let model = model.or(current_model).unwrap_or_else(|| "the current model".to_owned());
                        bail!("Invalid model selection: {model} has no \"{level}\" effort (available: {})", levels.options.join(", "));
                    }
                    if levels.current_value.as_ref() != Some(&level) {
                        self.set_config_option(worker, &levels.id, &level).await?;
                    }
                }
            }
            worker.config_key.set(Some(key));
        }
        // TaroBird approval settings define permissions; a stale/auto mode left on
        // the native conversation must not silently change them. Preserve "plan"
        // only while the user is actively inside a `/plan` flow started in this worker.
        let keeps_plan_mode = worker.current_mode_id.is("plan") && (worker.plan_mode_requested.get() || enters_plan_mode);
        if worker.current_mode_id.get().is_some_and(|mode| !mode.is_empty() && mode != "default") && !keeps_plan_mode {
            let request = worker.connection.request("session/set_mode", json!({ "sessionId": session_id, "modeId": "default" }));
            with_timeout(self.initialize_timeout_ms, "Antigravity ACP session/set_mode timed out", request).await?;
            worker.current_mode_id.set(Some("default".to_owned()));
            worker.plan_mode_requested.set(false);
        }
        if enters_plan_mode {
            worker.plan_mode_requested.set(true);
        }
        Ok(())
    }

    async fn set_config_option(&self, worker: &Rc<Worker>, config_id: &str, value: &str) -> Res {
        let params = json!({ "sessionId": worker.session_id.get(), "configId": config_id, "value": value });
        let request = worker.connection.request("session/set_config_option", params);
        let response = with_timeout(self.initialize_timeout_ms, "Antigravity ACP session/set_config_option timed out", request).await?;
        let next = read_select_options(response.prop("configOptions"));
        let mut options = worker.config_options.borrow_mut();
        if next.is_empty() {
            for option in options.iter_mut().filter(|option| option.id == config_id) {
                option.current_value = Some(value.to_owned());
            }
        } else {
            *options = next;
        }
        Ok(())
    }

    /// The process failed or exited by itself. Nothing can be closed any more.
    pub fn fail_worker(self: &Rc<Self>, worker: &Rc<Worker>, error: JsError) {
        worker.failure.fill(error.clone());
        if !worker.removed.get() {
            self.flush_wake(worker);
        }
        if let Some(turn) = worker.turn.get().filter(|turn| !turn.done.get()) {
            let failure = if turn.stop_requested.get() {
                stopped_by_user()
            } else if turn.tool_seen.get() || turn.has_text() {
                incomplete(error.message(), Incomplete::INTERRUPTED)
            } else {
                error
            };
            self.settle_turn(&turn, Some(failure), None);
        }
        if worker.removed.get() {
            return;
        }
        self.remove_worker(worker);
        (self.kill_process_tree)(worker.child.pid(), KillOptions::default());
        worker.release();
    }

    pub fn ensure_scoped_monitor(&self, worker: &Rc<Worker>) -> AntigravityScopedMonitor {
        worker.scoped_monitor.get().unwrap_or_else(|| {
            let (session, live) = (Rc::downgrade(worker), Rc::downgrade(worker));
            let monitor = AntigravityScopedMonitor::new(ScopedMonitorOptions {
                brain_dir: self.brain_dir.clone(),
                get_session_id: Rc::new(move || session.upgrade()?.session_id.get()),
                is_worker_live: Rc::new(move || live.upgrade().is_some_and(|worker| !worker.is_gone())),
                poll_interval_ms: None,
                now: self.now.clone(),
            });
            worker.scoped_monitor.set(Some(monitor.clone()));
            monitor
        })
    }

    fn remove_worker(&self, worker: &Rc<Worker>) {
        worker.removed.set(true);
        self.clear_swarm_ceiling_timer(worker);
        if let Some(monitor) = worker.scoped_monitor.get() {
            spawn(async move { monitor.close(TaskStatus::Stopped).await });
        }
        worker.gone.resolve(());
        if let Some(reject_start) = worker.reject_start.get() {
            reject_start.reject(worker.failure.get().unwrap_or_else(no_worker));
        }
        self.workers.borrow_mut().retain(|_, candidate| !Rc::ptr_eq(candidate, worker));
    }

    /// Ends a worker: session/close for its session (bounded), then stdin, then
    /// the process tree. Every path that ends an `agy acp` process goes here.
    pub fn close_worker(self: &Rc<Self>, worker: &Rc<Worker>, error: Option<JsError>, kill_options: Option<KillOptions>) -> Promise<()> {
        if let Some(closing) = worker.closing.get() {
            return closing;
        }
        let (adapter, ending) = (self.clone(), worker.clone());
        let closing = Promise::start(async move {
            let worker = ending;
            let turn = worker.turn.get();
            if let Some(error) = &error {
                worker.failure.fill(error.clone());
            }
            adapter.remove_worker(&worker);
            adapter.flush_wake(&worker);
            if let Some(turn) = turn.filter(|turn| !turn.done.get()) {
                adapter.settle_turn(&turn, Some(error.unwrap_or_else(|| JsError::new("Antigravity ACP worker was closed"))), None);
            }
            if let Some(monitor) = worker.scoped_monitor.get() {
                monitor.close(TaskStatus::Stopped).await;
            }
            if let Some(session_id) = worker.session_id.get()
                && worker.session_capability("close")
                && !worker.exited.get()
            {
                let request = worker.connection.request("session/close", json!({ "sessionId": session_id }));
                let _ = with_timeout(adapter.close_timeout_ms, "Antigravity ACP session/close timed out", request).await;
            }
            // An input that is gone already is fine: the process tree is ended below.
            worker.child.stdin().end();
            if !worker.exited.get() {
                (adapter.kill_process_tree)(worker.child.pid(), kill_options.unwrap_or_default());
            }
            worker.release();
            Ok(())
        });
        worker.closing.set(Some(closing.clone()));
        closing
    }
}

#[cfg(test)]
mod idle_tests {
    use super::*;
    use crate::antigravity_acp_adapter::AntigravityAcpAdapterOptions;
    use tb_engine_kit::{Env, child::fake::FakeChild};

    #[test]
    fn idle_sweep_rechecks_the_worker_after_reading_swarm_files() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async {
            for change in ["reserved", "activity", "permission", "replaced"] {
                let adapter = Adapter::new(
                    "agy".into(),
                    AntigravityAcpAdapterOptions {
                        child_env: Some(Env::new()),
                        idle_sweep_interval_ms: Some(0),
                        idle_worker_ttl_ms: Some(100),
                        now: Some(Rc::new(|| 1_000.0)),
                        kill_process_tree_fn: Some(Rc::new(|_, _| Promise::resolved(()))),
                        ..Default::default()
                    },
                );
                let launch = Launch { workspace: String::new(), key: String::new(), approval_mode: ApprovalMode::Normal, extra_workspaces: Rc::default() };
                let session = "3dc54fa6-0000-4000-8000-00000000000a";
                let connect = || adapter.connect_worker(session, &launch, FakeChild::new(0).child, String::new());
                let worker = connect();
                worker.session_id.set(Some(session.into()));
                worker.last_activity_at.set(0.0);
                let mut sweep = std::pin::pin!(adapter.reap_idle_workers());
                assert!(futures_util::poll!(&mut sweep).is_pending());
                match change {
                    "reserved" => worker.reserved.set(true),
                    "activity" => worker.last_activity_at.set(999.0),
                    "permission" => worker.pending_permissions.set(1),
                    _ => {
                        connect();
                    }
                }
                sweep.await;
                assert!(!worker.is_gone(), "{change}");
                adapter.destroy().await.unwrap();
            }
        });
    }
}
