//! Ports of tests/engine-recovery.test.ts, codex-retry-tools, turn-cancellation,
//! engine-session-restart and acp-jsonl-stream. How `src/core/errors.ts` words
//! these errors is tested with its own port; here are the properties it reads.
mod common;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::future::pending;
use std::rc::Rc;

use common::{Log, advance, run, run_paused, settle};
use tb_engine_api::errors::Incomplete;
use tb_engine_api::errors::{CANCELLATION_UNCONFIRMED, STOP_TOO_LATE, cancellation_unconfirmed, incomplete, stop_too_late};
use tb_engine_api::{AdapterUsage, EngineStreamEvent, EventSink, RestartOutcome};
use tb_engine_kit::abort_race::race_abort;
use tb_engine_kit::acp_jsonl_stream::{AcpReadable, AcpReadableOptions, create_acp_readable};
use tb_engine_kit::child::Pipe;
use tb_engine_kit::engine_recovery::{
    ENGINE_RECOVERY_WINDOW_MS, OnFailure, Progress, RECOVERY_EXHAUSTED, RECOVERY_TIMEOUT, RECOVERY_UNCONFIRMED, RecoveryOptions, RuntimeBudget,
    UnconfirmedReason, recover_engine_turn, recovery_budget, recovery_exhausted, recovery_timeout, recovery_unconfirmed,
};
use tb_engine_kit::engine_session_restart::{EngineSessionRestarts, RestartProcess};
use tb_engine_kit::error_classification::{classify_failure, get_bus_error_semantics};
use tb_engine_kit::retry_tools::{CODEX_RETRY_TOOL_WAIT_MS, RetryCommands, reconcile_codex_retry_commands};
use tb_engine_kit::turn_cancellation::{APP_STOP_PROCESS_GRACE_MS, app_stop_kill_options, app_user_stop_reason, is_teamwork_stop, teamwork_stop_reason};
use tb_engine_kit::turn_retry::{EngineRetryReason, EngineRetryReceipt, RetryMode, engine_retry_receipt, engine_retryable_error};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, json};

fn receipt(reason: EngineRetryReason, retry_after_ms: Option<u64>) -> EngineRetryReceipt {
    EngineRetryReceipt {
        session_id: "native-1".to_owned(),
        mode: RetryMode::Continue,
        reason,
        unfinished_work: false,
        reconcile_tools: None,
        release_tools: None,
        retry_after_ms,
        usage: None,
    }
}

fn failure(retry_after_ms: Option<u64>) -> JsError {
    let text = "Selected model is at capacity. Codex error code: serverOverloaded";
    engine_retryable_error(text, receipt(EngineRetryReason::Capacity, retry_after_ms), None)
}

/// Collects `status` or `status:delay` of the recovery events.
fn events(log: &Log) -> Option<EventSink> {
    let log = log.clone();
    Some(Rc::new(move |event| {
        if let EngineStreamEvent::EngineRetry { status, delay_ms, .. } = event {
            log.add(if delay_ms > 0 { format!("{status}:{delay_ms}") } else { status });
        }
        Promise::resolved(())
    }))
}

fn options() -> RecoveryOptions {
    RecoveryOptions { random: || 0.5, ..RecoveryOptions::default() }
}

fn budget(limit_ms: i64, remaining_ms: i64) -> Option<Rc<dyn Fn() -> RuntimeBudget>> {
    Some(Rc::new(move || RuntimeBudget { limit_ms, remaining_ms }))
}

/// Starts a recovery whose attempts are answered by `answer(number, …)`.
fn recover(
    options: RecoveryOptions,
    answer: impl Fn(u32, Option<EngineRetryReceipt>, Progress, Option<AbortSignal>) -> Promise<&'static str> + 'static,
) -> (Promise<&'static str>, Rc<Cell<u32>>) {
    let calls = Rc::new(Cell::new(0));
    let count = calls.clone();
    let result = Promise::start(recover_engine_turn(
        move |receipt, progress, signal| {
            count.set(count.get() + 1);
            answer(count.get(), receipt, progress, signal)
        },
        options,
    ));
    (result, calls)
}

fn always_failing(options: RecoveryOptions) -> (Promise<&'static str>, Rc<Cell<u32>>) {
    recover(options, |_, _, _, _| Promise::rejected(failure(None)))
}

