//! Reading and copying a saved session through helper processes of its own,
//! and side conversations in a copy.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use async_trait::async_trait;
use futures_util::future::join_all;
use indexmap::IndexSet;
use tb_engine_api::{
    AdapterResponse, AdapterUsage, HistoryBlocked, HistoryBoundary, HistoryChange, HistoryRejection, HistoryResult, HistoryState, HistoryStateInput,
    OpenSideInput, SideCapability, SideMessage, SideReadOnly, SideResidue, SideSession,
};
use tb_engine_kit::acp_connection::{AcpClient, AcpConnection, PROTOCOL_VERSION, request_error_code};
use tb_engine_kit::acp_history_replay::AcpHistoryReplay;
use tb_engine_kit::command_invocation::normalize_executable_command;
use tb_engine_kit::engine_session_restart::observe_engine_process_exit;
use tb_engine_kit::paths::HOST;
use tb_engine_kit::process_tree::KillOptions;
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, bail, fs, json, spawn};
use tb_state::logical_session::is_logical_session_id;

use super::parse::{supports_history_fork, usage_from_prompt};
use super::types::Worker;
use super::worker::stream_options;
use super::{Adapter, HistoryLock, rejection, with_timeout};
use crate::antigravity_side::{AgySide, SideHost, SideNative, SideOptions, SideRun, SideUpdate, agy_cleanup_command, open_agy_side};
use crate::antigravity_swarm::{has_active_swarm_execution, merge_swarm_snapshots, read_swarm_board_files_sync};

const ACP_HISTORY: &str = "AcpHistoryError";

pub fn history_error(reason: HistoryRejection) -> JsError {
    JsError::class(&[ACP_HISTORY], format!("Antigravity history {reason}")).with_data(reason)
}

fn history_rejection(error: &JsError) -> HistoryRejection {
    if error.is(ACP_HISTORY) {
        return error.data().copied().unwrap_or(HistoryRejection::NotReady);
    }
    if request_error_code(error) == Some(-32601) { HistoryRejection::Unsupported } else { HistoryRejection::NotReady }
}

/// The exits of the helper processes of one operation.
type Helpers = Rc<RefCell<Vec<Promise<()>>>>;

/// The session an operation reads, reserved until all its helpers are gone.
struct HistorySource {
    adapter: Rc<Adapter>,
    session_id: String,
    worker: Option<Rc<Worker>>,
    workspace: String,
    signal: AbortSignal,
    helpers: Helpers,
}

impl HistorySource {
    fn assert_current(&self) -> Res {
        let (adapter, id) = (&self.adapter, self.session_id.as_str());
        let reject = |reason| Err(history_error(reason));
        if self.signal.is_aborted() || adapter.destroyed.get() {
            return reject(HistoryRejection::Cancelled);
        }
        let live = adapter.live_worker(id);
        let is_same = match (&live, &self.worker) {
            (Some(live), Some(worker)) => Rc::ptr_eq(live, worker),
            (None, None) => true,
            _ => false,
        };
        let is_working =
            |worker: &Rc<Worker>| worker.turn.is_some() || worker.reserved.get() || worker.closing.is_some() || worker.pending_permissions.get() > 0;
        if adapter.pending_workers.borrow().contains_key(id)
            || adapter.session_restart_pending(id).is_some()
            || !is_same
            || self.worker.as_ref().is_some_and(is_working)
        {
            return reject(HistoryRejection::Busy);
        }
        let has_background_work = |worker: &Rc<Worker>| worker.wake.borrow().is_some() || worker.has_active_scopes() || worker.has_open_background_tools();
        if self.worker.as_ref().is_some_and(has_background_work) {
            return reject(HistoryRejection::BackgroundWork);
        }
        let swarm = match &self.worker {
            Some(worker) => {
                let files = adapter.sync_swarm_from_files_sync(worker);
                let swarm = worker.swarm.borrow();
                merge_swarm_snapshots(swarm.as_ref().map(|swarm| &swarm.state), &files)
            }
            None => merge_swarm_snapshots(None, &read_swarm_board_files_sync(&adapter.brain_dir, id, f64::INFINITY, None).1),
        };
        if adapter.ended_swarm(id).is_none() && has_active_swarm_execution(swarm.as_ref()) {
            return reject(HistoryRejection::BackgroundWork);
        }
        Ok(())
    }

