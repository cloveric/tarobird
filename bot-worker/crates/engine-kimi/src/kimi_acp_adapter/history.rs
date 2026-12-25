//! Native history of a Kimi session, and the short-lived helper processes that
//! read or list sessions without a live worker.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::{ExternalSession, HistoryBlocked, HistoryBoundary, HistoryChange, HistoryRejection, HistoryResult, HistoryState, HistoryStateInput};
use tb_engine_kit::acp_connection::{AcpClient, AcpConnection, PROTOCOL_VERSION};
use tb_engine_kit::acp_history_replay::AcpHistoryReplay;
use tb_engine_kit::{TextTail, Utf8Decoder};
use tb_js::json::ValueExt;
use tb_js::promise::{LocalFuture, spawn_quiet};
use tb_js::time::now_ms;
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value, bail, fs, json, path, spawn};
use tb_state::logical_session::is_logical_session_id;

use super::parse::config_option_values;
use super::turn::with_stderr;
use super::types::{Worker, or_rejected};
use super::worker::{config_options, exit_error, has_capability, validate_initialize_response};
use super::{Adapter, HOOK_RELAY_DRAIN_TIMEOUT_MS, HistoryControl, MAX_LISTED_SESSIONS, MAX_STDERR_TAIL_CHARS, kimi_stream, with_timeout};
use crate::kimi_history::{kimi_history_error, kimi_history_rejection, kimi_history_replay};

const HISTORY_HELPER_EXIT_TIMEOUT_MS: u64 = 10_000;
const MAX_HISTORY_LIST_PAGES: usize = 100;

fn not_ready() -> JsError {
    kimi_history_error(HistoryRejection::NotReady)
}

/// The promises of requests that Kimi has not answered yet.
#[derive(Clone, Default)]
struct Unsettled(Rc<RefCell<Vec<Promise<()>>>>);

impl Unsettled {
    fn add(&self, work: Promise<()>) {
        let mut pending = self.0.borrow_mut();
        pending.retain(|earlier| !earlier.is_settled());
        pending.push(work);
    }

    /// Runs `then` now, or as soon as every request has its answer.
    fn when_settled(&self, then: impl FnOnce() + 'static) {
        let pending: Vec<_> = self.0.borrow().iter().filter(|work| !work.is_settled()).cloned().collect();
        if pending.is_empty() {
            return then();
        }
        spawn(async move {
            for work in pending {
                let _ = work.await;
            }
            then();
        });
    }

    fn is_empty(&self) -> bool {
        self.0.borrow().iter().all(Promise::is_settled)
    }
}

/// One native history operation on one session.
struct HistoryContext {
    adapter: Rc<Adapter>,
    connection: AcpConnection,
    worker: Option<Rc<Worker>>,
    workspace: String,
    active: Rc<dyn Fn() -> bool>,
    pending: Unsettled,
}

impl HistoryContext {
    fn assert_current(&self) -> Res {
        let removed = self.worker.as_ref().is_some_and(|worker| worker.removed.get());
        if self.adapter.destroyed.get() || !(self.active)() || removed {
            return Err(not_ready());
        }
        match self.worker.as_ref().and_then(|worker| self.adapter.history_busy(worker)) {
            Some(busy) => Err(kimi_history_error(busy)),
            None => Ok(()),
        }
    }

    /// Asks Kimi. The request goes on, and stays counted, when the wait ends first.
    async fn call<T, F>(&self, request: impl FnOnce() -> F) -> Res<T>
    where
        T: Clone + 'static,
        F: Future<Output = Res<T>> + 'static,
    {
        self.assert_current()?;
        let work = request();
        let native = match self.worker.clone() {
            Some(worker) => Promise::start(async move { worker.or_failure(work).await }),
            None => Promise::start(work),
        };
        let settled = native.clone();
        self.pending.add(Promise::start(async move { settled.await.map(drop) }));
        with_timeout(self.adapter.initialize_timeout_ms, "Kimi history request timed out", native).await
    }

