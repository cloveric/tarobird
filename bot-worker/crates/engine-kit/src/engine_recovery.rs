//! `src/runtime/engine-recovery.ts`: goes on with a turn whose model request
//! failed for a passing reason.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::errors::{CANCELLATION_UNCONFIRMED, STOP_TOO_LATE};
use tb_engine_api::{EngineStreamEvent, EventSink};
use tb_js::string::trim;
use tb_js::timer::set_timeout;
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, abort, hash, number};
use tokio::time::{Duration, Instant, sleep};

use crate::turn_retry::{ENGINE_RETRYABLE, EngineRetryReceipt, engine_retry_receipt};

pub const ENGINE_RECOVERY_WINDOW_MS: u64 = 10 * 60_000;
const BACKOFF_MS: [f64; 6] = [2000.0, 5000.0, 10_000.0, 20_000.0, 30_000.0, 60_000.0];

pub const RECOVERY_EXHAUSTED: &str = "EngineRecoveryExhaustedError";
pub const RECOVERY_BUDGET: &str = "EngineRecoveryBudgetError";
pub const RECOVERY_TIMEOUT: &str = "EngineRecoveryTimeoutError";
pub const RECOVERY_UNCONFIRMED: &str = "EngineRecoveryUnconfirmedError";

/// `new EngineRecoveryExhaustedError(attempts, cause)`; property `attempts`.
pub fn recovery_exhausted(attempts: u32, cause: JsError) -> JsError {
    JsError::class(&[RECOVERY_EXHAUSTED], format!("Automatic engine recovery exhausted after {attempts} retries: {}", cause.message()))
        .with("attempts", attempts)
        .with_cause(cause)
}

/// `new EngineRecoveryBudgetError(message)`
pub fn recovery_budget(message: impl Into<String>) -> JsError {
    JsError::class(&[RECOVERY_BUDGET], message)
}