    /// Runs `operate` with a helper process of its own.
    async fn open<T, F: Future<Output = Res<T>>>(&self, operate: impl FnOnce(Rc<HistoryConnection>) -> F) -> Res<T> {
        self.adapter.with_history_connection(&self.workspace, &self.signal, &self.helpers, false, None, operate).await
    }

    /// The digest of what a session replays, which must be listed for the workspace.
    async fn read(&self, native: &HistoryConnection, session_id: &str) -> Res<String> {
        self.adapter.find_history_session(native, session_id, &self.workspace).await?;
        let head = native.load(session_id).await?;
        native.close(session_id).await?;
        Ok(head)
    }

    async fn head(&self) -> Res<String> {
        self.open(async |native| {
            self.adapter.find_history_session(&native, &self.session_id, &self.workspace).await?;
            self.assert_current()?;
            let head = native.load(&self.session_id).await?;
            native.close(&self.session_id).await?;
            self.assert_current()?;
            Ok(head)
        })
        .await
    }

    async fn fork(&self, expected_head: Option<Option<String>>, progress: &ForkProgress) -> Res<HistoryResult> {
        let (source, workspace) = (self.session_id.as_str(), self.workspace.as_str());
        let (head, destination) = self
            .open(async |native| {
                let head = self.read(&native, source).await?;
                if expected_head.is_some_and(|expected| expected.as_ref() != Some(&head)) {
                    return Err(history_error(HistoryRejection::SourceChanged));
                }
                let submit = || {
                    self.assert_current()?;
                    progress.submitted.set(true);
                    Ok(native.connection.request("session/fork", json!({ "sessionId": source, "cwd": workspace, "mcpServers": [] })))
                };
                let fork = native.race(submit, native.timeout_ms).await?;
                let destination = fork.str_prop("sessionId").filter(|id| !id.is_empty() && *id != source && !is_logical_session_id(id));
                let Some(destination) = destination else { return Err(history_error(HistoryRejection::NotReady)) };
                progress.candidate.replace(Some(destination.to_owned()));
                native.opened(destination);
                native.close(destination).await?;
                Ok((head, destination.to_owned()))
            })
            .await?;
        // A fresh process must find the durable fork in the same workspace and
        // replay the same context. Also recheck the source after the native write.
        self.open(async |native| {
            if self.read(&native, &destination).await? != head {
                return Err(history_error(HistoryRejection::NotReady));
            }
            if self.read(&native, source).await? != head {
                return Err(history_error(HistoryRejection::SourceChanged));
            }
            Ok(())
        })
        .await?;
        self.assert_current()?;
        Ok(HistoryResult::Applied { session_id: destination, head: Some(head), boundary: HistoryBoundary::Whole, excluded_input_ids: None })
    }
}

/// How far a fork has come when it fails.
#[derive(Default)]
struct ForkProgress {
    submitted: Cell<bool>,
    candidate: RefCell<Option<String>>,
}

/// A connection to a helper process.
pub struct HistoryConnection {
    connection: AcpConnection,
    workspace: String,
    signal: AbortSignal,
    /// Rejected when the process, its streams or the operation end.
    failed: Promise<()>,
    timeout_ms: u64,
    opened: RefCell<IndexSet<String>>,
    replay: Rc<RefCell<Option<AcpHistoryReplay>>>,
}

