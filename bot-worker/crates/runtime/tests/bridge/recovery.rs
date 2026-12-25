//! `tests/engine-recovery.test.ts`. The texts for the reader and the outcome on
//! the run card belong to `tb-core`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::{AdapterUsage, EngineStreamEvent, EventSink, errors};
use tb_engine_kit::error_classification::{classify_failure, get_bus_error_semantics};
use tb_engine_kit::turn_cancellation::app_user_stop_reason;
use tb_engine_kit::turn_retry::{EngineRetryReason, EngineRetryReceipt, RetryMode, engine_retry_reason, engine_retryable_error};
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, timer::set_timeout};
use tb_runtime::engine_recovery::*;

use crate::support::*;

fn receipt() -> EngineRetryReceipt {
    EngineRetryReceipt {
        session_id: "native-1".to_owned(),
        mode: RetryMode::Continue,
        reason: EngineRetryReason::Capacity,
        unfinished_work: false,
        reconcile_tools: None,
        release_tools: None,
        retry_after_ms: None,
        usage: None,
    }
}
fn failure_after(retry_after_ms: Option<u64>) -> JsError {
    engine_retryable_error("Selected model is at capacity. Codex error code: serverOverloaded", EngineRetryReceipt { retry_after_ms, ..receipt() }, None)
}
fn failure() -> JsError {
    failure_after(None)
}

type Attempt = (Option<EngineRetryReceipt>, Progress, Option<AbortSignal>);
type Engine = Script<Attempt, Reply<&'static str>>;

fn failing() -> Rc<Engine> {
    Rc::new(Script::new(|_| fail(failure())))
}
/// The first attempt fails; `then` answers the others.
fn failing_once(then: impl Fn(Attempt) -> Reply<&'static str> + 'static) -> Rc<Engine> {
    let engine = Script::new(then);
    engine.once(|_| fail(failure()));
    Rc::new(engine)
}

/// `Math.random` answers 0.5, as in the original.
fn recover(engine: &Rc<Engine>, options: RecoveryOptions) -> Promise<&'static str> {
    let engine = engine.clone();
    let options = RecoveryOptions { random: || 0.5, ..options };
    Promise::start(recover_engine_turn(move |receipt, progress, signal| Promise::start(engine.call((receipt, progress, signal))), options))
}

/// The status and delay of every reported event.
type Reported = Rc<RefCell<Vec<(String, u64)>>>;

fn reported() -> (Reported, Option<EventSink>) {
    let events = Reported::default();
    let seen = events.clone();
    let sink: EventSink = Rc::new(move |event| {
        let EngineStreamEvent::EngineRetry { status, delay_ms, .. } = event else { panic!("only recovery is reported here") };
        seen.borrow_mut().push((status, delay_ms));
        Promise::resolved(())
    });
    (events, Some(sink))
}
fn statuses(events: &Reported) -> Vec<String> {
    events.borrow().iter().map(|(status, _)| status.clone()).collect()
}
fn budget(limit_ms: i64, remaining_ms: i64) -> Option<Rc<dyn Fn() -> RuntimeBudget>> {
    Some(Rc::new(move || RuntimeBudget { limit_ms, remaining_ms }))
}
fn error_of(result: Res<&'static str>) -> JsError {
    result.expect_err("the recovery must fail")
}

#[test]
fn never_invites_a_replay_after_recovery_stopped() {
    for error in [
        recovery_exhausted(4, failure()),
        recovery_budget("Budget exhausted"),
        recovery_unconfirmed(JsError::new("mismatched session"), UnconfirmedReason::Receipt),
    ] {
        assert!(!get_bus_error_semantics(classify_failure(&error)).retryable, "{error}");
    }
}

#[test]
fn an_unconfirmed_recovery_names_the_failure_without_private_details() {
    for reason in [EngineRetryReason::Capacity, EngineRetryReason::Connection, EngineRetryReason::RateLimit] {
        for (unconfirmed, detail) in
            [(UnconfirmedReason::Receipt, "receipt conflicts"), (UnconfirmedReason::UnfinishedWork, "work has not reported completion")]
        {
            let cause = engine_retryable_error(
                "provider-private-diagnostic",
                EngineRetryReceipt { session_id: "private-native-session".to_owned(), reason, ..receipt() },
                None,
            );
            let error = recovery_unconfirmed(cause.clone(), unconfirmed);
            assert!(error.cause().unwrap().same(&cause));
            assert_eq!(error.get_str("retryReason").as_deref(), Some(reason.as_str()));
            assert!(error.message().contains(reason.as_str()) && error.message().contains(detail), "{error}");
            assert!(!error.message().contains("private"), "{error}");
            assert!(!get_bus_error_semantics(classify_failure(&error)).retryable);
        }
    }
    let error = recovery_unconfirmed(JsError::new("Selected model is at capacity; provider-private-diagnostic"), UnconfirmedReason::UnfinishedWork);
    assert_eq!(error.get("retryReason"), None);
    assert_eq!(error.message(), "Engine recovery stopped because tool or background work has not reported completion");
}