#[test]
fn never_invites_a_replay_after_recovery_stopped() {
    let mismatch = recovery_unconfirmed(JsError::new("mismatched session"), UnconfirmedReason::Receipt);
    for error in [recovery_exhausted(4, failure(None)), recovery_budget("Budget exhausted"), mismatch] {
        assert!(!get_bus_error_semantics(classify_failure(&error)).retryable, "{}", error.message());
    }
}

#[test]
fn keeps_the_original_failure_visible_when_recovery_is_withheld() {
    for retry_reason in [EngineRetryReason::Capacity, EngineRetryReason::Connection, EngineRetryReason::RateLimit] {
        for reason in [UnconfirmedReason::Receipt, UnconfirmedReason::UnfinishedWork] {
            let unfinished = reason == UnconfirmedReason::UnfinishedWork;
            let private = EngineRetryReceipt { session_id: "private-native-session".to_owned(), ..receipt(retry_reason, None) };
            let cause = engine_retryable_error("provider-private-diagnostic", private, None);
            let error = recovery_unconfirmed(cause.clone(), reason);
            assert!(error.cause().is_some_and(|known| known.same(&cause)));
            assert_eq!(error.get_str("retryReason").as_deref(), Some(retry_reason.as_str()));
            assert!(error.message().contains(retry_reason.as_str()));
            assert_eq!(error.message().contains("work has not reported completion"), unfinished);
            assert_eq!(error.message().contains("receipt conflicts"), !unfinished);
            assert!(!get_bus_error_semantics(classify_failure(&error)).retryable);
            assert_eq!(error.get_str("reason").as_deref(), Some(if unfinished { "unfinished-work" } else { "receipt" }));
            assert!(!error.message().contains("private"));
        }
    }
    let unclassified = recovery_unconfirmed(JsError::new("Selected model is at capacity; private"), UnconfirmedReason::UnfinishedWork);
    assert_eq!(unclassified.get("retryReason"), None);
    assert!(!unclassified.message().contains("private"));
    assert!(unclassified.message().contains("work has not reported completion"));
}

#[test]
fn waits_with_growing_backoff_and_reports_recovery_after_real_progress() {
    run_paused(async {
        let log = Log::new();
        let accounted = Rc::new(Cell::new(0));
        let on_failure: OnFailure = Rc::new({
            let accounted = accounted.clone();
            move |_, _, _| {
                accounted.set(accounted.get() + 1);
                Promise::resolved(())
            }
        });
        let seen = log.clone();
        let (result, calls) =
            recover(RecoveryOptions { on_event: events(&log), on_failure: Some(on_failure), ..options() }, move |call, receipt, progress, _| match call {
                1 => Promise::rejected(failure(Some(8000))),
                2 => Promise::rejected(failure(None)),
                _ => {
                    let seen = seen.clone();
                    Promise::start(async move {
                        let receipt = receipt.unwrap();
                        assert_eq!((receipt.session_id.as_str(), receipt.mode), ("native-1", RetryMode::Continue));
                        assert_eq!(seen.all().last().unwrap(), "retrying");
                        progress().await?;
                        assert_eq!(seen.all().last().unwrap(), "resumed");
                        Ok("done")
                    })
                }
            });
        advance(7999).await;
        assert_eq!(calls.get(), 1);
        advance(1).await;
        assert_eq!(calls.get(), 2);
        advance(4999).await;
        assert_eq!(calls.get(), 2);
        advance(1).await;
        assert_eq!(result.peek().unwrap().unwrap(), "done");
        assert_eq!(accounted.get(), 2);
        assert_eq!(log.all(), ["waiting:8000", "retrying", "waiting:5000", "retrying", "resumed"]);
    });
}

#[test]
fn stops_a_pending_retry_at_once() {
    run_paused(async {
        let (abort, log) = (AbortController::new(), Log::new());
        let (result, calls) = always_failing(RecoveryOptions { signal: Some(abort.signal()), on_event: events(&log), ..options() });
        advance(1000).await;
        abort.abort();
        settle().await;
        assert_eq!(result.peek().unwrap().unwrap_err().name(), "AbortError");
        advance(ENGINE_RECOVERY_WINDOW_MS).await;
        assert_eq!(calls.get(), 1);
        assert_eq!(log.all(), ["waiting:2000", "cancelled"]);
    });
}