impl HistoryConnection {
    /// `timeout_ms` 0 is no limit.
    async fn race(&self, request: impl FnOnce() -> Res<Promise<Value>>, timeout_ms: u64) -> Res<Value> {
        if self.signal.is_aborted() {
            return Err(history_error(HistoryRejection::Cancelled));
        }
        let request = request()?;
        let result = async {
            tokio::select! {
                biased;
                error = rejection(self.failed.clone()) => Err(error),
                result = request => result,
            }
        };
        if timeout_ms == 0 { result.await } else { with_timeout(timeout_ms, "Antigravity history request timed out", result).await }
    }

    async fn ask(&self, method: &'static str, params: Value) -> Res<Value> {
        self.race(|| Ok(self.connection.request(method, params)), self.timeout_ms).await
    }

    async fn load(&self, session_id: &str) -> Res<String> {
        self.replay.replace(Some(AcpHistoryReplay::new(session_id, || history_error(HistoryRejection::NotReady))));
        self.opened(session_id);
        let params = json!({ "sessionId": session_id, "cwd": self.workspace, "mcpServers": [] });
        let loaded = self.ask("session/load", params).await;
        let capture = self.replay.take();
        if loaded?.prop("sessionId").is_some_and(|returned| returned.as_str() != Some(session_id)) {
            return Err(history_error(HistoryRejection::SourceChanged));
        }
        capture.ok_or_else(|| history_error(HistoryRejection::NotReady))?.digest()
    }

    async fn close(&self, session_id: &str) -> Res {
        self.ask("session/close", json!({ "sessionId": session_id })).await?;
        self.opened.borrow_mut().shift_remove(session_id);
        Ok(())
    }
}

#[async_trait(?Send)]
impl SideNative for HistoryConnection {
    async fn call(&self, method: &'static str, params: Value, unlimited: bool) -> Res<Value> {
        self.race(|| Ok(self.connection.request(method, params)), if unlimited { 0 } else { self.timeout_ms }).await
    }

    fn notify(&self, method: &'static str, params: Value) {
        self.connection.notify(method, params);
    }

    fn opened(&self, session_id: &str) {
        self.opened.borrow_mut().insert(session_id.to_owned());
    }
}

impl Adapter {
    pub async fn get_history_state(self: &Rc<Self>, session_id: &str, input: HistoryStateInput) -> HistoryState {
        let head = self.with_history_source(session_id, input.workspace_override, input.signal, async |source| source.head().await).await;
        match head {
            Ok(head) => HistoryState { head: Some(head), fork: Some((true, false)), ..HistoryState::default() },
            Err(error) => match history_rejection(&error) {
                HistoryRejection::Unsupported => HistoryState::default(),
                // session/list can omit print-mode sessions until an actual ACP turn.
                // We already verified whole-fork support during initialization. Keep
                // that action visible but blocked: a successful load alone is not proof
                // of the original workspace. Never synthesize a turn to make it appear.
                HistoryRejection::SourceMissing => {
                    HistoryState { blocked: Some(HistoryBlocked::SourceMissing), fork: Some((true, false)), ..HistoryState::default() }
                }
                reason => {
                    let blocked = match reason {
                        HistoryRejection::Busy => HistoryBlocked::Busy,
                        HistoryRejection::BackgroundWork => HistoryBlocked::BackgroundWork,
                        _ => HistoryBlocked::NotReady,
                    };
                    HistoryState { blocked: Some(blocked), ..HistoryState::default() }
                }
            },
        }
    }

    pub async fn fork_history(self: &Rc<Self>, session_id: &str, input: HistoryChange) -> HistoryResult {
        if input.anchor.is_some() {
            return HistoryResult::rejected(HistoryRejection::Unsupported);
        }
        let progress = ForkProgress::default();
        let (expected_head, signal) = (input.expected_head, input.signal.clone());
        let forked = self.with_history_source(session_id, input.workspace_override, signal, async |source| source.fork(expected_head, &progress).await);
        match forked.await {
            Ok(result) => result,
            Err(_) if progress.submitted.get() => HistoryResult::Unknown { detail: None, candidate_session_id: progress.candidate.take() },
            Err(_) if input.signal.is_some_and(|signal| signal.is_aborted()) => HistoryResult::rejected(HistoryRejection::Cancelled),
            Err(error) => HistoryResult::rejected(history_rejection(&error)),
        }
    }

