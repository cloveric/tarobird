//! `tests/omp-rpc-adapter.test.ts` (Fable 5 #2 and #3): nothing survives a
//! start that is interrupted or fails.
#![cfg(unix)]
mod common;

use common::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tb_engine_api::*;
use tb_engine_kit::child::fake::EngineWithCommand;
use tb_engine_omp::omp_bridge_host::{OmpBridgeEndpoint, open_omp_bridge_endpoint};
use tb_engine_omp::omp_rpc_adapter::{OmpRpcAdapter, OmpRpcAdapterOptions, OpenOmpBridgeFn};
use tb_engine_omp::omp_rpc_client::{OMP_STARTUP_ERROR, OmpExit};
use tb_js::{AbortController, Deferred, Value, json};

/// Real endpoints nobody connects to.
fn silent_bridge() -> (OpenOmpBridgeFn, Rc<RefCell<Vec<OmpBridgeEndpoint>>>) {
    let opened: Rc<RefCell<Vec<OmpBridgeEndpoint>>> = Rc::default();
    let list = opened.clone();
    let open: OpenOmpBridgeFn = Rc::new(move |input| {
        let list = list.clone();
        Box::pin(async move {
            let endpoint = open_omp_bridge_endpoint(input).await?;
            list.borrow_mut().push(endpoint.clone());
            Ok(endpoint)
        })
    });
    (open, opened)
}

#[track_caller]
fn disposed(endpoint: &OmpBridgeEndpoint) {
    let failed = endpoint.connection().peek().expect("a disposed endpoint").map(drop).unwrap_err();
    assert_eq!(failed.message(), "omp bridge handshake failed: disposed");
    assert!(!std::path::Path::new(endpoint.env().get("TAROBIRD_OMP_BRIDGE_ENDPOINT").unwrap()).exists());
}

fn gated(dir: &TempDir, open: OpenOmpBridgeFn) -> OmpRpcAdapterOptions {
    OmpRpcAdapterOptions {
        config_path: Some(dir.config(json!({ "engine": "omp", "approvalMode": "bypass" }))),
        bridge_extension_path: Some(Some("/synthetic/omp-bridge-extension.js".into())),
        open_bridge_fn: Some(open),
        ..options(dir)
    }
}

#[test]
fn destroy_ends_a_start_that_waits_for_the_state() {
    run(async {
        let dir = TempDir::new();
        let (open, opened) = silent_bridge();
        let seen = Rc::new(Cell::new(false));
        let asked = seen.clone();
        let (adapter, spawned) = scripted(gated(&dir, open), move |cmd, _| {
            let state = kind(cmd) == "get_state";
            asked.set(asked.get() || state);
            state
        });
        let turn = send(&adapter, "conv-destroy-a", message("hello"));
        until("get_state", || seen.get()).await;
        adapter.destroy().await.unwrap();
        fails_with(turn.await, "destroyed");
        assert!(spawned.last().killed());
        disposed(&opened.borrow()[0]);
        assert!(!spawned.last().received_types().contains(&"prompt".into()));
        assert!(!adapter.has_pending_native_work());
        fails_with(adapter.send_user_message("conv-destroy-a", message("after destroy")).await, "destroyed");
    });
}

#[test]
fn destroy_ends_a_start_that_waits_for_ready() {
    run(async {
        let dir = TempDir::new();
        let (open, opened) = silent_bridge();
        let (spawn, kill, spawned) = spawner(|_| FakeOmp::new(|_, _| {}));
        let adapter = OmpRpcAdapter::new(OmpRpcAdapterOptions { spawn_fn: Some(spawn), kill_process_tree_fn: Some(kill), ..gated(&dir, open) });
        let turn = send(&adapter, "conv-destroy-b", message("hello"));
        until("the process", || spawned.count() == 1).await;
        adapter.destroy().await.unwrap();
        fails_with(turn.await, "destroyed");
        assert!(spawned.last().killed());
        disposed(&opened.borrow()[0]);
    });
}

#[test]
fn an_endpoint_that_opens_after_destroy_is_disposed_and_nothing_starts() {
    run(async {
        let dir = TempDir::new();
        let (asked, gate) = (Rc::new(Cell::new(false)), Deferred::<()>::new());
        let (waiting, held) = (asked.clone(), gate.promise());
        let late: Rc<RefCell<Option<OmpBridgeEndpoint>>> = Rc::default();
        let slot = late.clone();
        let open: OpenOmpBridgeFn = Rc::new(move |input| {
            waiting.set(true);
            let (held, slot) = (held.clone(), slot.clone());
            Box::pin(async move {
                held.await?;
                let endpoint = open_omp_bridge_endpoint(input).await?;
                *slot.borrow_mut() = Some(endpoint.clone());
                Ok(endpoint)
            })
        });
        let (adapter, spawned) = scripted(gated(&dir, open), |_, _| false);
        let turn = send(&adapter, "conv-destroy-c", message("hello"));
        until("the bridge", || asked.get()).await;
        adapter.destroy().await.unwrap();
        fails_with(turn.await, "destroyed");
        gate.resolve(());
        until("the disposal", || late.borrow().as_ref().is_some_and(|endpoint| endpoint.connection().is_settled())).await;
        disposed(late.borrow().as_ref().unwrap());
        assert_eq!(spawned.count(), 0);
    });
}