#[test]
fn never_resumes_while_native_child_work_is_unconfirmed() {
    run_paused(async {
        let usage = AdapterUsage { input_tokens: 123, output_tokens: 4, ..AdapterUsage::default() };
        let released = Rc::new(Cell::new(0));
        let release = released.clone();
        let unfinished = EngineRetryReceipt {
            unfinished_work: true,
            usage: Some(usage),
            release_tools: Some(Rc::new(move || release.set(release.get() + 1))),
            ..receipt(EngineRetryReason::Capacity, None)
        };
        let error = engine_retryable_error("Selected model is at capacity", unfinished, None);
        let (log, accounted) = (Log::new(), Log::new());
        let on_failure: OnFailure = Rc::new({
            let (accounted, expected) = (accounted.clone(), error.clone());
            move |receipt, error, signal| {
                assert!(error.same(&expected) && signal.is_none());
                accounted.add(receipt.usage.unwrap().input_tokens.to_string());
                Promise::resolved(())
            }
        });
        let known = error.clone();
        let (result, calls) =
            recover(RecoveryOptions { on_event: events(&log), on_failure: Some(on_failure), ..options() }, move |_, _, _, _| Promise::rejected(known.clone()));
        let failed = result.await.unwrap_err();
        assert!(failed.is(RECOVERY_UNCONFIRMED) && failed.cause().is_some_and(|cause| cause.same(&error)));
        assert_eq!(failed.get_str("reason").as_deref(), Some("unfinished-work"));
        assert_eq!(failed.get_str("retryReason").as_deref(), Some("capacity"));
        assert_eq!((accounted.all(), calls.get(), released.get()), (vec!["123".to_owned()], 1, 1));
        assert!(log.all().is_empty());
    });
}

#[test]
fn bounds_an_outage_and_a_provider_that_always_sends_a_fragment() {
    run_paused(async {
        let accounted = Rc::new(Cell::new(0));
        let count = accounted.clone();
        let on_failure: OnFailure = Rc::new(move |_, _, _| {
            count.set(count.get() + 1);
            Promise::resolved(())
        });
        let (result, calls) = always_failing(RecoveryOptions { on_failure: Some(on_failure), ..options() });
        advance(ENGINE_RECOVERY_WINDOW_MS).await;
        assert!(result.peek().unwrap().unwrap_err().is(RECOVERY_EXHAUSTED));
        assert!((6..=21).contains(&calls.get()));
        assert_eq!(accounted.get(), calls.get());

        let (result, calls) = recover(options(), |_, _, progress, _| {
            Promise::start(async move {
                progress().await?;
                Err(failure(None))
            })
        });
        advance(100 * 60_000).await;
        assert!(result.peek().unwrap().unwrap_err().is(RECOVERY_EXHAUSTED));
        assert_eq!(calls.get(), 101);

        // A Retry-After beyond the window is not ignored.
        let (result, calls) = recover(options(), |_, _, _, _| Promise::rejected(failure(Some(ENGINE_RECOVERY_WINDOW_MS + 1))));
        assert!(result.await.unwrap_err().is(RECOVERY_EXHAUSTED));
        assert_eq!(calls.get(), 1);
    });
}

#[test]
fn output_between_failures_does_not_reset_the_backoff() {
    run_paused(async {
        let log = Log::new();
        let (result, _) = recover(RecoveryOptions { on_event: events(&log), ..options() }, |call, _, progress, _| match call {
            1 => Promise::rejected(failure(None)),
            2 => Promise::start(async move {
                progress().await?;
                Err(failure(None))
            }),
            _ => Promise::resolved("done"),
        });
        advance(7000).await;
        assert_eq!(result.peek().unwrap().unwrap(), "done");
        let waits: Vec<String> = log.all().into_iter().filter(|event| event.starts_with("waiting")).collect();
        assert_eq!(waits, ["waiting:2000", "waiting:5000"]);
    });
}