    async fn with_history_source<T>(
        self: &Rc<Self>,
        session_id: &str,
        workspace_override: Option<String>,
        signal: Option<AbortSignal>,
        operate: impl AsyncFnOnce(&HistorySource) -> Res<T>,
    ) -> Res<T> {
        let reject = |reason| Err(history_error(reason));
        if is_logical_session_id(session_id) || self.destroyed.get() {
            return reject(HistoryRejection::NotReady);
        }
        if self.history_sessions.borrow().contains_key(session_id) {
            return reject(HistoryRejection::Busy);
        }
        let worker = self.live_worker(session_id);
        let initialized = worker.as_ref().and_then(|worker| worker.initialized.get());
        if initialized.is_some_and(|initialized| !supports_history_fork(&initialized)) {
            return reject(HistoryRejection::Unsupported);
        }
        let own = worker.as_ref().map_or(&self.options.workspace_path, |worker| &worker.workspace_path);
        let workspace = HOST.resolve(&[workspace_override.as_ref().unwrap_or(own)]);
        let (cancel, done) = (AbortController::new(), Deferred::new());
        let signal = match signal {
            Some(signal) => AbortSignal::any([signal, cancel.signal()]),
            None => cancel.signal(),
        };
        self.history_sessions.borrow_mut().insert(session_id.to_owned(), HistoryLock { cancel, done: done.promise() });
        let source = HistorySource { adapter: self.clone(), session_id: session_id.to_owned(), worker, workspace, signal, helpers: Rc::default() };
        let result = async {
            source.assert_current()?;
            if let Some(worker) = &source.worker
                && !same_history_workspace(&worker.workspace_path, &source.workspace).await
            {
                return reject(HistoryRejection::SourceChanged);
            }
            source.assert_current()?;
            operate(&source).await
        }
        .await;
        done.resolve(());
        // Termination can time out or fail while native work is still live. Keep
        // the source reserved until every exact helper for it has exited.
        let running: Vec<_> = source.helpers.borrow().iter().filter(|exited| !exited.is_settled()).cloned().collect();
        if running.is_empty() {
            self.history_sessions.borrow_mut().shift_remove(session_id);
        } else {
            let (adapter, session_id) = (self.clone(), session_id.to_owned());
            spawn(async move {
                join_all(running).await;
                adapter.history_sessions.borrow_mut().shift_remove(&session_id);
            });
        }
        result
    }

