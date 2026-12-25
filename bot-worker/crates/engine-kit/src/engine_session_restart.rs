//! Closing the process of one native session on request.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

use tb_engine_api::RestartOutcome;
use tb_js::promise::LocalFuture;
use tb_js::{Promise, Res};

use crate::child::ChildProcess;

const EXIT_CONFIRMATION_MS: u64 = 8_000;

pub type Step = Box<dyn FnOnce() -> LocalFuture<'static, Res>>;

/// The process to close. `stop` runs again when a retry finds it still alive.
#[derive(Clone)]
pub struct RestartProcess {
    pub exited: Promise<()>,
    pub stop: Rc<dyn Fn() -> LocalFuture<'static, Res>>,
}

struct PendingRestart {
    process: RestartProcess,
    exited: Promise<()>,
    observed: Cell<bool>,
    attempt: RefCell<Option<Promise<RestartOutcome>>>,
}

type Restarts = RefCell<HashMap<String, Rc<PendingRestart>>>;

/// Retain the exact old process if termination was requested but not observed.
/// A retry can re-signal it, while ordinary input must wait for its exit.
#[derive(Clone, Default)]
pub struct EngineSessionRestarts(Rc<Restarts>);

impl EngineSessionRestarts {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn exiting(&self, session_id: &str) -> Option<Promise<()>> {
        self.0.borrow().get(session_id).map(|pending| pending.exited.clone())
    }

    /// `before_stop` (the caller's stop of the running work) runs after the
    /// process was captured and before it is signalled, bounded by
    /// `EXIT_CONFIRMATION_MS`; a failure or timeout does not block the restart.
    pub fn close(&self, session_id: &str, process: Option<RestartProcess>, before_stop: Option<Step>) -> Promise<RestartOutcome> {
        let known = self.0.borrow().get(session_id).cloned();
        let record = match (known, process) {
            (Some(record), _) => record,
            (None, None) => {
                return Promise::start(async move {
                    bounded_step(before_stop).await;
                    Ok(RestartOutcome::NotRunning)
                });
            }
            (None, Some(process)) => self.capture(session_id, process),
        };
        let running = record.attempt.borrow().clone();
        running.unwrap_or_else(|| {
            let work = record.clone();
            let attempt = Promise::start(async move {
                let result = terminate(&work, before_stop).await;
                *work.attempt.borrow_mut() = None;
                result
            });
            *record.attempt.borrow_mut() = Some(attempt.clone());
            attempt
        })
    }

    fn capture(&self, session_id: &str, process: RestartProcess) -> Rc<PendingRestart> {
        let record = Rc::new_cyclic(|record: &Weak<PendingRestart>| {
            let (record, restarts, session) = (record.clone(), Rc::downgrade(&self.0), session_id.to_owned());
            let exited = process.exited.clone();
            let exited = Promise::start(async move {
                // Not before the record exists and is stored.
                tb_js::next_turn().await;
                exited.await?;
                let Some(record) = record.upgrade() else { return Ok(()) };
                record.observed.set(true);
                if let Some(restarts) = restarts.upgrade() {
                    let current = restarts.borrow().get(&session).is_some_and(|known| Rc::ptr_eq(known, &record));
                    if current {
                        restarts.borrow_mut().remove(&session);
                    }
                }
                Ok(())
            });
            PendingRestart { process, exited, observed: Cell::new(false), attempt: RefCell::new(None) }
        });
        self.0.borrow_mut().insert(session_id.to_owned(), record.clone());
        record
    }
}

async fn terminate(record: &Rc<PendingRestart>, before_stop: Option<Step>) -> Res<RestartOutcome> {
    // Install the attempt before invoking a potentially reentrant close.
    tb_js::next_turn().await;
    // The exact process is already captured; let the caller stop its work while it can still answer.
    bounded_step(before_stop).await;
    let stop = {
        let record = record.clone();
        Promise::start(async move {
            if !record.observed.get() {
                let _ = (record.process.stop)().await;
            }
            Ok(())
        })
    };
    let exited = record.exited.clone();
    let both = async move {
        exited.await?;
        stop.await
    };
    match tokio::time::timeout(Duration::from_millis(EXIT_CONFIRMATION_MS), both).await {
        Ok(result) => result.map(|()| RestartOutcome::Closed),
        Err(_) => Ok(RestartOutcome::ExitUnconfirmed),
    }
}

async fn bounded_step(step: Option<Step>) {
    let Some(step) = step else { return };
    let work = Promise::start(async move {
        let _ = step().await;
        Ok(())
    });
    let _ = tokio::time::timeout(Duration::from_millis(EXIT_CONFIRMATION_MS), work).await;
}

/// Resolves when the process has exited.
pub fn observe_engine_process_exit(child: &ChildProcess) -> Promise<()> {
    if child.has_exited() {
        return Promise::resolved(());
    }
    let (exited, closed) = (child.exited(), child.closed());
    Promise::start(async move {
        tokio::select! {
            _ = exited => {}
            _ = closed => {}
        }
        Ok(())
    })
}