#[test]
fn the_runtime_cap_covers_backoff_and_cleanup() {
    run_paused(async {
        let (result, calls) = always_failing(RecoveryOptions { runtime_budget: budget(1500, 500), ..options() });
        advance(500).await;
        let error = result.peek().unwrap().unwrap_err();
        assert!(error.is(RECOVERY_TIMEOUT) && error.message().contains("after 1 minutes"));
        assert_eq!(calls.get(), 1);

        // The owner's stop wins when cleanup lasts beyond the deadline.
        for native in [None, Some(cancellation_unconfirmed(None, None)), Some(stop_too_late())] {
            let stop = Rc::new(AbortController::new());
            let expected = native.clone().unwrap_or_else(app_user_stop_reason);
            let on_failure: OnFailure = Rc::new({
                let stop = stop.clone();
                move |_, _, _| {
                    let (stop, native) = (stop.clone(), native.clone());
                    Promise::start(async move {
                        stop.abort_with(app_user_stop_reason());
                        tb_js::time::sleep(70).await;
                        native.map_or(Ok(()), Err)
                    })
                }
            });
            let (result, calls) =
                always_failing(RecoveryOptions { runtime_budget: budget(60_000, 20), signal: Some(stop.signal()), on_failure: Some(on_failure), ..options() });
            advance(70).await;
            assert!(result.peek().unwrap().unwrap_err().same(&expected));
            assert_eq!(calls.get(), 1);
        }
    });
}

#[test]
fn the_first_abort_decides_the_error_and_the_event() {
    for owner_first in [true, false] {
        run_paused(async move {
            let (stop, log) = (Rc::new(AbortController::new()), Log::new());
            let on_event: EventSink = Rc::new({
                let log = log.clone();
                move |event| {
                    let EngineStreamEvent::EngineRetry { status, .. } = event else { return Promise::resolved(()) };
                    log.add(status.clone());
                    Promise::start(async move {
                        if status == "waiting" {
                            tb_js::time::sleep(70).await;
                        }
                        Ok(())
                    })
                }
            });
            let (result, calls) =
                always_failing(RecoveryOptions { runtime_budget: budget(60_000, 20), signal: Some(stop.signal()), on_event: Some(on_event), ..options() });
            tb_js::spawn(async move {
                tb_js::time::sleep(if owner_first { 10 } else { 40 }).await;
                stop.abort_with(app_user_stop_reason());
            });
            advance(70).await;
            let error = result.peek().unwrap().unwrap_err();
            assert_eq!(error.same(&app_user_stop_reason()), owner_first);
            assert_eq!(error.is(RECOVERY_TIMEOUT), !owner_first);
            assert_eq!(log.all(), ["waiting", if owner_first { "cancelled" } else { "failed" }]);
            assert_eq!(calls.get(), 1);
        });
    }
}

#[test]
fn a_completed_result_survives_a_stop_during_the_last_event() {
    run_paused(async {
        let stop = Rc::new(AbortController::new());
        let on_event: EventSink = Rc::new({
            let stop = stop.clone();
            move |event| {
                if matches!(event, EngineStreamEvent::EngineRetry { status, .. } if status == "resumed") {
                    stop.abort_with(app_user_stop_reason());
                }
                Promise::resolved(())
            }
        });
        let (result, calls) = recover(
            RecoveryOptions { runtime_budget: budget(60_000, 20_000), signal: Some(stop.signal()), on_event: Some(on_event), ..options() },
            |call, _, _, _| if call == 1 { Promise::rejected(failure(None)) } else { Promise::resolved("done") },
        );
        advance(2000).await;
        assert_eq!(result.peek().unwrap().unwrap(), "done");
        assert_eq!(calls.get(), 2);
    });
}

#[test]
fn the_original_cap_holds_during_a_resumed_turn() {
    for unconfirmed in [false, true] {
        run_paused(async move {
            let (result, calls) = recover(RecoveryOptions { runtime_budget: budget(5000, 3000), ..options() }, move |call, _, progress, signal| {
                if call == 1 {
                    return Promise::rejected(failure(None));
                }
                Promise::start(async move {
                    progress().await?;
                    signal.unwrap().cancelled().await;
                    Err(if unconfirmed { cancellation_unconfirmed(None, None) } else { JsError::aborted() })
                })
            });
            advance(2999).await;
            assert!(result.peek().is_none());
            advance(1).await;
            assert!(result.peek().unwrap().unwrap_err().is(if unconfirmed { CANCELLATION_UNCONFIRMED } else { RECOVERY_TIMEOUT }));
            assert_eq!(calls.get(), 2);
        });
    }
}