    async fn find_history_session(&self, native: &HistoryConnection, session_id: &str, workspace: &str) -> Res {
        let mut cursors = HashSet::new();
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let mut params = json!({ "cwd": workspace });
            if let Some(cursor) = &cursor {
                params["cursor"] = cursor.as_str().into();
            }
            let list = native.ask("session/list", params).await?;
            // Some agy versions return sessions from other workspaces despite the
            // filter. Use only the exact bound id and verify its native cwd.
            let found = list.arr_prop("sessions").into_iter().flatten().find(|session| session.str_prop("sessionId") == Some(session_id));
            if let Some(found) = found {
                if !same_history_workspace(found.str_prop("cwd").unwrap_or_default(), workspace).await {
                    return Err(history_error(HistoryRejection::SourceChanged));
                }
                return Ok(());
            }
            let Some(next) = list.str_prop("nextCursor").filter(|next| !next.is_empty()) else {
                return Err(history_error(HistoryRejection::SourceMissing));
            };
            if !cursors.insert(next.to_owned()) {
                break;
            }
            cursor = Some(next.to_owned());
        }
        Err(history_error(HistoryRejection::NotReady))
    }

    /// Runs `operate` on a helper process and ends that process, whatever the
    /// outcome. The caller must not be dropped in between.
    async fn with_history_connection<T, F: Future<Output = Res<T>>>(
        self: &Rc<Self>,
        workspace: &str,
        signal: &AbortSignal,
        helpers: &Helpers,
        is_side: bool,
        update: Option<SideUpdate>,
        operate: impl FnOnce(Rc<HistoryConnection>) -> F,
    ) -> Res<T> {
        if signal.is_aborted() {
            return Err(history_error(HistoryRejection::Cancelled));
        }
        let mut args = vec!["acp", "--add-dir", workspace];
        if is_side {
            args.push("--sandbox");
        }
        let child = self.spawn_acp(&args, workspace)?;
        let exited = observe_engine_process_exit(&child);
        helpers.borrow_mut().push(exited.clone());
        let failure = Deferred::new();
        let fail = || {
            let failure = failure.clone();
            move |error: &JsError| _ = failure.reject(error.clone())
        };
        child.on_error(fail());
        {
            let (exited, failure) = (exited.clone(), failure.clone());
            spawn(async move {
                let _ = exited.await;
                failure.reject(history_error(HistoryRejection::NotReady));
            });
        }
        let _cancelled = signal.on_abort({
            let failure = failure.clone();
            move |_| _ = failure.reject(history_error(HistoryRejection::Cancelled))
        });
        let has_pipes = [0, 1, 2].iter().all(|index| child.stdio(*index).is_some());
        let native = has_pipes.then(|| {
            child.stderr().resume();
            child.stdin().on_error(fail());
            let replay: Rc<RefCell<Option<AcpHistoryReplay>>> = Rc::default();
            let replaying = replay.clone();
            let connection = AcpClient::default()
                .on_session_update(move |params| {
                    if let Some(replay) = &mut *replaying.borrow_mut()
                        && params.str_prop("sessionId") == Some(replay.session_id.as_str())
                        && let Some(update) = params.prop("update")
                    {
                        replay.add(update);
                    }
                    if let Some(update) = &update {
                        update(&params);
                    }
                    Ok(())
                })
                .on_request_permission(async |_| Ok(json!({ "outcome": { "outcome": "cancelled" } })))
                .on_create_elicitation(async |_| Ok(json!({ "action": "decline" })))
                .connect(child.stdout(), child.stdin(), stream_options(Rc::new(|| {}), Box::new(fail())));
            Rc::new(HistoryConnection {
                connection,
                workspace: workspace.to_owned(),
                signal: signal.clone(),
                failed: failure.promise(),
                timeout_ms: self.initialize_timeout_ms.min(5_000),
                opened: RefCell::default(),
                replay,
            })
        });
        let result = async {
            let Some(native) = &native else { return Err(history_error(HistoryRejection::NotReady)) };
            let hello = json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientInfo": { "name": "tarobird", "version": "1" },
                "clientCapabilities": {},
            });
            let initialized = native.ask("initialize", hello).await?;
            if initialized.f64_prop("protocolVersion") != Some(f64::from(PROTOCOL_VERSION)) || !supports_history_fork(&initialized) {
                return Err(history_error(HistoryRejection::Unsupported));
            }
            operate(native.clone()).await
        }
        .await;
        if let Some(native) = native.filter(|_| !exited.is_settled()) {
            let opened = native.opened.borrow().clone();
            let closes = opened.iter().map(|session_id| {
                let request = native.connection.request("session/close", json!({ "sessionId": session_id }));
                with_timeout(self.close_timeout_ms, "Antigravity history session/close timed out", request)
            });
            join_all(closes).await;
        }
        if child.stdio(0).is_some() {
            child.stdin().end();
        }
        if with_timeout(250, "Antigravity history helper did not exit after EOF", exited.clone()).await.is_err() {
            (self.kill_process_tree)(child.pid(), KillOptions::grace(250));
            with_timeout(1_500, "Antigravity history helper exit unconfirmed", exited).await?;
        }
        result
    }

    pub fn side_capability(&self, inherit_tools: bool) -> SideCapability {
        if self.destroyed.get() || !inherit_tools {
            return SideCapability::NONE;
        }
        SideCapability {
            native_context: true,
            read_only: SideReadOnly::Advisory,
            inherits_tools: true,
            concurrent: true,
            residue: SideResidue::DeletedOnClose,
            ..SideCapability::NONE
        }
    }

    pub async fn open_side_session(self: &Rc<Self>, input: OpenSideInput) -> Res<Rc<dyn SideSession>> {
        if !self.side_capability(input.inherit_tools).native_context {
            bail!("unsupported");
        }
        let worker = self.live_worker(&input.source_session_id);
        let own = worker.as_ref().map_or(&self.options.workspace_path, |worker| &worker.workspace_path);
        let workspace = HOST.resolve(&[input.workspace_override.as_ref().unwrap_or(own)]);
        let pending = open_agy_side(SideOptions {
            source: input.source_session_id,
            workspace: workspace.clone(),
            open_signal: input.abort_signal.clone(),
            host: Rc::new(HistorySideHost { adapter: self.clone(), workspace }),
        });
        self.opening_sides.borrow_mut().push(pending.clone());
        let opened = pending.clone().await;
        let result = match opened {
            Ok(side) if self.destroyed.get() || input.abort_signal.is_some_and(|signal| signal.is_aborted()) => match side.dispose().await {
                Ok(()) => Err(JsError::new("cancelled")),
                Err(error) => Err(error),
            },
            Ok(side) => {
                self.side_sessions.borrow_mut().push(side.clone());
                Ok(Rc::new(OpenSide { adapter: self.clone(), side }) as Rc<dyn SideSession>)
            }
            Err(error) => Err(error),
        };
        self.opening_sides.borrow_mut().retain(|known| !known.same(&pending));
        result
    }
}