    async fn request(&self, method: &'static str, params: Value) -> Res<Value> {
        self.call(|| self.connection.request(method, params)).await
    }

    /// Finds the session in Kimi's list, in the expected workspace.
    async fn find_session(&self, session_id: &str) -> Res {
        let mut cursor: Option<String> = None;
        let mut cursors = Vec::new();
        for _ in 0..MAX_HISTORY_LIST_PAGES {
            let list = self.request("session/list", json!({ "cwd": null, "cursor": cursor })).await?;
            let source = list.arr_prop("sessions").and_then(|sessions| sessions.iter().find(|session| session.str_prop("sessionId") == Some(session_id)));
            if let Some(source) = source {
                if !same_history_workspace(source.str_prop("cwd").unwrap_or_default(), &self.workspace).await {
                    return Err(kimi_history_error(HistoryRejection::SourceChanged));
                }
                return Ok(());
            }
            let Some(next) = next_cursor(&list) else { return Err(kimi_history_error(HistoryRejection::SourceMissing)) };
            if cursors.contains(&next) {
                break;
            }
            cursors.push(next.clone());
            cursor = Some(next);
        }
        Err(not_ready())
    }

    /// Digest of the whole context Kimi replays for the session.
    async fn read_replay(&self, session_id: &str) -> Res<String> {
        let reader = Rc::new(RefCell::new(kimi_history_replay(session_id)));
        self.adapter.set_history_reader(&self.connection, reader.clone());
        let digest = self.replay(session_id, &reader).await;
        let (adapter, connection) = (self.adapter.clone(), self.connection.clone());
        self.pending.when_settled(move || {
            if adapter.history_reader(&connection).is_some_and(|current| Rc::ptr_eq(&current, &reader)) {
                adapter.forget_history_reader(&connection);
            }
        });
        digest
    }

    async fn replay(&self, session_id: &str, reader: &RefCell<AcpHistoryReplay>) -> Res<String> {
        let source = self.worker.clone().filter(|worker| worker.current_session_id.is(session_id));
        let saved = source.as_ref().and_then(|source| source.config_options.get());
        if source.is_some() && saved.is_none() {
            return Err(not_ready());
        }
        // Kimi 2.7 reconstructs runtime preferences on load. Keep the complete
        // acknowledged settings and MCP list, and restore before releasing the
        // claim. The tracked promise includes late restoration after a timeout.
        let (adapter, connection) = (self.adapter.clone(), self.connection.clone());
        let mcp_servers = if source.is_some() { json!(adapter.mcp_servers) } else { json!([]) };
        let load = json!({ "sessionId": session_id, "cwd": self.workspace, "mcpServers": mcp_servers });
        let session_id = session_id.to_owned();
        self.call(|| async move {
            if let Some(source) = &source {
                source.history_settings_uncertain.set(true);
            }
            let loaded = connection.request("session/load", load).await?;
            if let (Some(source), Some(saved)) = (source, saved) {
                let restored = restore_settings(&adapter, &source, &connection, &session_id, config_options(&loaded), &saved).await?;
                source.config_options.set(Some(Rc::new(restored)));
                source.history_settings_uncertain.set(false);
            }
            Ok(())
        })
        .await?;
        if let Some(worker) = &self.worker {
            self.adapter.drain_kimi_session_updates(worker).await;
        }
        self.assert_current()?;
        // Whatever still arrives for this replay goes into the empty one.
        let session_id = reader.borrow().session_id.clone();
        reader.replace(kimi_history_replay(&session_id)).digest()
    }
}