#[test]
fn never_retries_an_unconfirmed_or_final_failure() {
    run_paused(async {
        let blank = EngineRetryReceipt { session_id: " ".to_owned(), ..receipt(EngineRetryReason::Capacity, None) };
        for error in [
            JsError::new("fetch failed"),
            JsError::new("Selected model is at capacity"),
            cancellation_unconfirmed(None, None),
            incomplete("empty", Incomplete::INTERRUPTED),
            JsError::new("authentication expired"),
            JsError::new("quota exceeded"),
            engine_retryable_error("no session", blank, None),
        ] {
            let known = error.clone();
            let (result, calls) = recover(options(), move |_, _, _, _| Promise::rejected(known.clone()));
            assert!(result.await.unwrap_err().same(&error));
            assert_eq!(calls.get(), 1);
        }
        assert!(engine_retry_receipt(&JsError::new("x")).is_none());
        assert!(stop_too_late().is(STOP_TOO_LATE));
    });
}

// Codex retry tools

fn item(id: &str, status: &str) -> Value {
    json!({ "type": "commandExecution", "id": id, "status": status, "processId": "pty-1" })
}

fn response(status: &str, turn_id: &str, id: &str) -> Value {
    json!({ "data": [{ "turnId": turn_id, "item": item(id, status) }] })
}

fn running() -> Value {
    response("inProgress", "failed-turn", "command")
}

fn completed() -> Value {
    response("completed", "failed-turn", "command")
}

type Reply = Rc<dyn Fn() -> Promise<Value>>;

/// The mocks of the original's `fixture()`.
#[derive(Clone)]
struct Fixture {
    requested: Vec<String>,
    terminal: Value,
    reply: Rc<RefCell<Reply>>,
    reads: Rc<Cell<u32>>,
    settled: Rc<RefCell<Vec<Value>>>,
    waiting: Log,
    /// The observer that never returns.
    stalled: Option<&'static str>,
    available: Rc<Cell<bool>>,
    signal: Option<AbortSignal>,
}

impl Fixture {
    fn new(reply: Value) -> Self {
        let fixture = Self {
            requested: vec!["command".to_owned()],
            terminal: json!([]),
            reply: Rc::new(RefCell::new(Rc::new(|| Promise::resolved(Value::Null)))),
            reads: Rc::default(),
            settled: Rc::default(),
            waiting: Log::new(),
            stalled: None,
            available: Rc::new(Cell::new(true)),
            signal: None,
        };
        fixture.answer(reply);
        fixture
    }

    fn answer(&self, reply: Value) {
        self.answer_with(move || Promise::resolved(reply.clone()));
    }

    fn answer_with(&self, reply: impl Fn() -> Promise<Value> + 'static) {
        *self.reply.borrow_mut() = Rc::new(reply);
    }

    fn start(&self) -> Promise<()> {
        let fixture = self.clone();
        Promise::start(async move {
            let observed = |name| if fixture.stalled == Some(name) { Promise::start(pending()) } else { Promise::resolved(()) };
            let input = RetryCommands {
                turn_id: "failed-turn",
                owned_ids: &HashSet::from(["command".to_owned()]),
                requested_ids: &fixture.requested,
                terminal_items: &fixture.terminal,
                read: &|ids, _| {
                    assert_eq!(ids, ["command"]);
                    fixture.reads.set(fixture.reads.get() + 1);
                    let reply = fixture.reply.borrow().clone();
                    reply()
                },
                settled: &|item| {
                    fixture.settled.borrow_mut().push(item);
                    observed("settled")
                },
                waiting: &|ids| {
                    fixture.waiting.add(ids.join(","));
                    observed("waiting")
                },
                is_available: Some(&|| fixture.available.get()),
                signal: fixture.signal.clone(),
            };
            reconcile_codex_retry_commands(input).await
        })
    }

    /// Calls of `read`, `settled` and `waiting`.
    fn calls(&self) -> (u32, usize, usize) {
        (self.reads.get(), self.settled.borrow().len(), self.waiting.all().len())
    }
}

#[test]
fn waits_for_a_command_that_ends_after_the_provider_window() {
    for reply in [running(), json!({ "data": [] })] {
        run_paused(async move {
            let fixture = Fixture::new(reply);
            let waiting = fixture.start();
            advance(16 * 60_000).await;
            assert!(!waiting.is_settled() && fixture.settled.borrow().is_empty());
            fixture.answer(completed());
            advance(30_000).await;
            waiting.peek().unwrap().unwrap();
            assert_eq!(*fixture.settled.borrow(), [item("command", "completed")]);
            assert_eq!(fixture.waiting.all(), ["command"]);
        });
    }
}