async fn same_history_workspace(left: &str, right: &str) -> bool {
    if !HOST.is_absolute(left) {
        return false;
    }
    let physical = async |path: &str| fs::realpath(path).await.unwrap_or_else(|_| HOST.resolve(&[path]));
    let (left, right) = tokio::join!(physical(left), physical(right));
    if cfg!(windows) { left.to_lowercase() == right.to_lowercase() } else { left == right }
}

struct HistorySideHost {
    adapter: Rc<Adapter>,
    workspace: String,
}

impl SideHost for HistorySideHost {
    fn connect(&self, signal: AbortSignal, run: SideRun, update: Option<SideUpdate>) -> Promise<()> {
        let (adapter, workspace) = (self.adapter.clone(), self.workspace.clone());
        Promise::start(async move { adapter.with_history_connection(&workspace, &signal, &Helpers::default(), true, update, move |native| run(native)).await })
    }

    fn same_workspace(&self, cwd: &str) -> LocalFuture<'static, bool> {
        let (cwd, workspace) = (cwd.to_owned(), self.workspace.clone());
        Box::pin(async move { same_history_workspace(&cwd, &workspace).await })
    }

    fn usage(&self, result: &Value, config_options: Option<&Value>) -> Option<AdapterUsage> {
        let options = super::parse::read_select_options(config_options);
        let model = super::parse::find_option(&options, "model").and_then(|option| option.current_value.as_deref());
        usage_from_prompt(result, model)
    }

    fn clean(&self, args: &[&str]) -> Promise<String> {
        match &self.adapter.options.side_cleanup_fn {
            Some(clean) => clean(args),
            None => agy_cleanup_command(normalize_executable_command(&self.adapter.executable), &self.workspace, &self.adapter.child_env, args),
        }
    }
}

/// A side conversation the adapter also closes when it is destroyed.
struct OpenSide {
    adapter: Rc<Adapter>,
    side: Rc<AgySide>,
}

#[async_trait(?Send)]
impl SideSession for OpenSide {
    fn native_id(&self) -> &str {
        self.side.native_id()
    }

    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        self.side.send(input).await
    }

    async fn dispose(&self) -> Res {
        let disposed = self.side.dispose().await;
        self.adapter.side_sessions.borrow_mut().retain(|known| !Rc::ptr_eq(known, &self.side));
        disposed
    }
}