/// Brings the settings of a loaded session back to the acknowledged ones.
async fn restore_settings(
    adapter: &Adapter,
    source: &Worker,
    connection: &AcpConnection,
    session_id: &str,
    loaded: Vec<Value>,
    saved: &[Value],
) -> Res<Vec<Value>> {
    let mut current = loaded;
    for wanted in saved {
        if adapter.destroyed.get() || source.removed.get() {
            return Err(not_ready());
        }
        let value = wanted.str_prop("currentValue").filter(|_| wanted.str_prop("type") == Some("select"));
        let option = current.iter().find(|option| option.get("id") == wanted.get("id")).filter(|option| option.str_prop("type") == Some("select"));
        let (Some(option), Some(value)) = (option, value) else { return Err(not_ready()) };
        if !config_option_values(option).contains(&value) {
            return Err(not_ready());
        }
        if option.str_prop("currentValue") != Some(value) {
            let change = json!({ "sessionId": session_id, "configId": wanted.get("id"), "value": value });
            current = config_options(&connection.request("session/set_config_option", change).await?);
        }
    }
    let kept = |wanted: &Value| current.iter().any(|option| option.get("id") == wanted.get("id") && option.get("currentValue") == wanted.get("currentValue"));
    if !saved.iter().all(kept) {
        return Err(not_ready());
    }
    Ok(current)
}

fn next_cursor(response: &Value) -> Option<String> {
    response.str_prop("nextCursor").filter(|cursor| !cursor.is_empty()).map(str::to_owned)
}

async fn same_history_workspace(left: &str, right: &str) -> bool {
    async fn physical(value: &str) -> String {
        let resolved = path::resolve(&[value]);
        fs::realpath(&resolved).await.unwrap_or(resolved)
    }
    let (a, b) = (physical(left).await, physical(right).await);
    if cfg!(windows) { a.to_lowercase() == b.to_lowercase() } else { a == b }
}

/// Ends the claim of a history operation on its session.
struct Claim {
    adapter: Rc<Adapter>,
    session_id: String,
    worker: Option<Rc<Worker>>,
    /// Set for reads: ordinary input waits for it.
    drained: Option<Deferred<()>>,
}

impl Claim {
    fn release(self) {
        self.adapter.history_sessions.borrow_mut().remove(&self.session_id);
        if let Some(worker) = &self.worker {
            let mut workers = self.adapter.history_workers.borrow_mut();
            if let Some(at) = workers.iter().position(|known| Rc::ptr_eq(known, worker)) {
                workers.remove(at);
                worker.turn_reservations.set(worker.turn_reservations.get() - 1);
            }
        }
        if let Some(drained) = &self.drained {
            let drains = &self.adapter.history_read_drains;
            if drains.get(&self.session_id).is_some_and(|current| current.same(&drained.promise())) {
                drains.delete(&self.session_id);
            }
            drained.resolve(());
        }
    }
}

/// What a caller of [`Adapter::with_control_connection`] works with.
pub struct Control {
    pub connection: AcpConnection,
    pub initialized: Rc<Value>,
    pub active: Rc<dyn Fn() -> bool>,
}

type HistoryExit = Box<dyn FnOnce(Promise<()>)>;

/// The extra rules of a helper process that reads history.
struct HistoryHelper {
    workspace_path: Option<String>,
    on_exit: HistoryExit,
}

impl Adapter {
    pub(super) fn history_reader(&self, connection: &AcpConnection) -> Option<Rc<RefCell<AcpHistoryReplay>>> {
        self.history_readers.borrow().iter().find(|(known, _)| known.same(connection)).map(|(_, reader)| reader.clone())
    }

    fn set_history_reader(&self, connection: &AcpConnection, reader: Rc<RefCell<AcpHistoryReplay>>) {
        self.forget_history_reader(connection);
        self.history_readers.borrow_mut().push((connection.clone(), reader));
    }

    fn forget_history_reader(&self, connection: &AcpConnection) {
        self.history_readers.borrow_mut().retain(|(known, _)| !known.same(connection));
    }