/// `new EngineRecoveryTimeoutError(limitMs)`
pub fn recovery_timeout(limit_ms: i64) -> JsError {
    let minutes = number::round(limit_ms as f64 / 60_000.0).max(1.0);
    JsError::class(&[RECOVERY_TIMEOUT], format!("Engine turn timed out after {minutes} minutes during automatic recovery"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnconfirmedReason {
    Receipt,
    UnfinishedWork,
}

/// `new EngineRecoveryUnconfirmedError(cause, reason)`; properties `reason`
/// (`receipt` or `unfinished-work`) and `retryReason`.
///
/// Only the adapter's known category is kept: diagnostics of the provider and
/// native session ids must not leak into the message or the timeline.
pub fn recovery_unconfirmed(cause: JsError, reason: UnconfirmedReason) -> JsError {
    let retry_reason = Some(&cause).filter(|cause| cause.is(ENGINE_RETRYABLE)).and_then(engine_retry_receipt).map(|retry| retry.reason.as_str());
    let (detail, reason) = match reason {
        UnconfirmedReason::UnfinishedWork => ("Engine recovery stopped because tool or background work has not reported completion", "unfinished-work"),
        UnconfirmedReason::Receipt => ("Engine recovery receipt conflicts with observed session or execution state", "receipt"),
    };
    let suffix = retry_reason.map_or_else(String::new, |reason| format!(" (provider failure: {reason})"));
    let error = JsError::class(&[RECOVERY_UNCONFIRMED], format!("{detail}{suffix}")).with("reason", reason).with_cause(cause);
    match retry_reason {
        Some(reason) => error.with("retryReason", reason),
        None => error,
    }
}

pub const ENGINE_RECOVERY_CONTINUATION: &str = "The previous model request ended with a transient service or connection error. \
    Continue the user's unfinished task in this same session using the existing conversation and completed work. \
    First reconcile any outstanding tool or background results. Do not repeat completed edits, commands, approvals, messages, \
    or delivered files. Do not restart the project or create a replacement session. Preserve the user's latest instructions and constraints.";

/// What the runtime cap of the turn still allows.
#[derive(Clone, Copy, Debug)]
pub struct RuntimeBudget {
    pub limit_ms: i64,
    pub remaining_ms: i64,
}

/// To be called on real assistant or tool output, never for a connection, a
/// session start, a thinking indicator or time that has passed.
pub type Progress = Rc<dyn Fn() -> Promise<()>>;

/// Accounts for a failed attempt: its receipt, the error, the abort signal.
pub type OnFailure = Rc<dyn Fn(EngineRetryReceipt, JsError, Option<AbortSignal>) -> Promise<()>>;

#[derive(Clone)]
pub struct RecoveryOptions {
    pub signal: Option<AbortSignal>,
    /// Receives `EngineStreamEvent::EngineRetry` only.
    pub on_event: Option<EventSink>,
    pub on_failure: Option<OnFailure>,
    pub runtime_budget: Option<Rc<dyn Fn() -> RuntimeBudget>>,
    /// `Math.random`
    pub random: fn() -> f64,
}

impl Default for RecoveryOptions {
    fn default() -> Self {
        Self { signal: None, on_event: None, on_failure: None, runtime_budget: None, random: hash::random }
    }
}

struct Recovery {
    options: RecoveryOptions,
    receipt: RefCell<Option<EngineRetryReceipt>>,
    retries: Cell<u32>,
    consecutive_failures: Cell<u32>,
    outage_started_at: Cell<Option<Instant>>,
    /// Status of the last event.
    status: Cell<Option<&'static str>>,
}

impl Recovery {
    async fn emit(&self, status: &'static str, delay_ms: u64) -> Res {
        let Some((reason, session_id)) = self.receipt.borrow().as_ref().map(|receipt| (receipt.reason, receipt.session_id.clone())) else {
            return Ok(());
        };
        self.status.set(Some(status));
        let Some(sink) = &self.options.on_event else { return Ok(()) };
        sink(EngineStreamEvent::EngineRetry {
            status: status.to_owned(),
            attempt: self.retries.get(),
            reason: reason.as_str().to_owned(),
            delay_ms,
            session_id: Some(session_id),
        })
        .await
    }

    async fn resumed(&self) -> Res {
        if self.status.get() == Some("retrying") { self.emit("resumed", 0).await } else { Ok(()) }
    }

    fn progress(self: &Rc<Self>) -> Progress {
        let recovery = self.clone();
        Rc::new(move || {
            recovery.consecutive_failures.set(0);
            recovery.outage_started_at.set(None);
            let recovery = recovery.clone();
            Promise::start(async move { recovery.resumed().await })
        })
    }
}

/// The caller keeps the conversation and session, but gets a worker anew for
/// each attempt. Only an adapter's confirmed receipt (`EngineRetryableError`)
/// enters this loop; an uncertain transport alone never causes a replay.
pub async fn recover_engine_turn<T: Clone + 'static>(
    mut execute: impl FnMut(Option<EngineRetryReceipt>, Progress, Option<AbortSignal>) -> Promise<T>,
    options: RecoveryOptions,
) -> Res<T> {
    let owner = options.signal.clone();
    let controller = options.runtime_budget.as_ref().map(|_| Rc::new(AbortController::new()));
    let signal = controller.as_ref().map(|controller| controller.signal()).or_else(|| owner.clone());
    let _forward = match (&controller, &owner) {
        (Some(controller), Some(owner)) => match owner.reason() {
            Some(reason) => {
                controller.abort_with(reason);
                None
            }
            None => {
                let controller = controller.clone();
                Some(owner.on_abort(move |reason| controller.abort_with(reason.clone())))
            }
        },
        _ => None,
    };
    let recovery = Rc::new(Recovery {
        options,
        receipt: RefCell::default(),
        retries: Cell::new(0),
        consecutive_failures: Cell::new(0),
        outage_started_at: Cell::new(None),
        status: Cell::new(None),
    });
    // Set after the first failure, and cleared when this function ends.
    let mut deadline: Option<(JsError, _)> = None;

    let error = loop {
        if let Err(error) = abort::check(signal.as_ref()) {
            break error;
        }
        let receipt = recovery.receipt.borrow().clone();
        let result = match execute(receipt, recovery.progress(), signal.clone()).await {
            Ok(result) => recovery.resumed().await.map(|()| result),
            failed => failed,
        };
        let error = match result {
            Ok(result) => return Ok(result),
            Err(error) => error,
        };
        let receipt = engine_retry_receipt(&error).filter(|receipt| error.is(ENGINE_RETRYABLE) && !trim(&receipt.session_id).is_empty()).cloned();
        let Some(receipt) = receipt else { break error };
        *recovery.receipt.borrow_mut() = Some(receipt.clone());
        // The first attempt has its native watchdog. Once it failed, what is
        // left of the total cap goes through tool reconciliation, backoff,
        // waiting for a worker and every continuation. Useful progress may reset
        // the outage backoff, never this deadline.
        if let (Some(controller), Some(budget), None) = (&controller, &recovery.options.runtime_budget, &deadline) {
            let budget = budget();
            let reason = recovery_timeout(budget.limit_ms);
            let timer = match u64::try_from(budget.remaining_ms) {
                Ok(remaining) if remaining > 0 => {
                    let (controller, reason) = (controller.clone(), reason.clone());
                    Some(set_timeout(remaining, move || controller.abort_with(reason)))
                }
                _ => {
                    controller.abort_with(reason.clone());
                    None
                }
            };
            deadline = Some((reason, timer));
        }
        if let Err(error) = wait_for_next_attempt(&recovery, receipt, error, signal.as_ref()).await {
            break error;
        }
    };

    // Reconciliation and observers can outlast both aborts. The controller
    // records the first one even while no adapter listens.
    let reason = signal.as_ref().and_then(AbortSignal::reason);
    let timeout = deadline.as_ref().map(|(timeout, _)| timeout).filter(|timeout| reason.as_ref().is_some_and(|reason| reason.same(timeout)));
    let preserve_native_outcome = error.is(CANCELLATION_UNCONFIRMED) || error.is(STOP_TOO_LATE);
    if matches!(recovery.status.get(), Some("waiting" | "retrying")) {
        let cancelled = reason.is_some() && timeout.is_none() && !preserve_native_outcome;
        recovery.emit(if cancelled { "cancelled" } else { "failed" }, 0).await?;
    }
    // Native uncertainty stays: reaching our deadline neither proves that a
    // cancellation worked nor erases a completion that beat the stop request.
    Err(timeout.filter(|_| !preserve_native_outcome).cloned().unwrap_or(error))
}

async fn wait_for_next_attempt(recovery: &Recovery, receipt: EngineRetryReceipt, error: JsError, signal: Option<&AbortSignal>) -> Res {
    // Account even when the cap was already reached. Reconciliation gets the
    // same cancellation and deadline as native execution.
    let accounted = match &recovery.options.on_failure {
        Some(on_failure) => on_failure(receipt.clone(), error.clone(), signal.cloned()).await,
        None => Ok(()),
    };
    if let Some(release) = &receipt.release_tools {
        release();
    }
    accounted?;
    if receipt.unfinished_work {
        return Err(recovery_unconfirmed(error, UnconfirmedReason::UnfinishedWork));
    }
    abort::check(signal)?;
    let started = recovery.outage_started_at.get().unwrap_or_else(Instant::now);
    recovery.outage_started_at.set(Some(started));
    let failures = recovery.consecutive_failures.get() + 1;
    recovery.consecutive_failures.set(failures);
    let remaining = ENGINE_RECOVERY_WINDOW_MS as f64 - started.elapsed().as_secs_f64() * 1000.0;
    // A few streamed characters followed by a failure must not become a fast
    // reconnect loop: progress resets the outage window only, the backoff keeps
    // growing over the whole turn.
    let retries = recovery.retries.get();
    let backoff = BACKOFF_MS[(retries as usize).min(BACKOFF_MS.len() - 1)];
    let jittered = number::round(backoff * (0.85 + (recovery.options.random)() * 0.3)) as u64;
    let delay_ms = jittered.max(receipt.retry_after_ms.unwrap_or(0));
    // A second bound over all attempts also stops a provider that sends a
    // fragment and fails again and again.
    if delay_ms as f64 > remaining || failures > 20 || retries >= 100 {
        return Err(recovery_exhausted(retries, error));
    }
    recovery.retries.set(retries + 1);
    recovery.emit("waiting", delay_ms).await?;
    let pause = async {
        sleep(Duration::from_millis(delay_ms)).await;
        Ok(())
    };
    match signal {
        Some(signal) => signal.race(pause).await?,
        None => pause.await?,
    }
    abort::check(signal)?;
    recovery.emit("retrying", 0).await
}
