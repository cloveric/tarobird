//! The processes: finding or starting the one for a session, losing it, and
//! closing it.
use std::rc::Rc;

use tb_engine_api::errors::{EXTRA_WORKSPACES_UNSUPPORTED, Incomplete, TURN_CANCELLED, incomplete, last_error_line, start_failed, turn_cancelled};
use tb_engine_api::{UserMessageInput, is_aborted};
use tb_engine_kit::acp_connection::{AcpClient, PROTOCOL_VERSION, REQUEST_ERROR, StreamOptions, request_error_code, session_capability};
use tb_engine_kit::acp_extra_workspaces::acp_extra_workspaces;
use tb_engine_kit::turn_cancellation::APP_STOP_PROCESS_GRACE_MS;
use tb_engine_kit::{ChildProcess, Env, SpawnOptions};
use tb_js::json::{Map, ValueExt, stringify};
use tb_js::time::{now_ms, sleep};
use tb_js::{Deferred, JsError, Promise, Res, Value, bail, json, obj};
use tb_protocol::approval_mode::ApprovalMode;

use super::parse::{Permission, as_acp_error, find_config_option, is_missing_session_error, normalize_config_options};
use super::types::{SubagentStatus, Worker};
use super::{ACP_TIMEOUT, CHILD_SESSION_UPDATES, MAX_ACP_LINE_BYTES, OpenCodeAcpAdapter, STOPPED_BY_USER, is_logical_session, or_failed, with_timeout};
use crate::js_values::member;

pub(super) fn launch_key(workspace: &str, config_content: &str, extra_workspaces: &[String]) -> String {
    let extra = if extra_workspaces.is_empty() { String::new() } else { format!("\0{}", stringify(extra_workspaces)) };
    format!("{workspace}\0{config_content}{extra}")
}

/// `on_activity` hears about every chunk and message, `on_failure` when the
/// output cannot be read any further.
pub fn stream_options(on_activity: impl Fn() + 'static, on_failure: impl Fn(&JsError) + 'static) -> StreamOptions {
    StreamOptions {
        max_frame_bytes: MAX_ACP_LINE_BYTES,
        overflow_message: "OpenCode ACP output exceeded the maximum line size".to_owned(),
        invalid_json_message: Box::new(|_| "OpenCode ACP emitted invalid JSON".to_owned()),
        on_activity: Rc::new(on_activity),
        on_failure: Some(Box::new(on_failure)),
    }
}

/// `null` for a stream or process that ended without one.
fn shown<T: ToString>(value: Option<T>) -> String {
    value.map_or_else(|| "null".to_owned(), |value| value.to_string())
}

impl Worker {
    pub fn with_stderr(&self, error: JsError) -> JsError {
        self.stderr_tail.borrow().explain(error, "OpenCode")
    }

    /// Work that belongs to the engine itself; a Bot with some is not idle.
    pub fn has_native_work(&self) -> bool {
        self.is_busy() || self.pending_permissions.get() > 0 || self.wake.borrow().is_some() || self.has_active_subagents() || self.has_running_shells()
    }

    /// A request that ends with the process while it starts.
    async fn start_request(&self, failed: &Promise<Value>, method: &'static str, params: Value, timeout_ms: u64, message: &str) -> Res<Value> {
        let (answer, failed) = (self.connection().request(method, params), failed.clone());
        with_timeout(Promise::start(or_failed(answer, failed)), timeout_ms, message).await
    }
}

impl OpenCodeAcpAdapter {
    /// `without_pipes`: the error for a process that cannot be talked to.
    pub(super) fn spawn_acp(&self, workspace: &str, env: Env, without_pipes: &str) -> Res<ChildProcess> {
        let options = SpawnOptions { cwd: Some(workspace.to_owned()), env: Some(env), windows_hide: true, ..SpawnOptions::default() };
        let child = (self.0.spawn_fn)(&self.0.executable, &["acp".to_owned()], options)?;
        if child.stdio(0).is_none() || child.stdio(1).is_none() {
            self.kill(child.pid(), Some(500));
            bail!("{without_pipes}");
        }
        Ok(child)
    }