#[test]
fn waits_longer_each_time_and_reports_recovery_only_after_real_progress() {
    paused(async {
        let ((events, on_event), accounted) = (reported(), Rc::new(Cell::new(0)));
        let (seen, count) = (events.clone(), accounted.clone());
        let engine: Rc<Engine> = Rc::new(Script::new(move |(receipt, progress, _): Attempt| {
            let seen = seen.clone();
            reply(async move {
                let receipt = receipt.unwrap();
                assert_eq!((receipt.session_id.as_str(), receipt.mode), ("native-1", RetryMode::Continue));
                assert_eq!(seen.borrow().last().unwrap().0, "retrying");
                progress().await?;
                assert_eq!(seen.borrow().last().unwrap().0, "resumed");
                Ok("done")
            })
        }));
        engine.once(|_| fail(failure_after(Some(8_000))));
        engine.once(|_| fail(failure()));
        let on_failure: OnFailure = Rc::new(move |_, _, _| {
            count.set(count.get() + 1);
            Promise::resolved(())
        });
        let result = recover(&engine, RecoveryOptions { on_event, on_failure: Some(on_failure), ..RecoveryOptions::default() });
        for (ms, attempts) in [(7_999, 1), (2, 2), (4_998, 2)] {
            sleep(ms).await;
            assert_eq!(engine.count(), attempts);
        }
        assert_eq!(result.await.unwrap(), "done");
        assert_eq!((accounted.get(), engine.count()), (2, 3));
        assert_eq!(statuses(&events), ["waiting", "retrying", "waiting", "retrying", "resumed"]);
    });
}

#[test]
fn a_stop_ends_the_wait_for_good() {
    paused(async {
        let ((events, on_event), engine, stop) = (reported(), failing(), AbortController::new());
        let result = recover(&engine, RecoveryOptions { signal: Some(stop.signal()), on_event, ..RecoveryOptions::default() });
        sleep(1_000).await;
        stop.abort();
        assert_eq!(error_of(result.await).name(), "AbortError");
        sleep(ENGINE_RECOVERY_WINDOW_MS).await;
        assert_eq!((engine.count(), statuses(&events)), (1, vec!["waiting".to_owned(), "cancelled".to_owned()]));
    });
}

#[test]
fn records_a_failure_with_unfinished_work_but_never_resumes_it() {
    paused(async {
        let usage = AdapterUsage { input_tokens: 123, output_tokens: 4, ..AdapterUsage::default() };
        let error = engine_retryable_error(
            "Selected model is at capacity",
            EngineRetryReceipt { unfinished_work: true, usage: Some(usage.clone()), ..receipt() },
            None,
        );
        let ((events, on_event), thrown) = (reported(), error.clone());
        let engine: Rc<Engine> = Rc::new(Script::new(move |_| fail(thrown.clone())));
        let accounted: Rc<RefCell<Vec<_>>> = Rc::default();
        let seen = accounted.clone();
        let on_failure: OnFailure = Rc::new(move |receipt, error, signal| {
            seen.borrow_mut().push((receipt.usage, error, signal.is_none()));
            Promise::resolved(())
        });
        let failed = error_of(recover(&engine, RecoveryOptions { on_event, on_failure: Some(on_failure), ..RecoveryOptions::default() }).await);
        assert_eq!(
            (failed.name(), failed.get_str("reason").as_deref(), failed.get_str("retryReason").as_deref()),
            (ENGINE_RECOVERY_UNCONFIRMED, Some("unfinished-work"), Some("capacity"))
        );
        assert!(failed.cause().unwrap().same(&error));
        let (seen_usage, seen_error, no_signal) = accounted.borrow()[0].clone();
        assert!(seen_usage == Some(usage) && seen_error.same(&error) && no_signal);
        assert_eq!((engine.count(), events.borrow().len()), (1, 0));
    });
}