#[test]
fn a_failing_start_leaves_no_process_and_no_socket() {
    for (broken, part) in [("get_state", "get_state exploded"), ("open_session", "open_session exploded")] {
        run(async {
            let dir = TempDir::new();
            let (open, opened) = silent_bridge();
            let (adapter, spawned) = scripted(gated(&dir, open), move |cmd, omp| {
                let fails = kind(cmd) == broken;
                if fails {
                    omp.fail(cmd, &format!("{broken} exploded"), Some("internal_error"));
                }
                fails
            });
            fails_with(adapter.send_user_message("conv-leak", message("hi")).await, part);
            assert!(spawned.last().killed(), "{broken}");
            disposed(&opened.borrow()[0]);
            assert!(!adapter.has_pending_native_work());
            adapter.destroy().await.unwrap();
        });
    }
}

#[test]
fn a_process_that_ends_before_ready_reports_its_last_words() {
    run(async {
        let dir = TempDir::new();
        let (spawn, kill, spawned) = spawner(|_| {
            let fake = FakeOmp::new(|_, _| {});
            fake.stderr("synthetic failure\n");
            let ending = fake.clone();
            tb_js::spawn(async move {
                sleep(5).await;
                ending.exit(3);
            });
            fake
        });
        let adapter = OmpRpcAdapter::new(OmpRpcAdapterOptions { spawn_fn: Some(spawn), kill_process_tree_fn: Some(kill), ..options(&dir) });
        let failed = error(adapter.send_user_message("conv-exit", message("hi")).await);
        assert!(failed.is(OMP_STARTUP_ERROR) && failed.message().contains("code=3"), "{failed:?}");
        assert_eq!(failed.data::<OmpExit>().unwrap().stderr_tail, "synthetic failure\n");
        assert_eq!(failed.get_str("reason").as_deref(), Some("exit"));
        assert_eq!(spawned.count(), 1);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn a_process_that_never_gets_ready_is_stopped() {
    run(async {
        let dir = TempDir::new();
        let (spawn, kill, spawned) = spawner(|_| FakeOmp::new(|_, _| {}));
        let adapter =
            OmpRpcAdapter::new(OmpRpcAdapterOptions { spawn_fn: Some(spawn), kill_process_tree_fn: Some(kill), startup_timeout_ms: Some(20), ..options(&dir) });
        let failed = error(adapter.send_user_message("conv-slow", message("hi")).await);
        assert_eq!((failed.is(OMP_STARTUP_ERROR), failed.get_str("reason").as_deref()), (true, Some("timeout")));
        assert!(spawned.last().killed());
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn a_process_that_dies_during_a_turn_fails_it_and_the_next_message_starts_a_new_one() {
    run(async {
        let dir = TempDir::new();
        let prompts = Rc::new(Cell::new(0));
        let count = prompts.clone();
        let (adapter, spawned) = scripted(options(&dir), move |cmd: &Value, omp| {
            if kind(cmd) != "prompt" {
                return false;
            }
            count.set(count.get() + 1);
            omp.reply(cmd, json!({}));
            if count.get() == 1 {
                omp.stderr("synthetic crash");
                omp.exit(7);
            } else {
                omp.answer("Back again");
                omp.finish(cmd, true);
            }
            true
        });
        let failed = error(adapter.send_user_message("conv-crash", message("first")).await);
        assert_eq!(failed.message(), "omp process exited unexpectedly before turn settled");
        let result = adapter.send_user_message("conv-crash", message("second")).await.unwrap();
        assert_eq!((&*result.text, spawned.count()), ("Back again", 2));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn a_program_its_shell_had_started_ends_with_a_process_that_died_and_only_then() {
    for died in [true, false] {
        run(async {
            let (dir, mut engine) = (TempDir::new(), EngineWithCommand::start());
            let pid = engine.process.id();
            let (spawn, kill, spawned) = spawner(move |_| {
                let fake = FakeOmp::with_pid(pid, |cmd, omp| {
                    if kind(cmd) != "prompt" {
                        return answer_default(cmd, omp);
                    }
                    omp.reply(cmd, json!({}));
                    omp.send(json!({ "type": "tool_execution_start", "toolCallId": "call", "toolName": "bash", "args": { "command": "/bin/sleep 60" } }));
                });
                fake.ready();
                fake
            });
            let adapter = OmpRpcAdapter::new(OmpRpcAdapterOptions { spawn_fn: Some(spawn), kill_process_tree_fn: Some(kill), ..options(&dir) });
            let turn = send(&adapter, "conv-died", message("Wait"));
            sleep(1_500).await;
            engine.die();
            if died {
                spawned.last().exit(137);
            } else {
                adapter.destroy().await.unwrap();
            }
            error(turn.await);
            sleep(1_000).await;
            assert_eq!(engine.command_goes_on(), !died);
            adapter.destroy().await.unwrap();
        });
    }
}

#[test]
fn stopping_a_turn_before_or_during_the_start_starts_no_turn() {
    run(async {
        let dir = TempDir::new();
        let (adapter, spawned) = scripted(options(&dir), |cmd, _| kind(cmd) == "get_state");
        let controller = AbortController::new();
        controller.abort();
        let input = |controller: &AbortController| UserMessageInput { abort_signal: Some(controller.signal()), ..message("hi") };
        assert!(error(adapter.send_user_message("conv-preabort", input(&controller)).await).is("AbortError"));
        assert_eq!(spawned.count(), 0);

        let controller = AbortController::new();
        let turn = send(&adapter, "conv-abort", input(&controller));
        until("the process", || spawned.count() == 1).await;
        controller.abort();
        assert!(error(turn.await).is("AbortError"));
        assert!(!spawned.last().received_types().contains(&"prompt".into()));
        adapter.destroy().await.unwrap();
        assert!(spawned.last().killed());
    });
}