    pub(super) async fn ensure_worker_with_abort(
        &self,
        session_key: &str,
        workspace: &str,
        approval_mode: ApprovalMode,
        input: &UserMessageInput,
    ) -> Res<Rc<Worker>> {
        let cancelled = || turn_cancelled(STOPPED_BY_USER);
        if is_aborted(input.abort_signal.as_ref()) {
            return Err(cancelled());
        }
        // Goes on after an abort: others may wait for the same process.
        let ensured = Promise::start(self.clone().ensure_worker(session_key.to_owned(), workspace.to_owned(), approval_mode, input.clone()));
        let Some(signal) = &input.abort_signal else { return ensured.await };

        let aborted = Deferred::<Rc<Worker>>::new();
        let _listener = signal.on_abort({
            let (adapter, session_key, aborted) = (self.clone(), session_key.to_owned(), aborted.clone());
            move |_| {
                let error = cancelled();
                if let Some(starting) = adapter.worker(&session_key).filter(|worker| worker.is_starting()) {
                    // The App's own stop has the same grace period as every other abort.
                    adapter.close_worker(&starting, Some(error.clone()), Some(APP_STOP_PROCESS_GRACE_MS));
                }
                aborted.reject(error);
            }
        });
        tokio::select! {
            biased;
            result = ensured => result,
            result = aborted.promise() => result,
        }
    }

    async fn ensure_worker(self, session_key: String, workspace: String, approval_mode: ApprovalMode, input: UserMessageInput) -> Res<Rc<Worker>> {
        let env = self.build_spawn_env(Permission::Mode(approval_mode), &workspace, input.extra_env.as_deref().unwrap_or_default());
        let launch_key = launch_key(&workspace, env.get("OPENCODE_CONFIG_CONTENT").unwrap_or_default(), &input.extra_workspaces);
        let busy = || JsError::new("OpenCode session is busy while updating runtime settings");
        loop {
            let inflight = self.0.pending_workers.borrow().get(&session_key).cloned();
            if let Some(inflight) = inflight {
                let worker = match inflight.clone().await {
                    Ok(worker) => worker,
                    Err(error) => {
                        let gone = !self.0.pending_workers.borrow().get(&session_key).is_some_and(|current| current.same(&inflight));
                        // Someone else's stop is not this message's.
                        if error.is(TURN_CANCELLED) && !is_aborted(input.abort_signal.as_ref()) && gone {
                            continue;
                        }
                        return Err(error);
                    }
                };
                if !worker.is_gone() {
                    if worker.launch_key == launch_key {
                        worker.released.set(false);
                        return Ok(worker);
                    }
                    if worker.is_busy() {
                        return Err(busy());
                    }
                    self.close_worker(&worker, None, None).await?;
                }
                continue;
            }

            if let Some(existing) = self.worker(&session_key).filter(|worker| !worker.is_gone() && !worker.is_starting()) {
                if existing.launch_key == launch_key {
                    existing.released.set(false);
                    return Ok(existing);
                }
                if existing.is_busy() {
                    return Err(busy());
                }
                self.close_worker(&existing, None, None).await?;
                continue;
            }

            if is_aborted(input.abort_signal.as_ref()) {
                return Err(turn_cancelled(STOPPED_BY_USER));
            }
            if self.0.destroyed.get() {
                bail!("OpenCode ACP adapter has been destroyed");
            }

            let launch = (env.clone(), launch_key.clone());
            let starting = Promise::start(self.clone().start_worker(session_key.clone(), workspace.clone(), approval_mode, input.clone(), launch));
            self.0.pending_workers.borrow_mut().insert(session_key.clone(), starting.clone());
            let result = starting.clone().await;
            let mut pending = self.0.pending_workers.borrow_mut();
            if pending.get(&session_key).is_some_and(|current| current.same(&starting)) {
                pending.shift_remove(&session_key);
            }
            return result;
        }
    }