#[test]
fn accepts_exact_summaries_and_leaves_everything_else_unresolved() {
    run_paused(async {
        for status in ["completed", "failed", "declined"] {
            let mut fixture = Fixture::new(running());
            fixture.terminal = json!([item("foreign", "completed"), item("command", status)]);
            fixture.start().await.unwrap();
            assert_eq!(*fixture.settled.borrow(), [item("command", status)]);
            assert_eq!(fixture.calls(), (0, 1, 0));
        }
        let mut other_kind = completed();
        other_kind["data"][0]["item"]["type"] = json!("mcpToolCall");
        for reply in [
            response("completed", "foreign-turn", "command"),
            response("completed", "failed-turn", "foreign-command"),
            response("unknown", "failed-turn", "command"),
            json!({}),
            other_kind,
        ] {
            let fixture = Fixture::new(reply);
            fixture.start().await.unwrap();
            assert_eq!(fixture.calls(), (1, 0, 1));
        }
        let mut fixture = Fixture::new(running());
        fixture.requested.push("unknown".to_owned());
        fixture.start().await.unwrap();
        assert_eq!(fixture.calls(), (0, 0, 0));
    });
}

#[test]
fn bounds_the_wait_and_failed_reads() {
    run_paused(async {
        let fixture = Fixture::new(running());
        let waiting = fixture.start();
        advance(CODEX_RETRY_TOOL_WAIT_MS).await;
        waiting.peek().unwrap().unwrap();
        let calls = fixture.calls();
        assert_eq!(calls.1, 0);
        advance(10_000).await;
        assert_eq!(fixture.calls(), calls);

        let fixture = Fixture::new(running());
        fixture.answer_with(|| Promise::rejected(JsError::new("RPC unavailable")));
        let waiting = fixture.start();
        advance(20_000).await;
        waiting.peek().unwrap().unwrap();
        assert_eq!(fixture.calls(), (3, 0, 1));

        let fixture = Fixture::new(running());
        let first = Cell::new(true);
        fixture.answer_with(move || if first.replace(false) { Promise::rejected(JsError::new("temporary")) } else { Promise::resolved(completed()) });
        let waiting = fixture.start();
        advance(5000).await;
        waiting.peek().unwrap().unwrap();
        assert_eq!(fixture.calls(), (2, 1, 1));

        // Losing the native owner fails closed without reading from a replacement.
        let fixture = Fixture::new(running());
        let available = fixture.available.clone();
        fixture.answer_with(move || {
            available.set(false);
            Promise::rejected(JsError::new("owner exited"))
        });
        fixture.start().await.unwrap();
        assert_eq!(fixture.calls(), (1, 0, 1));
    });
}

#[test]
fn a_stop_releases_the_wait_without_claiming_that_the_command_stopped() {
    run_paused(async {
        let controller = AbortController::new();
        let fixture = Fixture { signal: Some(controller.signal()), ..Fixture::new(running()) };
        let waiting = fixture.start();
        advance(0).await;
        controller.abort();
        settle().await;
        assert!(waiting.peek().unwrap().unwrap_err().is(CANCELLATION_UNCONFIRMED));
        let calls = fixture.calls();
        advance(60_000).await;
        assert_eq!((fixture.calls(), calls.1), (calls, 0));

        for observer in ["waiting", "settled"] {
            let controller = AbortController::new();
            let mut fixture = Fixture { stalled: Some(observer), signal: Some(controller.signal()), ..Fixture::new(running()) };
            if observer == "settled" {
                fixture.terminal = json!([item("command", "completed")]);
            }
            let active = fixture.start();
            advance(0).await;
            let expected = if observer == "waiting" { (0, 0, 1) } else { (0, 1, 0) };
            assert_eq!(fixture.calls(), expected);
            controller.abort();
            settle().await;
            let error = active.peek().unwrap().unwrap_err();
            assert!(error.is(CANCELLATION_UNCONFIRMED));
            assert_eq!(error.get_str("reason").as_deref(), Some("tool-recovery"));
            assert_eq!(fixture.calls(), expected);
        }
    });
}

