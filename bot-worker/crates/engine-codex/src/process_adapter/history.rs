//! Native history. `codex exec` has no history interface; the app-server has. A
//! temporary app-server on the same Codex home reads and forks the thread, as
//! it does for goals. This adapter never learns which turn an input became
//! (exec does not say), so it emits no anchors and offers only a fork of the
//! whole thread.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures_util::future::{join_all, try_join_all};
use tb_engine_api::errors::history_busy;
use tb_engine_api::{EngineAdapter, HistoryBlocked, HistoryChange, HistoryRejection, HistoryResult, HistoryState, HistoryStateInput};
use tb_engine_kit::SpawnFn;
use tb_js::promise::LocalFuture;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, bail, time};
use tb_state::logical_session::is_logical_session_id;

use super::ProcessCodexAdapter;
use crate::app_server::{CodexAppServerAdapter, WriteGuard};

const HELPER_CLOSE_LIMIT_MS: u64 = 10_000;
const CANCELLED: &str = "Codex history operation cancelled";
const HELPER_LEFT: &str = "Codex history helper did not exit";

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Read,
    Fork,
}

pub(super) struct HistoryOperation {
    kind: Kind,
    lifetime: AbortController,
    server: RefCell<Option<CodexAppServerAdapter>>,
    pub finished: Deferred<()>,
}

impl HistoryOperation {
    pub fn stop(&self) {
        self.lifetime.abort_with(JsError::new(CANCELLED));
        let server = self.server.borrow().clone();
        if let Some(server) = server {
            drop(server.shut_down(None, None));
        }
    }
}

#[derive(Clone)]
struct Outcome<T> {
    value: Option<T>,
    cancelled: bool,
    submitted: bool,
    cleanup_failed: bool,
}

impl<T> Outcome<T> {
    /// The answer, when nothing about it is in doubt.
    fn certain(&self) -> Option<&T> {
        self.value.as_ref().filter(|_| !self.cancelled && !self.cleanup_failed)
    }
}

type Operation<T> = Box<dyn FnOnce(CodexAppServerAdapter, AbortSignal) -> LocalFuture<'static, Res<T>>>;

impl ProcessCodexAdapter {
    fn is_history_blocked(&self) -> bool {
        self.running_turns.get() > 0 || !self.history_operations.borrow().is_empty()
    }

    fn forget_operation(&self, operation: &Rc<HistoryOperation>) {
        self.history_operations.borrow_mut().retain(|known| !Rc::ptr_eq(known, operation));
    }