    async fn start_worker(
        self,
        session_key: String,
        workspace: String,
        approval_mode: ApprovalMode,
        input: UserMessageInput,
        (env, launch_key): (Env, String),
    ) -> Res<Rc<Worker>> {
        // The callback's own failure replaces the one it is told about.
        let failed = |error: JsError| -> JsError {
            match input.on_pre_input_startup_failure.as_ref().map(|failed| failed(&error)) {
                Some(Err(replacement)) => replacement,
                _ => error,
            }
        };
        if self.0.destroyed.get() {
            bail!("OpenCode ACP adapter has been destroyed");
        }
        if let Some(assert_current) = &input.assert_before_child_spawn {
            assert_current()?;
        }
        let mcp_servers = self.resolve_mcp_servers(&env);
        let child = self.spawn_acp(&workspace, env, "OpenCode ACP child process did not expose stdio pipes").map_err(failed)?;

        let start_failure = Deferred::<Value>::new();
        let worker = Rc::new(Worker::new(child, &workspace, approval_mode, launch_key, start_failure.clone()));
        self.connect_worker(&worker);
        self.0.workers.borrow_mut().insert(session_key.clone(), worker.clone());

        match self.open_session(&worker, &session_key, &workspace, mcp_servers, &input, &start_failure.promise()).await {
            Ok(()) => Ok(worker),
            Err(error) => {
                *worker.reject_start.borrow_mut() = None;
                let normalized = self.start_failure(&worker, as_acp_error(&error)).await;
                self.close_worker(&worker, Some(normalized.clone()), None).await?;
                Err(failed(normalized))
            }
        }
    }

    /// Why OpenCode did not come up: what it said about it, or that it said nothing.
    async fn start_failure(&self, worker: &Worker, error: JsError) -> JsError {
        if error.is(TURN_CANCELLED) || error.is(EXTRA_WORKSPACES_UNSUPPORTED) || worker.is_closing() || self.0.destroyed.get() {
            return error;
        }
        let told = |reason, detail: String| start_failed(worker.with_stderr(error.clone()).message(), "OpenCode", reason, detail);
        if error.is(ACP_TIMEOUT) {
            return told("silent", (self.0.initialize_timeout_ms as f64 / 1000.0).round().to_string());
        }
        if error.cause().is_some_and(|cause| cause.is(REQUEST_ERROR)) {
            return told("failed", error.message().to_owned());
        }
        if worker.child.pid().is_none() {
            return worker.with_stderr(error);
        }
        // Its last words can arrive after the news of its end.
        if worker.stderr_tail.borrow().text().is_empty() {
            sleep(100).await;
        }
        let said = last_error_line(worker.stderr_tail.borrow().text());
        told("failed", said)
    }

    fn connect_worker(&self, worker: &Rc<Worker>) {
        let child = worker.child.clone();
        let handler = || (self.clone(), worker.clone());
        // The stream is part of the worker's own connection: only the client's
        // handlers, which end with the stream, may keep the worker alive.
        let activity = worker.last_activity_at.clone();
        let (owner, failing) = (self.clone(), Rc::downgrade(worker));
        let options = stream_options(
            move || activity.set(now_ms()),
            move |error| {
                if let Some(worker) = failing.upgrade() {
                    owner.fail_worker(&worker, error.clone());
                }
            },
        );
        let (updates, children, permissions, questions) = (handler(), handler(), handler(), handler());
        let connection = AcpClient::default()
            .on_session_update(move |notification| {
                updates.0.handle_update(&updates.1, &notification);
                Ok(())
            })
            .on_extension("opencode/session/child_update", move |told| {
                children.0.handle_child_notification(&children.1, &told);
                Ok(())
            })
            .on_request_permission(move |request| permissions.0.clone().handle_permission(permissions.1.clone(), request))
            .on_create_elicitation(move |request| questions.0.clone().handle_elicitation(questions.1.clone(), request))
            .connect(child.stdout(), child.stdin(), options);
        worker.set_connection(connection);

        let own = worker.clone();
        child.stderr().on_data(move |chunk| own.stderr_tail.borrow_mut().push(chunk));
        let (adapter, own) = handler();
        child.stdin().on_error(move |error| {
            if !own.removed.get() && !own.is_closing() {
                adapter.fail_worker(&own, own.with_stderr(error.clone()));
            }
        });
        let (adapter, own) = handler();
        child.on_error(move |error| {
            own.exited.set(true);
            adapter.fail_worker(&own, own.with_stderr(error.clone()));
        });
        let (adapter, own) = handler();
        child.on_exit(move |exit| {
            own.exited.set(true);
            if !own.removed.get() && !own.is_closing() {
                let (code, signal) = (shown(exit.code), shown(exit.signal.map(|signal| signal.name())));
                let error = JsError::new(format!("OpenCode ACP exited unexpectedly (code={code}, signal={signal})"));
                adapter.fail_worker(&own, own.with_stderr(error));
            }
        });
    }