#[test]
fn a_runtime_deadline_is_not_a_users_stop() {
    run_paused(async {
        let fixture = Fixture::new(running());
        let on_failure: OnFailure = Rc::new({
            let fixture = fixture.clone();
            move |_, _, signal| Fixture { signal, ..fixture.clone() }.start()
        });
        let (result, calls) = always_failing(RecoveryOptions { runtime_budget: budget(1000, 1000), on_failure: Some(on_failure), ..options() });
        advance(1000).await;
        let error = result.peek().unwrap().unwrap_err();
        assert!(error.is(CANCELLATION_UNCONFIRMED) && error.cause().is_some_and(|cause| cause.is(RECOVERY_TIMEOUT)));
        assert_eq!(error.get_str("reason").as_deref(), Some("runtime-deadline"));
        assert_eq!((calls.get(), fixture.settled.borrow().len()), (1, 0));

        let controller = AbortController::new();
        controller.abort_with(recovery_timeout(1000));
        let fixture = Fixture { signal: Some(controller.signal()), ..Fixture::new(running()) };
        let error = fixture.start().await.unwrap_err();
        assert_eq!(error.get_str("reason").as_deref(), Some("runtime-deadline"));
        assert_eq!(fixture.calls(), (0, 0, 0));
    });
}

// Turn cancellation

#[test]
fn an_app_stop_keeps_its_identity_through_combined_signals() {
    run_paused(async {
        let (app, other) = (AbortController::new(), AbortController::new());
        let combined = AbortSignal::any([app.signal(), other.signal()]);
        assert!(app_stop_kill_options(Some(&combined)).is_none() && app_stop_kill_options(None).is_none());
        app.abort_with(app_user_stop_reason());
        assert!(combined.reason().unwrap().same(&app_user_stop_reason()));
        assert_eq!(app_stop_kill_options(Some(&combined)).unwrap().grace_ms, Some(APP_STOP_PROCESS_GRACE_MS));
        assert!(!is_teamwork_stop(Some(&combined)));
        // The same words are not the same reason.
        other.abort_with(JsError::new("Task was stopped by user"));
        assert!(app_stop_kill_options(Some(&other.signal())).is_none());
        let teamwork = AbortController::new();
        teamwork.abort_with(teamwork_stop_reason());
        assert!(is_teamwork_stop(Some(&teamwork.signal())));
    });
}

#[test]
fn an_abort_ends_a_wait_but_not_the_work() {
    run_paused(async {
        let controller = AbortController::new();
        let (work, started) = (Deferred::<&str>::new(), Rc::new(Cell::new(0)));
        let begin = {
            let (work, started) = (work.clone(), started.clone());
            move || {
                started.set(started.get() + 1);
                work.promise()
            }
        };
        let race = {
            let (begin, signal) = (begin.clone(), controller.signal());
            Promise::start(async move { race_abort(begin, &signal, || "aborted").await })
        };
        settle().await;
        assert!(!race.is_settled());
        controller.abort();
        settle().await;
        assert_eq!(race.peek().unwrap().unwrap(), "aborted");
        assert!(work.resolve("late"));
        assert_eq!(race_abort(begin.clone(), &controller.signal(), || "aborted").await.unwrap(), "aborted");
        assert_eq!(started.get(), 1);
        assert_eq!(race_abort(begin, &AbortController::new().signal(), || "aborted").await.unwrap(), "late");
        let open = AbortController::new().signal();
        let failed = race_abort(|| Promise::<&str>::rejected(JsError::new("no")), &open, || "aborted").await;
        assert_eq!(failed.unwrap_err().message(), "no");
    });
}

// Session restart

#[test]
fn a_restart_is_shared_honest_about_timeouts_and_fences_the_old_process() {
    run_paused(async {
        let (exit, stops) = (Deferred::<()>::new(), Rc::new(Cell::new(0)));
        let process = RestartProcess {
            exited: exit.promise(),
            stop: Rc::new({
                let stops = stops.clone();
                move || {
                    stops.set(stops.get() + 1);
                    Box::pin(async { Ok(()) })
                }
            }),
        };
        let restarts = EngineSessionRestarts::new();
        let first = restarts.close("session", Some(process), None);
        assert!(restarts.close("session", None, None).same(&first));
        advance(8000).await;
        assert_eq!(first.peek().unwrap().unwrap(), RestartOutcome::ExitUnconfirmed);
        assert!(restarts.exiting("session").is_some());
        assert_eq!(stops.get(), 1);

        let retry = restarts.close("session", None, None);
        advance(0).await;
        exit.resolve(());
        assert_eq!(retry.await.unwrap(), RestartOutcome::Closed);
        assert_eq!(stops.get(), 2);
        assert!(restarts.exiting("session").is_none());
        assert_eq!(restarts.close("session", None, None).await.unwrap(), RestartOutcome::NotRunning);
    });
}