    /// Each temporary app-server belongs to one operation, not to future turns.
    /// Guard both spawn and writes: cancelling during asynchronous startup must
    /// not let an app-server start later and submit a history change.
    fn with_history_app_server<T: Clone + 'static>(
        &self,
        kind: Kind,
        workspace_override: Option<String>,
        signal: Option<AbortSignal>,
        run: Operation<T>,
    ) -> Promise<Outcome<T>> {
        let (this, operation) =
            (self.clone(), Rc::new(HistoryOperation { kind, lifetime: AbortController::new(), server: RefCell::default(), finished: Deferred::new() }));
        self.history_operations.borrow_mut().push(operation.clone());
        let (active, submitted) = (Rc::new(Cell::new(true)), Rc::new(Cell::new(false)));
        // Caller cancellation after a submitted mutation must not discard its
        // answer. Owner shutdown still stops the helper and reports uncertainty.
        let caller_abort = {
            let (operation, submitted) = (operation.clone(), submitted.clone());
            move || {
                if !submitted.get() {
                    operation.stop();
                }
            }
        };
        let listener = signal.as_ref().map(|signal| {
            let caller_abort = caller_abort.clone();
            signal.on_abort(move |_| caller_abort())
        });
        if tb_engine_api::is_aborted(signal.as_ref()) {
            caller_abort();
        }
        let guard = {
            let (active, signal) = (active.clone(), operation.lifetime.signal());
            move || -> Res {
                if !active.get() || signal.is_aborted() {
                    bail!("{CANCELLED}");
                }
                Ok(())
            }
        };
        let closed: Rc<RefCell<Vec<Promise<_>>>> = Rc::default();
        let spawn: SpawnFn = {
            let (guard, spawn, closed) = (guard.clone(), self.spawn_codex.clone(), closed.clone());
            Rc::new(move |command, args, options| {
                guard()?;
                let child = spawn(command, args, options)?;
                closed.borrow_mut().push(child.closed());
                Ok(child)
            })
        };
        let write_guard: WriteGuard = {
            let (guard, submitted) = (guard.clone(), submitted.clone());
            Rc::new(move |method| {
                guard()?;
                if method == Some("thread/fork") {
                    submitted.set(true);
                }
                Ok(())
            })
        };
        Promise::start(async move {
            let result = async {
                guard()?;
                let server = this.create_app_server(workspace_override.as_deref(), Some(spawn), Some(write_guard));
                *operation.server.borrow_mut() = Some(server.clone());
                run(server, operation.lifetime.signal()).await
            }
            .await;
            active.set(false);
            let server = operation.server.borrow().clone();
            if let Some(server) = server {
                drop(server.shut_down(None, None));
            }
            let closed = Promise::start(async move {
                let children = closed.take();
                join_all(children).await;
                Ok(())
            });
            let cleanup_failed = tokio::select! {
                biased;
                _ = closed.clone() => false,
                () = time::sleep(HELPER_CLOSE_LIMIT_MS) => true,
            };
            if cleanup_failed {
                operation.finished.reject(JsError::new(HELPER_LEFT));
                // Keep native work visible until actual exit, even after a bounded
                // cleanup error. No replacement helper or write is attempted.
                let (this, operation) = (this.clone(), operation.clone());
                tb_js::spawn(async move {
                    let _ = closed.await;
                    this.forget_operation(&operation);
                });
            } else {
                this.forget_operation(&operation);
                operation.finished.resolve(());
            }
            drop(listener);
            Ok(Outcome { value: result.ok(), cancelled: operation.lifetime.signal().is_aborted(), submitted: submitted.get(), cleanup_failed })
        })
    }

    /// exec only has a whole-thread fork. Creating its temporary app-server is
    /// reserved for an explicit check or operation, never a menu refresh.
    pub(super) fn history_preview(&self, session_id: &str) -> HistoryState {
        if session_id.is_empty() || is_logical_session_id(session_id) {
            return HistoryState { blocked: Some(HistoryBlocked::NotReady), ..HistoryState::default() };
        }
        HistoryState { fork: Some((true, false)), blocked: self.is_history_blocked().then_some(HistoryBlocked::Busy), ..HistoryState::default() }
    }

    pub(super) async fn history_state(&self, session_id: &str, input: HistoryStateInput) -> Res<HistoryState> {
        let blocked = |blocked| Ok(HistoryState { blocked: Some(blocked), ..HistoryState::default() });
        if self.is_history_blocked() {
            return blocked(HistoryBlocked::Busy);
        }
        let (session_id, workspace_override, signal) = (session_id.to_owned(), input.workspace_override.clone(), input.signal.clone());
        let read: Operation<HistoryState> = Box::new(move |server, signal| {
            Box::pin(async move { server.get_history_state(&session_id, HistoryStateInput { signal: Some(signal), ..input }).await })
        });
        let outcome = self.with_history_app_server(Kind::Read, workspace_override, signal, read).await?;
        let Some(state) = outcome.certain() else { return blocked(HistoryBlocked::NotReady) };
        Ok(HistoryState { head: state.head.clone(), fork: state.fork.map(|(whole, _)| (whole, false)), blocked: state.blocked, rewind: None })
    }

    pub(super) async fn fork(&self, session_id: &str, input: HistoryChange) -> Res<HistoryResult> {
        let rejected = |reason| Ok(HistoryResult::rejected(reason));
        let signal = input.signal.clone();
        let is_aborted = || tb_engine_api::is_aborted(signal.as_ref());
        if input.anchor.is_some() {
            return rejected(HistoryRejection::Unsupported);
        }
        if is_aborted() {
            return rejected(HistoryRejection::Cancelled);
        }
        if self.is_history_blocked() {
            return rejected(HistoryRejection::Busy);
        }
        let (session_id, workspace_override) = (session_id.to_owned(), input.workspace_override.clone());
        let change: Operation<HistoryResult> =
            Box::new(move |server, signal| Box::pin(async move { server.fork_history(&session_id, HistoryChange { signal: Some(signal), ..input }).await }));
        let outcome = self.with_history_app_server(Kind::Fork, workspace_override, signal.clone(), change).await?;
        if let Some(result) = outcome.certain() {
            return Ok(result.clone());
        }
        if !outcome.submitted {
            return rejected(if is_aborted() { HistoryRejection::Cancelled } else { HistoryRejection::NotReady });
        }
        let candidate_session_id = match outcome.value {
            Some(HistoryResult::Applied { session_id, .. }) => Some(session_id),
            Some(HistoryResult::Unknown { candidate_session_id, .. }) => candidate_session_id,
            _ => None,
        };
        Ok(HistoryResult::Unknown { detail: None, candidate_session_id: candidate_session_id.filter(|id| !id.is_empty()) })
    }

    /// A turn waits for a running read; it never runs beside a fork.
    pub(super) async fn wait_for_history(&self, signal: Option<&AbortSignal>) -> Res {
        let epoch = self.history_epoch.get();
        loop {
            let active = self.history_operations.borrow().clone();
            if active.is_empty() {
                return Ok(());
            }
            if active.iter().any(|operation| operation.kind == Kind::Fork) {
                return Err(history_busy());
            }
            tb_js::abort::check(signal)?;
            let finished = try_join_all(active.iter().map(|operation| operation.finished.promise()));
            let aborted = async {
                match signal {
                    Some(signal) => signal.cancelled().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                reason = aborted => return Err(reason),
                finished = finished => drop(finished.map_err(|_| history_busy())?),
            }
            if epoch != self.history_epoch.get() {
                bail!("{CANCELLED}");
            }
        }
    }

    /// Stop the currently owned history/quota helpers. Ordinary process turns and
    /// future operations keep their existing restartable lifecycle.
    pub(super) async fn shut_down(&self) -> Res {
        self.history_epoch.set(self.history_epoch.get() + 1);
        let active = self.history_operations.borrow().clone();
        for operation in &active {
            operation.stop();
        }
        self.quota_cache.invalidate();
        let (quota, finished) = tokio::join!(self.quota_cache.cancel_owned_reads(), join_all(active.iter().map(|operation| operation.finished.promise())));
        quota?;
        if finished.iter().any(Result::is_err) {
            bail!("{HELPER_LEFT}");
        }
        Ok(())
    }
}