    pub(super) async fn get_history_state(self: &Rc<Self>, session_id: &str, input: HistoryStateInput) -> HistoryState {
        if is_logical_session_id(session_id) {
            return HistoryState { blocked: Some(HistoryBlocked::NotReady), ..HistoryState::default() };
        }
        let source = session_id.to_owned();
        let read = move |context: Rc<HistoryContext>| -> LocalFuture<'static, Res<HistoryState>> {
            Box::pin(async move { Ok(HistoryState { head: Some(context.read_replay(&source).await?), fork: Some((true, false)), ..HistoryState::default() }) })
        };
        let state = self.with_history_session(session_id, input.workspace_override, input.signal, true, read).await;
        state.unwrap_or_else(|error| {
            let blocked = match kimi_history_rejection(&error) {
                HistoryRejection::Unsupported => None,
                HistoryRejection::Busy => Some(HistoryBlocked::Busy),
                HistoryRejection::BackgroundWork => Some(HistoryBlocked::BackgroundWork),
                HistoryRejection::SourceMissing => Some(HistoryBlocked::SourceMissing),
                _ => Some(HistoryBlocked::NotReady),
            };
            HistoryState { blocked, ..HistoryState::default() }
        })
    }

    pub(super) async fn fork_history(self: &Rc<Self>, session_id: &str, input: HistoryChange) -> HistoryResult {
        if input.anchor.is_some() {
            return HistoryResult::rejected(HistoryRejection::Unsupported);
        }
        if is_logical_session_id(session_id) {
            return HistoryResult::rejected(HistoryRejection::NotReady);
        }
        let submitted = Rc::new(Cell::new(false));
        let candidate = Rc::new(RefCell::new(None::<String>));
        let signal = input.signal.clone();
        let fork = {
            let (submitted, candidate, signal) = (submitted.clone(), candidate.clone(), signal.clone());
            let (source, expected_head) = (session_id.to_owned(), input.expected_head);
            move |context: Rc<HistoryContext>| -> LocalFuture<'static, Res<HistoryResult>> {
                Box::pin(async move {
                    let head = context.read_replay(&source).await?;
                    if expected_head.is_some_and(|expected| expected.as_deref() != Some(&head)) {
                        return Err(kimi_history_error(HistoryRejection::SourceChanged));
                    }
                    context.assert_current()?;
                    tb_js::abort::check(signal.as_ref())?;
                    // There is no await between the last ownership check and this write.
                    submitted.set(true);
                    let fork = context.request("session/fork", json!({ "sessionId": source, "cwd": context.workspace, "mcpServers": [] })).await?;
                    let Some(forked) = fork.str_prop("sessionId").filter(|id| !id.is_empty() && *id != source).map(str::to_owned) else {
                        bail!("Kimi returned no distinct fork");
                    };
                    candidate.replace(Some(forked.clone()));
                    // A list entry and a replayable identical context prove persistence;
                    // no prompt is sent, and the source worker is never rekeyed or killed.
                    context.find_session(&forked).await?;
                    let fork_head = context.read_replay(&forked).await?;
                    context.request("session/close", json!({ "sessionId": forked })).await?;
                    if fork_head != head {
                        bail!("Kimi fork context did not match the source");
                    }
                    Ok(HistoryResult::Applied { session_id: forked, head: Some(fork_head), boundary: HistoryBoundary::Whole, excluded_input_ids: None })
                })
            }
        };
        let result = self.with_history_session(session_id, input.workspace_override, input.signal, false, fork).await;
        result.unwrap_or_else(|error| {
            if submitted.get() {
                return HistoryResult::Unknown { detail: None, candidate_session_id: candidate.take() };
            }
            let cancelled = signal.is_some_and(|signal| signal.is_aborted());
            HistoryResult::rejected(if cancelled { HistoryRejection::Cancelled } else { kimi_history_rejection(&error) })
        })
    }

    fn history_busy(&self, worker: &Rc<Worker>) -> Option<HistoryRejection> {
        if worker.history_settings_uncertain.get() {
            return Some(HistoryRejection::Busy);
        }
        let own = u32::from(self.history_workers.borrow().iter().any(|known| Rc::ptr_eq(known, worker)));
        if worker.pending_turn.is_some() || worker.turn_reservations.get() > own {
            return Some(HistoryRejection::Busy);
        }
        (self.has_kimi_owned_work(worker, now_ms()) || !worker.terminals.is_empty()).then_some(HistoryRejection::BackgroundWork)
    }

    async fn with_history_session<T: Clone + 'static>(
        self: &Rc<Self>,
        session_id: &str,
        workspace_override: Option<String>,
        signal: Option<AbortSignal>,
        read_only: bool,
        operation: impl FnOnce(Rc<HistoryContext>) -> LocalFuture<'static, Res<T>> + 'static,
    ) -> Res<T> {
        if self.destroyed.get() {
            return Err(not_ready());
        }
        if signal.is_some_and(|signal| signal.is_aborted()) {
            return Err(kimi_history_error(HistoryRejection::Cancelled));
        }
        let taken = self.history_sessions.borrow().contains(session_id);
        if taken || self.pending_workers.has(session_id) || self.session_restart_pending(session_id).is_some() {
            return Err(kimi_history_error(HistoryRejection::Busy));
        }
        let worker = self.find_worker_for_hook(session_id);
        if let Some(busy) = worker.as_ref().and_then(|worker| self.history_busy(worker)) {
            return Err(kimi_history_error(busy));
        }
        self.history_sessions.borrow_mut().insert(session_id.to_owned());
        let drained = read_only.then(Deferred::new);
        if let Some(drained) = &drained {
            self.history_read_drains.set(session_id, drained.promise());
        }
        if let Some(worker) = &worker {
            self.history_workers.borrow_mut().push(worker.clone());
            worker.turn_reservations.set(worker.turn_reservations.get() + 1);
        }
        let claim = Claim { adapter: self.clone(), session_id: session_id.to_owned(), worker: worker.clone(), drained };
        let pending = Unsettled::default();
        let run = {
            let (adapter, worker, pending) = (self.clone(), worker.clone(), pending.clone());
            let (session_id, workspace_override) = (session_id.to_owned(), workspace_override.clone());
            move |control: Control| -> LocalFuture<'static, Res<T>> {
                Box::pin(async move { adapter.run_history(session_id, workspace_override, worker, pending, control, operation).await })
            }
        };
        let helper_exit = Rc::new(RefCell::new(None::<Promise<()>>));
        let result = match &worker {
            Some(owner) => match owner.initialized.get() {
                Some(initialized) => {
                    let (adapter, current, session_id) = (self.clone(), owner.clone(), session_id.to_owned());
                    let active = Rc::new(move || adapter.find_worker_for_hook(&session_id).is_some_and(|found| Rc::ptr_eq(&found, &current)));
                    run(Control { connection: owner.connection.clone(), initialized, active }).await
                }
                None => Err(not_ready()),
            },
            None => {
                let exit = helper_exit.clone();
                let on_exit = Box::new(move |exited| drop(exit.replace(Some(exited))));
                self.with_control(Some(HistoryHelper { workspace_path: workspace_override, on_exit }), run).await
            }
        };
        // A timed-out live load can still replay later. Keep both its capture and
        // reservation until native settles; never leak that replay into a turn.
        let helper_exit = helper_exit.take();
        if worker.is_some() && !pending.is_empty() {
            pending.when_settled(move || claim.release());
        } else if let Some(exited) = helper_exit {
            spawn(async move {
                let _ = exited.await;
                claim.release();
            });
        } else {
            claim.release();
        }
        result
    }

    async fn run_history<T>(
        self: Rc<Self>,
        session_id: String,
        workspace_override: Option<String>,
        worker: Option<Rc<Worker>>,
        pending: Unsettled,
        control: Control,
        operation: impl FnOnce(Rc<HistoryContext>) -> LocalFuture<'static, Res<T>>,
    ) -> Res<T> {
        let Control { connection, initialized, active } = control;
        let needed = ["/loadSession", "/sessionCapabilities/list", "/sessionCapabilities/fork", "/sessionCapabilities/close"];
        if !needed.iter().all(|capability| has_capability(&initialized, capability)) {
            return Err(kimi_history_error(HistoryRejection::Unsupported));
        }
        let own_workspace = worker.as_ref().map_or(self.workspace_path.as_str(), |worker| worker.workspace_path.as_str());
        let workspace = path::resolve(&[workspace_override.as_deref().unwrap_or(own_workspace)]);
        if let Some(worker) = worker.as_ref().filter(|_| workspace_override.as_deref().is_some_and(|workspace| !workspace.is_empty()))
            && !same_history_workspace(&workspace, &worker.workspace_path).await
        {
            return Err(kimi_history_error(HistoryRejection::SourceChanged));
        }
        let relay = self.hook_relay_runtime.get().filter(|_| worker.as_ref().is_some_and(|worker| worker.hook_relay_active));
        if let Some(relay) = relay {
            with_timeout(HOOK_RELAY_DRAIN_TIMEOUT_MS, "Kimi history hook relay busy", relay.drain_accepted_events()).await?;
        }
        let context = Rc::new(HistoryContext { adapter: self, connection, worker, workspace, active, pending });
        context.assert_current()?;
        context.find_session(&session_id).await?;
        operation(context).await
    }

    pub(super) async fn wait_for_history_read(&self, session_id: &str, signal: Option<&AbortSignal>) -> Res {
        // A timed-out read still owns its native replay and preference restoration.
        // Preserve ordinary queued input until that exact read drains; mutations
        // have no such gate and continue to fail closed through history_sessions.
        let lifetime = self.history_lifetime.signal();
        tb_js::abort::check(signal)?;
        lifetime.throw_if_aborted()?;
        while let Some(drained) = self.history_read_drains.get(session_id) {
            let lifetime = match signal {
                Some(signal) => AbortSignal::any([signal.clone(), lifetime.clone()]),
                None => lifetime.clone(),
            };
            lifetime.race(drained).await?;
            lifetime.throw_if_aborted()?;
        }
        Ok(())
    }

    pub(super) async fn validate_external_session(self: &Rc<Self>, session_id: String, workspace_override: Option<String>) -> Res<ExternalSession> {
        if is_logical_session_id(&session_id) {
            bail!("A logical Kimi chat session cannot be resumed as an external session");
        }
        let adapter = self.clone();
        self.with_control_connection(move |control| {
            Box::pin(async move {
                let Control { connection, initialized, .. } = control;
                if !has_capability(&initialized, "/sessionCapabilities/list") {
                    bail!("This Kimi ACP version does not support session/list");
                }
                if !has_capability(&initialized, "/loadSession") {
                    bail!("This Kimi ACP version does not support session/load");
                }
                let wanted = workspace_override.filter(|workspace| !workspace.is_empty()).map(|workspace| path::resolve(&[&workspace]));
                // A positive scoped match avoids unrelated pages. A miss or rejection
                // still uses the global read to distinguish a mismatched workspace from
                // a missing session and to support versions without a working filter.
                let scoped = match &wanted {
                    Some(workspace) => find_external_session(&connection, &session_id, Some(workspace)).await.ok().flatten(),
                    None => None,
                };
                let found = match scoped {
                    Some(found) => Some(found),
                    None => find_external_session(&connection, &session_id, None).await?,
                };
                let Some(found) = found else { bail!("Kimi session not found: {session_id}") };
                let actual = path::resolve(&[&found.cwd]);
                if wanted.is_some_and(|wanted| wanted != actual) {
                    bail!("Kimi session workspace mismatch: expected {}", found.cwd);
                }
                connection.request("session/load", json!({ "sessionId": session_id, "cwd": actual, "mcpServers": adapter.mcp_servers })).await?;
                Ok(found)
            })
        })
        .await
    }

    pub(super) async fn list_external_sessions(self: &Rc<Self>, cwd: Option<String>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        let limit = limit.map_or(MAX_LISTED_SESSIONS, |limit| limit.clamp(1, MAX_LISTED_SESSIONS));
        self.with_control_connection(move |control| {
            Box::pin(async move {
                if !has_capability(&control.initialized, "/sessionCapabilities/list") {
                    bail!("This Kimi ACP version does not support session/list");
                }
                let cwd = cwd.filter(|cwd| !cwd.is_empty()).map(|cwd| path::resolve(&[&cwd]));
                let mut sessions = Vec::new();
                let mut cursor = None;
                loop {
                    let response = control.connection.request("session/list", json!({ "cwd": cwd, "cursor": cursor })).await?;
                    for session in response.arr_prop("sessions").into_iter().flatten() {
                        sessions.push(external_session(session));
                        if sessions.len() >= limit {
                            return Ok(sessions);
                        }
                    }
                    cursor = next_cursor(&response);
                    if cursor.is_none() {
                        return Ok(sessions);
                    }
                }
            })
        })
        .await
    }

    /// Runs `operation` on a helper process of its own.
    pub(super) async fn with_control_connection<T: Clone + 'static>(
        self: &Rc<Self>,
        operation: impl FnOnce(Control) -> LocalFuture<'static, Res<T>>,
    ) -> Res<T> {
        self.with_control(None, operation).await
    }

    async fn with_control<T: Clone + 'static>(
        self: &Rc<Self>,
        history: Option<HistoryHelper>,
        operation: impl FnOnce(Control) -> LocalFuture<'static, Res<T>>,
    ) -> Res<T> {
        if history.is_some() && self.destroyed.get() {
            return Err(not_ready());
        }
        let cwd = history.as_ref().and_then(|history| history.workspace_path.as_deref()).unwrap_or(&self.workspace_path);
        let child = self.spawn_acp(self.child_env.clone(), cwd)?;
        let failure: Deferred<()> = Deferred::new();
        let active = Rc::new(Cell::new(true));
        let exited: Deferred<()> = Deferred::new();
        // Ends the process once; the promise settles when that is done.
        let termination: Rc<RefCell<Option<Promise<()>>>> = Rc::default();
        let terminate: Rc<dyn Fn() -> Promise<()>> = {
            let (adapter, pid) = (self.clone(), child.pid());
            Rc::new(move || {
                let running = termination.borrow().clone();
                running.unwrap_or_else(|| {
                    let ending = (adapter.kill_process_tree)(pid);
                    termination.replace(Some(ending.clone()));
                    ending
                })
            })
        };
        // The caller keeps this source reserved if cleanup reaches its bound while
        // the actual process is still alive. Requesting termination is not exit.
        let is_history = history.is_some();
        let finished: Deferred<()> = Deferred::new();
        let control = history.map(|history| {
            (history.on_exit)(exited.promise());
            let (active, failure, terminate) = (active.clone(), failure.clone(), terminate.clone());
            let stop = Rc::new(move || {
                active.set(false);
                failure.reject(JsError::new("Kimi history control stopped"));
                spawn_quiet(terminate());
            });
            let control = Rc::new(HistoryControl { stop, finished: finished.promise() });
            self.history_controls.borrow_mut().push(control.clone());
            control
        });
        let stderr = Rc::new(RefCell::new((Utf8Decoder::default(), TextTail::new(MAX_STDERR_TAIL_CHARS))));
        let tail = stderr.clone();
        child.stderr().on_data(move |bytes| {
            let (decoder, text) = &mut *tail.borrow_mut();
            text.push_str(&decoder.write(bytes));
        });
        let failed = failure.clone();
        child.on_error(move |error| {
            failed.reject(error.clone());
        });
        let (gone, ended) = (exited.clone(), failure.clone());
        child.on_close(move |exit| {
            gone.resolve(());
            ended.reject(exit_error(exit));
        });

        let own: Rc<RefCell<Option<AcpConnection>>> = Rc::default();
        let (adapter, slot) = (self.clone(), own.clone());
        let connection = AcpClient::default()
            .on_request("session/request_permission", |_| async { Ok(json!({ "outcome": { "outcome": "cancelled" } })) })
            .on_session_update(move |notification| {
                let connection = slot.borrow().clone();
                let Some(reader) = connection.and_then(|connection| adapter.history_reader(&connection)) else { return Ok(()) };
                let mut reader = reader.borrow_mut();
                if notification.str_prop("sessionId") == Some(&reader.session_id) {
                    reader.add(notification.get("update").unwrap_or(&Value::Null));
                }
                Ok(())
            })
            .connect(child.stdout(), child.stdin(), kimi_stream(|| ()));
        own.replace(Some(connection.clone()));

        let limit = self.initialize_timeout_ms;
        let work = async {
            let hello = json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientInfo": { "name": "tarocub", "version": "0.1.0" },
                "clientCapabilities": { "session": { "notices": {} } },
            });
            let reply = connection.request("initialize", hello);
            let initialized = with_timeout(limit, format!("Kimi ACP initialize timed out after {limit}ms"), or_rejected(reply, &failure)).await?;
            validate_initialize_response(&initialized)?;
            let still = active.clone();
            let control = Control { connection: connection.clone(), initialized: Rc::new(initialized), active: Rc::new(move || still.get()) };
            let running = Promise::start(operation(control));
            with_timeout(limit, format!("Kimi ACP control request timed out after {limit}ms"), or_rejected(running, &failure)).await
        };
        let result = work.await.map_err(|error| with_stderr(&error, stderr.borrow().1.text()));

        active.set(false);
        self.forget_history_reader(&connection);
        let Some(control) = control.filter(|_| is_history) else {
            self.kill(child.pid());
            finished.resolve(());
            return result;
        };
        let stopping = terminate();
        let gone = exited.promise();
        let stopped = Promise::start(async move {
            stopping.await?;
            gone.await
        });
        // Keep the control visible until real exit, including after a bounded
        // cleanup failure. A submitted fork then remains unknown to its caller.
        let (adapter, ended, gone) = (self.clone(), stopped.clone(), exited.promise());
        spawn(async move {
            if ended.await.is_err() {
                let _ = gone.await;
            }
            adapter.history_controls.borrow_mut().retain(|known| !Rc::ptr_eq(known, &control));
        });
        if with_timeout(HISTORY_HELPER_EXIT_TIMEOUT_MS, "Kimi history helper did not exit", stopped).await.is_err() {
            finished.reject(not_ready());
            return Err(not_ready());
        }
        finished.resolve(());
        if self.destroyed.get() {
            return Err(not_ready());
        }
        result
    }
}

fn external_session(session: &Value) -> ExternalSession {
    let text = |key: &str| session.str_prop(key).filter(|text| !text.is_empty()).map(str::to_owned);
    ExternalSession {
        session_id: session.str_prop("sessionId").unwrap_or_default().to_owned(),
        cwd: session.str_prop("cwd").unwrap_or_default().to_owned(),
        title: text("title"),
        updated_at: text("updatedAt"),
    }
}

async fn find_external_session(connection: &AcpConnection, session_id: &str, cwd: Option<&str>) -> Res<Option<ExternalSession>> {
    let mut cursor = None;
    loop {
        let response = connection.request("session/list", json!({ "cwd": cwd, "cursor": cursor })).await?;
        let sessions = response.arr_prop("sessions").into_iter().flatten();
        if let Some(found) = sessions.into_iter().find(|session| session.str_prop("sessionId") == Some(session_id)) {
            return Ok(Some(external_session(found)));
        }
        cursor = next_cursor(&response);
        if cursor.is_none() {
            return Ok(None);
        }
    }
}