#[test]
fn a_restart_lets_the_caller_stop_first_but_not_forever() {
    run_paused(async {
        let log = Log::new();
        let process = |log: &Log| {
            let (exit, log) = (Deferred::<()>::new(), log.clone());
            let exited = exit.promise();
            let stop: Rc<dyn Fn() -> tb_js::promise::LocalFuture<'static, Res>> = Rc::new(move || {
                log.add("stop");
                exit.resolve(());
                Box::pin(async { Err(JsError::new("ignored")) })
            });
            RestartProcess { exited, stop }
        };
        let step = |log: &Log, stalls: bool| -> Option<tb_engine_kit::engine_session_restart::Step> {
            let log = log.clone();
            Some(Box::new(move || {
                Box::pin(async move {
                    log.add("before");
                    if stalls { pending().await } else { Err(JsError::new("ignored too")) }
                })
            }))
        };
        let restarts = EngineSessionRestarts::new();
        assert_eq!(restarts.close("a", Some(process(&log)), step(&log, false)).await.unwrap(), RestartOutcome::Closed);
        assert_eq!(log.all(), ["before", "stop"]);
        let stalled = restarts.close("b", Some(process(&log)), step(&log, true));
        advance(7999).await;
        assert_eq!(log.all(), ["before", "stop", "before"]);
        advance(1).await;
        assert_eq!(stalled.peek().unwrap().unwrap(), RestartOutcome::Closed);
        assert_eq!(restarts.close("c", None, step(&log, false)).await.unwrap(), RestartOutcome::NotRunning);
        assert_eq!(log.all(), ["before", "stop", "before", "stop", "before"]);
    });
}

// ACP message stream

fn acp(failures: &Log) -> (Pipe, AcpReadable) {
    let (ours, engine) = Pipe::pair();
    let log = failures.clone();
    let reader = create_acp_readable(
        &ours,
        AcpReadableOptions {
            max_frame_bytes: 40,
            overflow_message: "record too large".to_owned(),
            invalid_json_message: Box::new(|_| "invalid JSON".to_owned()),
            on_activity: Box::new(|| {}),
            on_failure: Some(Box::new(move |error| log.add(error.message()))),
        },
    );
    (engine, reader)
}

#[test]
fn delivers_valid_records_before_the_error() {
    for (bad, expected) in [(format!("{{\"text\":\"{}\"}}", "a".repeat(36)), "record too large"), ("{\"text\":".to_owned(), "invalid JSON")] {
        run(async move {
            let failures = Log::new();
            let (engine, reader) = acp(&failures);
            let waiting = {
                let reader = reader.clone();
                Promise::start(async move { reader.next().await })
            };
            let good = json!({ "text": "汉🙂" });
            drop(engine.write(format!("{good}\r\n{good}\n{bad}\n")));
            assert_eq!(waiting.await.unwrap(), Some(good.clone()));
            assert_eq!(reader.next().await.unwrap(), Some(good));
            assert!(failures.all().is_empty());
            assert_eq!(reader.next().await.unwrap_err().message(), expected);
            assert_eq!(failures.all(), [expected]);
            assert!(reader.next().await.is_err());
            assert_eq!(failures.all(), [expected]);
        });
    }
}

#[test]
fn reads_the_same_messages_from_any_fragments() {
    run(async {
        let messages = [json!({ "text": "汉🙂" }), json!({ "text": "second" }), json!({ "text": "tail" })];
        let wire = messages.each_ref().map(ToString::to_string).join("\r\n").into_bytes();
        for seed in [1_u32, 3, 17, 42] {
            let failures = Log::new();
            let (engine, reader) = acp(&failures);
            let (mut state, mut start) = (seed, 0);
            while start < wire.len() {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let end = wire.len().min(start + (state % 7) as usize + 1);
                drop(engine.write(wire[start..end].to_vec()));
                start = end;
            }
            engine.end();
            for message in &messages {
                assert_eq!(reader.next().await.unwrap().as_ref(), Some(message));
            }
            assert_eq!(reader.next().await.unwrap(), None);
            assert!(failures.all().is_empty());
        }
        // Cancelling forgets what is left.
        let (engine, reader) = acp(&Log::new());
        drop(engine.write("{\"a\":1}\n{\"a\":2}\n"));
        assert_eq!(reader.next().await.unwrap(), Some(json!({ "a": 1 })));
        reader.cancel();
        assert_eq!(reader.next().await.unwrap(), None);
    });
}
