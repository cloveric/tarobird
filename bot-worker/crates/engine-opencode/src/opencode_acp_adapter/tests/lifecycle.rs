//! Time limits, processes that hang or are lost, and closing.
use std::time::Instant;

use tb_engine_api::errors::{INCOMPLETE_RESPONSE, TURN_CANCELLED};
use tb_js::AbortController;

use super::*;
use crate::testing::{expect, run, sleep, until};

#[test]
fn tells_time_limits_and_unrequested_cancellation_apart() {
    run(async {
        let bot = Bot::new("timeouts");
        for (turn, inactivity, words) in
            [(Some(120), None, "OpenCode turn timed out after 1 minute"), (None, Some(120), "OpenCode turn became inactive after 1 minute")]
        {
            let adapter = bot.with(OpenCodeAcpAdapterOptions { turn_timeout_ms: Some(turn), inactivity_timeout_ms: Some(inactivity), ..bot.options() });
            let error = refusal(&adapter, "tarobot-3-limit", message("[STEER_WAIT]")).await;
            assert!(!error.is(TURN_CANCELLED));
            assert_eq!(error.message(), words);
            assert_eq!(adapter.turn_runtime_limit_ms(), Some(turn));
            // A cancellation nobody asked for is an incomplete answer, not a user's stop.
            let error = refusal(&adapter, "tarobot-5-cancel", message("[UNREQUESTED_CANCEL]")).await;
            assert!(error.is(INCOMPLETE_RESPONSE) && !error.is(TURN_CANCELLED));
            adapter.destroy().await.unwrap();
        }
    });
}