#[test]
fn a_long_outage_ends_and_accounts_for_every_attempt() {
    paused(async {
        let (engine, accounted) = (failing(), Rc::new(Cell::new(0)));
        let count = accounted.clone();
        let on_failure: OnFailure = Rc::new(move |_, _, _| {
            count.set(count.get() + 1);
            Promise::resolved(())
        });
        let result = recover(&engine, RecoveryOptions { on_failure: Some(on_failure), ..RecoveryOptions::default() });
        sleep(ENGINE_RECOVERY_WINDOW_MS).await;
        let error = error_of(result.peek().expect("the window is over"));
        assert_eq!(
            (error.name(), error.message()),
            (
                ENGINE_RECOVERY_EXHAUSTED,
                "Automatic engine recovery exhausted after 13 retries: Selected model is at capacity. Codex error code: serverOverloaded"
            )
        );
        assert_eq!((engine.count(), accounted.get()), (14, 14));
        // A provider that wants a longer pause than the window is not ignored.
        let engine: Rc<Engine> = Rc::new(Script::new(|_| fail(failure_after(Some(ENGINE_RECOVERY_WINDOW_MS + 1)))));
        assert_eq!(error_of(recover(&engine, RecoveryOptions::default()).await).name(), ENGINE_RECOVERY_EXHAUSTED);
        assert_eq!(engine.count(), 1);
    });
}

#[test]
fn output_between_failures_does_not_shorten_the_backoff() {
    paused(async {
        let ((events, on_event), engine) = (reported(), failing_once(|_| ok("done")));
        engine.once(|(_, progress, _)| {
            reply(async move {
                progress().await?;
                Err(failure())
            })
        });
        assert_eq!(recover(&engine, RecoveryOptions { on_event, ..RecoveryOptions::default() }).await.unwrap(), "done");
        let delays: Vec<_> = events.borrow().iter().filter(|(status, _)| status == "waiting").map(|(_, delay)| *delay).collect();
        assert_eq!(delays, [2_000, 5_000]);
        // Output in every attempt cannot keep a broken provider alive forever.
        let engine: Rc<Engine> = Rc::new(Script::new(|(_, progress, _): Attempt| {
            reply(async move {
                progress().await?;
                Err(failure())
            })
        }));
        assert_eq!(error_of(recover(&engine, RecoveryOptions::default()).await).name(), ENGINE_RECOVERY_EXHAUSTED);
        assert_eq!(engine.count(), 101);
    });
}

#[test]
fn the_backoff_counts_against_the_runtime_limit() {
    paused(async {
        let engine = failing();
        let result = recover(&engine, RecoveryOptions { runtime_budget: budget(1_500, 500), ..RecoveryOptions::default() });
        sleep(500).await;
        let error = error_of(result.await);
        assert_eq!((error.name(), error.message()), (ENGINE_RECOVERY_TIMEOUT, "Engine turn timed out after 1 minutes during automatic recovery"));
        assert_eq!(engine.count(), 1);
    });
}

#[test]
fn the_first_abort_decides_the_error_and_the_event() {
    paused(async {
        for owner_first in [true, false] {
            let (engine, stop, reason) = (failing(), AbortController::new(), app_user_stop_reason());
            let events = Reported::default();
            let seen = events.clone();
            // The observer is still busy when both have happened.
            let on_event: EventSink = Rc::new(move |event| {
                let EngineStreamEvent::EngineRetry { status, .. } = event else { unreachable!() };
                let waiting = status == "waiting";
                seen.borrow_mut().push((status, 0));
                Promise::start(async move {
                    if waiting {
                        sleep(70).await;
                    }
                    Ok(())
                })
            });
            let result = recover(
                &engine,
                RecoveryOptions { signal: Some(stop.signal()), on_event: Some(on_event), runtime_budget: budget(60_000, 20), ..RecoveryOptions::default() },
            );
            let stopped = reason.clone();
            let _timer = set_timeout(if owner_first { 10 } else { 40 }, move || stop.abort_with(stopped));
            let error = error_of(result.await);
            assert_eq!((error.same(&reason), error.name() == ENGINE_RECOVERY_TIMEOUT), (owner_first, !owner_first));
            assert_eq!(statuses(&events), ["waiting", if owner_first { "cancelled" } else { "failed" }]);
            assert_eq!(engine.count(), 1);
        }
    });
}