    async fn open_session(
        &self,
        worker: &Rc<Worker>,
        session_key: &str,
        workspace: &str,
        mcp_servers: Vec<Value>,
        input: &UserMessageInput,
        failure: &Promise<Value>,
    ) -> Res {
        let timeout_ms = self.0.initialize_timeout_ms;
        let hello = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "clientInfo": { "name": "tarobot", "version": "0.1.0" },
            "clientCapabilities": {
                "elicitation": { "form": {} },
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false,
                "_meta": { CHILD_SESSION_UPDATES: true },
            },
        });
        let initialized = worker.start_request(failure, "initialize", hello, timeout_ms, "OpenCode ACP initialize timed out").await?;
        *worker.initialized.borrow_mut() = initialized.clone();
        let folders = acp_extra_workspaces(&initialized, &input.extra_workspaces)?;

        let create = async || -> Res {
            let params = obj! { "cwd": workspace, "mcpServers": mcp_servers.clone(), ..folders.clone() };
            let created = worker.start_request(failure, "session/new", params, timeout_ms, "OpenCode ACP session/new timed out").await?;
            *worker.session_id.borrow_mut() = member(&created, "sessionId")?.and_then(Value::as_str).map(str::to_owned);
            worker.announce_session.set(true);
            worker.set_goal(None);
            worker.fresh_cost_ledger.set(true);
            *worker.config_options.borrow_mut() = normalize_config_options(created.prop("configOptions"));
            Ok(())
        };

        if is_logical_session(session_key) {
            create().await?;
        } else {
            let known: Map<String, Value> = folders.clone();
            let attach = async |method: &'static str, message: &str| {
                let params = obj! { "sessionId": session_key, "cwd": workspace, "mcpServers": mcp_servers.clone(), ..known.clone() };
                worker.start_request(failure, method, params, timeout_ms, message).await
            };
            let supports_load = initialized.pointer("/agentCapabilities/loadSession") != Some(&Value::Bool(false));
            let resumed = if session_capability(&initialized, "resume") {
                match attach("session/resume", "OpenCode ACP session/resume timed out").await {
                    Err(error) if request_error_code(&error) == Some(-32601) && supports_load => None,
                    other => Some(other),
                }
            } else {
                None
            };
            let loaded = match resumed {
                Some(result) => result,
                None => attach("session/load", "OpenCode ACP session/load timed out").await,
            };
            let loaded = match loaded {
                Ok(loaded) => loaded,
                Err(error) if is_missing_session_error(&error) => {
                    create().await?;
                    Value::Null
                }
                Err(error) => return Err(error),
            };
            if worker.session().is_none() {
                *worker.session_id.borrow_mut() = Some(session_key.to_owned());
                *worker.config_options.borrow_mut() = normalize_config_options(loaded.prop("configOptions"));
            }
        }

        if worker.removed.get() || self.0.destroyed.get() {
            return Err(worker.unavailable());
        }

        let model = find_config_option(&worker.config_options.borrow(), "model", "model").and_then(|option| option.current_value.clone());
        *worker.default_model.borrow_mut() = model;
        worker.opened_at.set(now_ms());
        *worker.reject_start.borrow_mut() = None;

        let mut workers = self.0.workers.borrow_mut();
        workers.insert(session_key.to_owned(), worker.clone());
        if let Some(session_id) = worker.session().filter(|id| id != session_key) {
            workers.insert(session_id, worker.clone());
        }
        Ok(())
    }

    /// The process is lost: ends its turn and forgets it.
    pub(super) fn fail_worker(&self, worker: &Rc<Worker>, error: JsError) {
        worker.failure.borrow_mut().get_or_insert_with(|| error.clone());
        worker.seal_all_open_subagents(SubagentStatus::Stopped);
        worker.pending_subagent_tools.borrow_mut().clear();
        worker.fail_open_turn(|turn| {
            if turn.stop_requested.get() {
                turn.stop_reason.borrow().clone().unwrap_or_else(|| turn_cancelled(STOPPED_BY_USER))
            } else if turn.has_output() {
                incomplete(error.message(), Incomplete::INTERRUPTED)
            } else {
                error.clone()
            }
        });
        if worker.removed.get() {
            return;
        }
        self.remove_worker(worker);
        self.kill(worker.child.pid(), Some(500));
    }

    fn remove_worker(&self, worker: &Rc<Worker>) {
        worker.removed.set(true);
        let starting = worker.reject_start.borrow().clone();
        if let Some(starting) = starting {
            starting.reject(worker.unavailable());
        }
        self.0.workers.borrow_mut().retain(|_, candidate| !Rc::ptr_eq(candidate, worker));
    }

    /// Ends the worker's turn, asks OpenCode to close the session, then stops
    /// the process. `grace_ms: None` is the default of `kill_process_tree`.
    pub(super) fn close_worker(&self, worker: &Rc<Worker>, error: Option<JsError>, grace_ms: Option<u64>) -> Promise<()> {
        let closing = worker.closing.borrow().clone();
        if let Some(closing) = closing {
            return closing;
        }
        let (adapter, own) = (self.clone(), worker.clone());
        let closing = Promise::start(async move {
            let worker = own;
            drop(worker.wake.borrow_mut().take());
            let sealed = worker.seal_all_open_subagents(SubagentStatus::Stopped);
            worker.pending_subagent_tools.borrow_mut().clear();
            if let Some(error) = &error {
                worker.failure.borrow_mut().get_or_insert_with(|| error.clone());
            }
            adapter.remove_worker(&worker);
            worker.fail_open_turn(|turn| {
                if turn.stop_requested.get() {
                    let reason = turn.stop_reason.borrow().clone();
                    reason.or(error).unwrap_or_else(|| turn_cancelled(STOPPED_BY_USER))
                } else {
                    error.unwrap_or_else(|| JsError::new("OpenCode ACP worker was closed"))
                }
            });
            let _ = sealed.await;
            if let Some(session_id) = worker.session().filter(|_| worker.session_capability("close") && !worker.exited.get()) {
                let closed = worker.connection().request("session/close", json!({ "sessionId": session_id }));
                let _ = with_timeout(closed, adapter.0.close_timeout_ms, "OpenCode ACP session/close timed out").await;
            }
            drop(worker.child.stdin().end());
            if !worker.exited.get() {
                adapter.kill(worker.child.pid(), grace_ms);
            }
            Ok(())
        });
        *worker.closing.borrow_mut() = Some(closing.clone());
        closing
    }

    pub(super) async fn reap_idle_workers(self) {
        if self.0.workers.borrow().is_empty() {
            return;
        }
        let approval_mode = self.load_runtime_config(None, None).await.ok().map(|config| config.approval_mode);
        let now = now_ms();
        for worker in self.all_workers() {
            if worker.removed.get() || worker.is_starting() || worker.has_native_work() {
                continue;
            }
            // The next message starts another process in these cases.
            let unusable = worker.released.get() || approval_mode.is_some_and(|mode| mode != worker.approval_mode);
            if !unusable && now - worker.last_activity_at.get() < self.0.idle_worker_ttl_ms as i64 {
                continue;
            }
            self.close_worker(&worker, None, None);
        }
    }

    pub(super) async fn destroy_internal(self) -> Res {
        self.0.sweep_timer.borrow_mut().take();
        let destroyed = || Some(JsError::new("Adapter destroyed"));
        for worker in self.all_workers() {
            if worker.is_starting() {
                self.close_worker(&worker, destroyed(), None);
            }
        }
        let pending: Vec<_> = self.0.pending_workers.borrow().values().cloned().collect();
        let mut created = Vec::new();
        for starting in pending {
            created.extend(starting.await.ok());
        }
        let mut workers = self.all_workers();
        for worker in created {
            if !workers.iter().any(|known| Rc::ptr_eq(known, &worker)) {
                workers.push(worker);
            }
        }
        let closing: Vec<_> = workers.iter().map(|worker| self.close_worker(worker, destroyed(), None)).collect();
        let sides = self.0.side_processes.borrow().clone();
        // Failed startup disposes the child before rejecting. Successful startup
        // registers it in titles before resolving, even if retirement won the race.
        let opening = self.0.opening_titles.borrow().clone();
        for pending in opening {
            let _ = pending.await;
        }
        let titles = self.0.titles.borrow().clone();
        let disposing: Vec<_> = sides.iter().map(|side| side.dispose()).chain(titles.into_iter().map(|title| self.close_title(title))).collect();
        for work in closing {
            work.await?;
        }
        for work in disposing {
            let _ = work.await;
        }
        self.0.workers.borrow_mut().clear();
        self.0.pending_workers.borrow_mut().clear();
        Ok(())
    }
}