#[test]
fn ends_a_hanging_start_on_destroy_and_abort() {
    run(async {
        let bot = Bot::new("hang");
        let hanging = || {
            let killed = Rc::new(RefCell::new(Vec::new()));
            let seen = killed.clone();
            let adapter = bot.with(OpenCodeAcpAdapterOptions {
                initialize_timeout_ms: Some(15_000),
                child_env: bot.env(&[("MOCK_HANG_INITIALIZE", "1")]),
                kill_process_tree_fn: Some(Rc::new(move |pid, grace_ms| {
                    seen.borrow_mut().push(grace_ms);
                    drop(kill_process_tree(pid, KillOptions { grace_ms: Some(100), ..KillOptions::default() }));
                })),
                ..bot.options()
            });
            (adapter, killed)
        };
        let begun = Instant::now();
        let (adapter, killed) = hanging();
        let pending = begin(&adapter, "tarobot-1-hang1", message("hi"));
        sleep(80).await;
        adapter.destroy().await.unwrap();
        assert_eq!(pending.await.unwrap_err().message(), "Adapter destroyed");
        assert_eq!(*killed.borrow(), [None]);

        let (adapter, killed) = hanging();
        let stop = AbortController::new();
        let pending = begin(&adapter, "tarobot-1-hang2", UserMessageInput { abort_signal: Some(stop.signal()), ..message("hi") });
        sleep(80).await;
        stop.abort();
        assert!(pending.await.unwrap_err().is(TURN_CANCELLED));
        until("the kill", || !killed.borrow().is_empty()).await;
        assert_eq!(*killed.borrow(), [Some(650)]);
        assert!(begun.elapsed().as_secs() < 6);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn closes_a_starting_process_that_other_settings_replace() {
    run(async {
        let bot = Bot::new("mismatch");
        let other = bot.dir.path("ws2");
        std::fs::create_dir(&other).unwrap();
        let killed = Rc::new(Cell::new(0));
        let count = killed.clone();
        let adapter = bot.with(OpenCodeAcpAdapterOptions {
            child_env: bot.env(&[("MOCK_START_DELAY_MS", "120")]),
            kill_process_tree_fn: Some(Rc::new(move |pid, _| {
                count.set(count.get() + 1);
                drop(kill_process_tree(pid, KillOptions { grace_ms: Some(100), ..KillOptions::default() }));
            })),
            ..bot.options()
        });
        let within = |text: &str, folder: &str| UserMessageInput { workspace_override: Some(folder.to_owned()), ..message(text) };
        let first = begin(&adapter, "tarobot-1-mismatch", within("first", &bot.dir.text()));
        sleep(20).await;
        let second = begin(&adapter, "tarobot-1-mismatch", within("second", &other));
        let error = first.await.unwrap_err();
        assert!(error.message().contains("no longer available") || error.message().contains("busy"), "{}", error.message());
        assert!(second.await.unwrap().text.contains("echo:second"));
        assert!(killed.get() >= 1);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn does_not_reap_a_worker_with_a_pending_wake() {
    run(async {
        let bot = Bot::new("wake-reap");
        let adapter =
            bot.with(OpenCodeAcpAdapterOptions { wake_quiet_ms: Some(160), idle_worker_ttl_ms: Some(30), idle_sweep_interval_ms: Some(25), ..bot.options() });
        let events = Events::default();
        seed(&adapter, events.message("[SUBAGENT_BG_WAKE]")).await;
        until("the wake", || !events.of("task_notification").is_empty()).await;
        let expected = json!([{ "status": "completed", "origin": "bound", "text": "Subagent finished with RESULT_42." }]);
        expect(events.of("task_notification"), expected);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn drains_much_error_output_of_every_process() {
    run(async {
        let bot = Bot::new("noisy");
        let adapter = bot.with(OpenCodeAcpAdapterOptions { child_env: bot.env(&[("MOCK_NOISY_STDERR", "1")]), ..bot.options() });
        let id = seed(&adapter, message("ok")).await;
        let listed = adapter.list_external_sessions(Some(&bot.dir.text()), None).await.unwrap();
        assert!(listed.iter().any(|session| session.session_id == id));
        let side = adapter.open_side_session(OpenSideInput { source_session_id: id, ..Default::default() }).await.unwrap();
        let answer = side.send(SideMessage {
            text: "hi".to_owned(),
            attachments: Vec::new(),
            app_platform_tools: None,
            turn_instructions: None,
            on_engine_event: Events::default().sink(),
            abort_signal: AbortController::new().signal(),
        });
        assert!(answer.await.unwrap().text.contains("echo:hi"));
        side.dispose().await.unwrap();
        adapter.destroy().await.unwrap();
    });
}

/// The App service defers a receipt by failing from this callback; its error
/// is what the caller gets then, not the reason of the failed start.
#[test]
fn lets_the_startup_callback_replace_the_failure() {
    run(async {
        let bot = Bot::new("startup-failure");
        let refuse_all: SpawnFn = Rc::new(|_, _, _| Err(JsError::new("spawn refused")));
        let without_pipes: SpawnFn = Rc::new(|_, _, _| {
            use tb_engine_kit::child::{Stdio, fake::FakeChild};
            Ok(FakeChild::with_stdio(77, &[Stdio::Ignore; 3]).child)
        });
        let hangs = OpenCodeAcpAdapterOptions { child_env: bot.env(&[("MOCK_HANG_INITIALIZE", "1")]), initialize_timeout_ms: Some(50), ..bot.options() };
        for (options, reason) in [
            (OpenCodeAcpAdapterOptions { spawn_fn: Some(refuse_all), ..bot.options() }, "spawn refused"),
            (OpenCodeAcpAdapterOptions { spawn_fn: Some(without_pipes), ..bot.options() }, "OpenCode ACP child process did not expose stdio pipes"),
            (hangs, "OpenCode ACP initialize timed out"),
        ] {
            let adapter = bot.with(options);
            for replaced in [false, true] {
                let told = Rc::new(RefCell::new(None));
                let seen = told.clone();
                let on_pre_input_startup_failure: Rc<dyn Fn(&JsError) -> Res> = Rc::new(move |error| {
                    *seen.borrow_mut() = Some(error.message().to_owned());
                    if replaced { Err(JsError::class(&["ReceiptDeferredError"], "receipt deferred")) } else { Ok(()) }
                });
                let input = UserMessageInput { on_pre_input_startup_failure: Some(on_pre_input_startup_failure), ..message("hi") };
                let error = refusal(&adapter, "tarobot-1-startup", input).await;
                assert_eq!(told.borrow().as_deref(), Some(reason));
                assert_eq!(error.message(), if replaced { "receipt deferred" } else { reason });
                assert_eq!(error.is("ReceiptDeferredError"), replaced);
            }
            adapter.destroy().await.unwrap();
        }
    });
}