#[test]
fn cleanup_after_the_deadline_keeps_the_stop_and_the_native_result() {
    paused(async {
        for native in [None, Some(errors::cancellation_unconfirmed(None, None)), Some(errors::stop_too_late())] {
            let (engine, stop, reason) = (failing(), AbortController::new(), app_user_stop_reason());
            let expected = native.clone().unwrap_or_else(|| reason.clone());
            let signal = stop.signal();
            let on_failure: OnFailure = Rc::new(move |_, _, _| {
                let (native, stop, reason) = (native.clone(), stop.clone(), reason.clone());
                Promise::start(async move {
                    stop.abort_with(reason);
                    sleep(70).await;
                    native.map_or(Ok(()), Err)
                })
            });
            let result = recover(
                &engine,
                RecoveryOptions { signal: Some(signal), on_failure: Some(on_failure), runtime_budget: budget(60_000, 20), ..RecoveryOptions::default() },
            );
            let error = error_of(result.await);
            assert!(error.same(&expected), "{error}");
            assert_eq!(engine.count(), 1);
        }
    });
}

#[test]
fn a_finished_answer_survives_a_stop_during_the_last_event() {
    paused(async {
        let (engine, stop) = (failing_once(|_| ok("done")), AbortController::new());
        let signal = stop.signal();
        let on_event = tb_engine_api::event_sink(move |event| {
            if matches!(event, EngineStreamEvent::EngineRetry { status, .. } if status == "resumed") {
                stop.abort_with(app_user_stop_reason());
            }
        });
        let result = recover(
            &engine,
            RecoveryOptions { signal: Some(signal), on_event: Some(on_event), runtime_budget: budget(60_000, 20_000), ..RecoveryOptions::default() },
        );
        assert_eq!(result.await.unwrap(), "done");
        assert_eq!(engine.count(), 2);
    });
}

#[test]
fn a_resumed_turn_keeps_the_original_limit() {
    paused(async {
        for unconfirmed in [false, true] {
            let engine = failing_once(move |(_, progress, signal)| {
                reply(async move {
                    progress().await?;
                    let reason = signal.unwrap().cancelled().await;
                    Err(if unconfirmed { errors::cancellation_unconfirmed(None, None) } else { reason })
                })
            });
            let result = recover(&engine, RecoveryOptions { runtime_budget: budget(5_000, 3_000), ..RecoveryOptions::default() });
            sleep(2_999).await;
            assert!(!result.is_settled());
            assert_eq!(error_of(result.await).name(), if unconfirmed { errors::CANCELLATION_UNCONFIRMED } else { ENGINE_RECOVERY_TIMEOUT });
            assert_eq!(engine.count(), 2);
        }
    });
}

#[test]
fn the_limit_ends_with_the_turn() {
    paused(async {
        let engine = failing_once(|_| ok("done"));
        recover(&engine, RecoveryOptions { runtime_budget: budget(5_000, 3_000), ..RecoveryOptions::default() }).await.unwrap();
        sleep(10_000).await;
        assert!(!engine.last().2.unwrap().is_aborted());
    });
}

#[test]
fn an_error_without_a_receipt_is_final() {
    paused(async {
        for error in [
            JsError::new("fetch failed"),
            JsError::new("Selected model is at capacity"),
            errors::cancellation_unconfirmed(None, None),
            JsError::new("quota exceeded"),
        ] {
            let thrown = error.clone();
            let engine: Rc<Engine> = Rc::new(Script::new(move |_| fail(thrown.clone())));
            assert!(error_of(recover(&engine, RecoveryOptions::default()).await).same(&error));
            assert_eq!(engine.count(), 1);
        }
    });
}

#[test]
fn only_a_passing_provider_failure_may_be_retried() {
    for message in [
        "Selected model is at capacity",
        "stream disconnected before completion",
        "API Error: 529 overloaded",
        "ECONNRESET",
        "HTTP 503 Service Unavailable",
        "429 Too Many Requests",
    ] {
        assert!(engine_retry_reason(&JsError::new(message)).is_some(), "{message}");
    }
    let historic = "unknown error\n\n[engine diagnostics]\nSelected model is at capacity";
    for message in ["quota exceeded", "401 unauthorized", "content policy violation", "turn timed out after 10 minutes", historic] {
        assert_eq!(engine_retry_reason(&JsError::new(message)), None, "{message}");
    }
}
