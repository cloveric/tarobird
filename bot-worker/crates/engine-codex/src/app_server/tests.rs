//! What the recordings cannot show, because the original tests reach into the
//! adapter for it.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::{ApprovalDecision, EngineAdapter, EngineStreamEvent, UserMessageInput};
use tb_engine_kit::child::fake::FakeChild;
use tb_js::{AbortSignal, Deferred, JsError, Promise, json};
use tb_protocol::approval_mode::ApprovalMode;

use super::process::RuntimeOptions;
use super::{CODEX_APP_SERVER_WAIT_FOR_IDLE_TIMEOUT_MS, CodexAppServerAdapter, CodexAppServerOptions, default_child_env};
use crate::test_peer::{Peer, run, settle, until};

fn adapter(peer: &Peer) -> CodexAppServerAdapter {
    adapter_with(peer, CodexAppServerOptions::default())
}

fn adapter_with(peer: &Peer, options: CodexAppServerOptions) -> CodexAppServerAdapter {
    let child_env = options.child_env.clone().or_else(|| Some(Default::default()));
    CodexAppServerAdapter::new("codex", "/srv/fixture", CodexAppServerOptions { spawn: Some(peer.spawn()), child_env, ..options })
}

fn says(text: &str) -> UserMessageInput {
    UserMessageInput { text: text.to_owned(), ..Default::default() }
}

/// Runs in the background, like a promise nobody awaits yet.
fn send(adapter: &CodexAppServerAdapter, session_id: &str, input: UserMessageInput) -> Promise<String> {
    let (adapter, session_id) = (adapter.clone(), session_id.to_owned());
    Promise::start(async move { adapter.send_user_message(&session_id, input).await.map(|response| response.text) })
}

fn deferred_receipt() -> JsError {
    JsError::class(&["ReceiptDeferredError"], "receipt deferred")
}

type Seen = Rc<RefCell<Vec<String>>>;

/// Notes every startup failure, and throws `thrown` if there is one.
fn startup_failures(thrown: Option<JsError>) -> (Seen, UserMessageInput) {
    let seen = Seen::default();
    let failures = seen.clone();
    let report = move |error: &JsError| {
        failures.borrow_mut().push(error.message().to_owned());
        thrown.clone().map_or(Ok(()), Err)
    };
    (seen, UserMessageInput { on_pre_input_startup_failure: Some(Rc::new(report)), ..says("hello") })
}

#[test]
fn an_error_of_the_startup_failure_receiver_takes_the_place_of_the_failure() {
    run(async {
        let peer = Peer::default();
        peer.refuses("initialize", "the fixture does not start");
        let adapter = adapter(&peer);

        let (seen, input) = startup_failures(None);
        let error = send(&adapter, "thread-1", input).await.unwrap_err();
        assert!(error.message().contains("the fixture does not start"), "{}", error.message());
        assert_eq!(seen.take().len(), 1);

        let (seen, input) = startup_failures(Some(deferred_receipt()));
        let error = send(&adapter, "thread-1", input).await.unwrap_err();
        assert_eq!((error.name(), error.message()), ("ReceiptDeferredError", "receipt deferred"));
        assert_eq!(seen.take().len(), 1);
    });
}

/// The restart after a `thread/read` that got no answer has its own report. A
/// deferred receipt is not reported again on the way out; another error is, as
/// in the original.
#[test]
fn a_failed_restart_after_a_silent_child_reports_through_the_same_receiver() {
    run(async {
        for (thrown, reports) in [(Some(deferred_receipt()), 1), (None, 2)] {
            let peer = Peer::default();
            peer.holds("thread/resume");
            let adapter = adapter_with(&peer, CodexAppServerOptions { thread_read_timeout_ms: Some(50), ..Default::default() });
            let (seen, input) = startup_failures(thrown.clone());
            let turn = send(&adapter, "thread-1", input);
            peer.asked("thread/resume", 1).await;
            peer.refuses("initialize", "the replacement does not start");
            let error = turn.await.unwrap_err();
            assert_eq!(error.name() == "ReceiptDeferredError", thrown.is_some(), "{}", error.message());
            assert_eq!(peer.starts(), 2);
            let seen = seen.take();
            assert_eq!(seen.len(), reports, "{seen:?}");
            assert!(seen.iter().all(|message| message.contains("the replacement does not start")), "{seen:?}");
        }
    });
}

#[test]
fn an_approval_that_comes_after_its_process_is_gone_reaches_no_other_process() {
    run(async {
        for method in ["item/commandExecution/requestApproval", "item/fileChange/requestApproval"] {
            let (peer, answer) = (Peer::default(), Deferred::<()>::new());
            let adapter = adapter(&peer);
            let asked: Rc<RefCell<Option<AbortSignal>>> = Rc::default();
            let (clicked, signal) = (answer.promise(), asked.clone());
            let turn = send(
                &adapter,
                "thread-1",
                UserMessageInput {
                    on_approval_request: Some(Rc::new(move |request| {
                        *signal.borrow_mut() = request.abort_signal;
                        let clicked = clicked.clone();
                        Box::pin(async move {
                            clicked.await?;
                            Ok(ApprovalDecision::Allow { session: true, updated_input: None, on_answer_progress: None })
                        })
                    })),
                    ..says("hello")
                },
            );
            peer.asked("turn/start", 1).await;
            settle().await;
            peer.says(
                json!({ "id": "native-question", "method": method, "params": { "threadId": "thread-1", "turnId": "turn-1", "command": "fixture-command" } }),
            );
            until(|| asked.borrow().is_some()).await;

            peer.child().exit(Some(1), None);
            settle().await;
            assert!(asked.borrow().as_ref().unwrap().is_aborted());
            let replacement = FakeChild::new(0);
            let written = replacement.input();
            *adapter.child.borrow_mut() = Some(replacement.child.clone());
            answer.resolve(());
            settle().await;
            assert_eq!(*written.borrow(), "");
            assert!(peer.answered().is_empty());
            assert!(turn.await.is_err());
        }
    });
}

#[test]
fn compaction_of_a_turn_given_up_for_silence_does_not_reach_the_next_one() {
    run(async {
        let peer = Peer::default();
        let adapter = adapter_with(&peer, CodexAppServerOptions { turn_inactivity_timeout_ms: Some(Some(25)), ..Default::default() });
        let progress = Seen::default();
        let next = || {
            let progress = progress.clone();
            let on_engine_event = move |event| {
                if let EngineStreamEvent::ContextCompaction { status, .. } = event {
                    progress.borrow_mut().push(status);
                }
                Promise::resolved(())
            };
            send(&adapter, "thread-1", UserMessageInput { on_engine_event: Some(Rc::new(on_engine_event)), ..says("second") })
        };
        let compacts = |phase: &str| {
            let item = json!({ "type": "contextCompaction", "id": "native" });
            peer.notifies(&format!("item/{phase}"), json!({ "threadId": "thread-1", "turnId": "turn-1", "item": item }));
        };
        let finishes = |turn: &str, text: &str| {
            let turn = json!({ "id": turn, "status": "completed", "items": [{ "type": "agentMessage", "text": text }] });
            peer.notifies("turn/completed", json!({ "threadId": "thread-1", "turn": turn }));
        };

        let silent = next();
        peer.asked("turn/start", 1).await;
        settle().await;
        compacts("started");
        let error = silent.await.unwrap_err();
        assert!(error.message().contains("became inactive"), "{}", error.message());
        assert_eq!(peer.requests("turn/interrupt").len(), 1);

        peer.holds("turn/start");
        let second = next();
        peer.asked("turn/start", 2).await;
        compacts("completed");
        finishes("turn-1", "lost owner");
        peer.release();
        settle().await;
        finishes("turn-2", "new answer");
        assert_eq!(second.await.unwrap(), "new answer");
        assert_eq!(progress.take(), ["started"]);
    });
}

#[test]
fn waiting_for_an_idle_child_ends_after_its_limit_or_with_the_turn() {
    run(async {
        let peer = Peer::default();
        let adapter = adapter(&peer);
        let turn = send(&adapter, "thread-1", says("hello"));
        peer.asked("turn/start", 1).await;
        settle().await;
        let started = tokio::time::Instant::now();
        let error = adapter.wait_for_idle().await.unwrap_err();
        assert_eq!(error.message(), format!("Codex app-server did not become idle within {CODEX_APP_SERVER_WAIT_FOR_IDLE_TIMEOUT_MS}ms"));
        assert_eq!(started.elapsed().as_millis() as u64, CODEX_APP_SERVER_WAIT_FOR_IDLE_TIMEOUT_MS);
        assert!(adapter.idle_waiters.borrow().is_empty());

        let waiting = {
            let adapter = adapter.clone();
            Promise::start(async move { adapter.wait_for_idle().await })
        };
        let turn_1 = json!({ "id": "turn-1", "status": "completed", "items": [{ "type": "agentMessage", "text": "done" }] });
        peer.notifies("turn/completed", json!({ "threadId": "thread-1", "turn": turn_1 }));
        waiting.await.unwrap();
        assert_eq!(turn.await.unwrap(), "done");
    });
}

struct Config(std::path::PathBuf);

impl Config {
    fn new(text: &str) -> Self {
        let directory = std::env::temp_dir().canonicalize().unwrap().join(format!("tb-codex-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("config.json"), text).unwrap();
        Self(directory)
    }

    fn options(&self) -> CodexAppServerOptions {
        CodexAppServerOptions { config_path: self.0.join("config.json").to_str().map(str::to_owned), ..Default::default() }
    }
}

impl Drop for Config {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Starting a child settles its mode; an older value cannot leak into the turn.
#[test]
fn a_turn_asks_for_approvals_as_configured_when_it_was_admitted() {
    run(async {
        let (peer, config) = (Peer::default(), Config::new(r#"{"approvalMode":"normal"}"#));
        let adapter = adapter_with(&peer, config.options());
        adapter.current_approval_mode.set(ApprovalMode::Bypass);
        let turn = send(
            &adapter,
            "tarobot-1",
            UserMessageInput { on_approval_request: Some(Rc::new(|_| Box::pin(async { Ok(ApprovalDecision::Deny) }))), ..says("hello") },
        );
        peer.asked("turn/start", 1).await;
        assert_eq!(peer.requests("thread/start")[0]["params"]["sandbox"], "workspace-write");
        assert_eq!(peer.requests("turn/start")[0]["params"]["approvalPolicy"], "on-request");
        drop(adapter.shut_down(None, None));
        assert!(turn.await.is_err());
    });
}

/// A child is running with an older configuration, and a goal keeps it busy.
fn busy_with_a_goal(approval_mode: ApprovalMode) -> CodexAppServerAdapter {
    let adapter = adapter(&Peer::default());
    adapter.current_approval_mode.set(approval_mode);
    *adapter.initialize_key.borrow_mut() = Some("old-config".to_owned());
    *adapter.initialize_promise.borrow_mut() = Some(Promise::resolved(()));
    adapter.pretend_goal("thread-goal");
    adapter
}

fn configured_as(key: &str) -> RuntimeOptions {
    RuntimeOptions {
        approval_mode: ApprovalMode::Normal,
        effort: None,
        model: None,
        service_tier: None,
        initialize_args: Vec::new(),
        initialize_key: key.to_owned(),
    }
}

#[test]
fn a_change_that_has_to_wait_for_a_goal_neither_waits_nor_fails_the_turn() {
    run(async {
        let adapter = busy_with_a_goal(ApprovalMode::Normal);
        let started = tokio::time::Instant::now();
        // What was warned about is remembered, so that a repeated change stays quiet.
        for key in ["new-config", "new-config", "newer-config"] {
            adapter.ensure_initialized(&configured_as(key), None).await.unwrap();
            assert_eq!(adapter.deferred_config_warning_key.borrow().as_deref(), Some(key));
        }
        assert_eq!(started.elapsed().as_millis(), 0);
        assert_eq!(adapter.initialize_key.borrow().as_deref(), Some("old-config"));
        // Back to what the child runs with: the next change warns again.
        adapter.ensure_initialized(&configured_as("old-config"), None).await.unwrap();
        assert!(adapter.deferred_config_warning_key.borrow().is_none());
    });
}

#[test]
fn no_new_task_starts_while_a_goal_holds_wider_permissions() {
    run(async {
        let adapter = busy_with_a_goal(ApprovalMode::Bypass);
        let error = adapter.ensure_initialized(&configured_as("new-config"), None).await.unwrap_err();
        assert!(error.message().starts_with("Codex approval mode changed while busy"), "{}", error.message());
        assert_eq!(adapter.current_approval_mode.get(), ApprovalMode::Bypass);
    });
}

#[test]
fn a_missing_turn_result_is_not_replaced_by_that_of_another_turn() {
    run(async {
        let peer = Peer::default();
        peer.answers("thread/read", json!({ "thread": { "turns": [{ "id": "other-turn", "items": [{ "type": "agentMessage", "text": "OTHER TURN" }] }] } }));
        let adapter = adapter(&peer);
        let turn = send(&adapter, "thread-1", says("hello"));
        peer.asked("turn/start", 1).await;
        settle().await;
        peer.notifies("turn/completed", json!({ "threadId": "thread-1", "turn": { "id": "turn-1", "status": "completed", "items": [], "error": null } }));
        let error = turn.await.unwrap_err();
        assert!(error.message().contains("Codex turn result unavailable"), "{}", error.message());
        assert!(!error.message().contains("OTHER TURN"));

        // The same answer does hold the result of the turn it names.
        peer.answers("thread/read", json!({ "thread": { "turns": [{ "id": "turn-2", "items": [{ "type": "agentMessage", "text": "THIS TURN" }] }] } }));
        let turn = send(&adapter, "thread-1", says("again"));
        peer.asked("turn/start", 2).await;
        settle().await;
        peer.notifies("turn/completed", json!({ "threadId": "thread-1", "turn": { "id": "turn-2", "status": "completed", "items": [], "error": null } }));
        assert_eq!(turn.await.unwrap(), "THIS TURN");
    });
}

#[test]
fn the_end_of_the_adapter_leaves_nothing_of_the_old_output() {
    run(async {
        let adapter = adapter(&Peer::default());
        adapter.handle_stdout("{\"partial\":true");
        *adapter.stderr_tail.borrow_mut() = "trustd noise".to_owned();
        *adapter.stdout_diagnostic_tail.borrow_mut() = "non-json".to_owned();
        assert!(adapter.stdout_lines.borrow().pending_length() > 0);
        adapter.shut_down(None, None).await.unwrap();
        assert_eq!(adapter.stdout_lines.borrow().pending_length(), 0);
        assert_eq!((adapter.stderr_tail.take(), adapter.stdout_diagnostic_tail.take()), Default::default());
    });
}

/// Bots follow the same configuration directory as the user's main CLI.
#[test]
fn codex_home_is_the_one_of_this_process_unless_the_bot_has_its_own() {
    let own = std::env::var("CODEX_HOME").ok();
    assert_eq!(default_child_env(None).get("CODEX_HOME"), own.as_deref());
    assert_eq!(default_child_env(Some("")).get("CODEX_HOME"), own.as_deref());
    assert_eq!(default_child_env(Some("/srv/engine-home")).get("CODEX_HOME"), Some("/srv/engine-home"));
    assert_eq!(default_child_env(None).get("TELEGRAM_BOT_TOKEN"), None);
}

/// A turn that streams for long costs the same per event at its end as at its start.
#[test]
fn the_cost_of_an_event_does_not_grow_with_the_turn() {
    run(async {
        let peer = Peer::default();
        let adapter = adapter(&peer);
        let length = Rc::new(Cell::new(0));
        let seen = length.clone();
        let input = UserMessageInput { on_progress: Some(Rc::new(move |text: &str| seen.set(text.len()))), ..says("hello") };
        let turn = send(&adapter, "thread-1", input);
        peer.asked("turn/start", 1).await;
        settle().await;
        let delta = "word ".repeat(8);
        let line = format!(
            "{}\n",
            json!({ "method": "item/agentMessage/delta", "params": { "threadId": "thread-1", "turnId": "turn-1", "itemId": "message", "delta": delta } })
        );
        let stream = |events: usize| {
            let started = std::time::Instant::now();
            (0..events).for_each(|_| adapter.handle_stdout(&line));
            started.elapsed()
        };
        let first = stream(2_000);
        stream(26_000);
        let last = stream(2_000);
        assert_eq!(length.get(), 30_000 * delta.len());
        // Fifteen times the text; a copy per event would show as about that much more time.
        assert!(last < first * 5 + std::time::Duration::from_millis(20), "{first:?}, then {last:?}");
        drop(adapter.shut_down(None, None));
        assert!(turn.await.is_err());
    });
}

/// The end of a read is only told once another may begin: a second refresh
/// right after it must not be refused as one too many.
#[test]
fn a_quota_read_can_follow_another_at_once() {
    run(async {
        let peer = Peer::default();
        let routing = json!({ "chatgptAccountId": "fixture-account", "backendOrigin": "https://chatgpt.com", "accountRoutingOverride": "NO_CONSTRAINT" });
        let account = json!({ "type": "chatgpt", "email": "fixture@example.invalid", "planType": "pro" });
        peer.answers("account/read", json!({ "account": account, "requiresOpenaiAuth": true, "userId": "fixture-user", "workspaceRouting": routing }));
        peer.answers("account/rateLimits/read", json!({ "accountId": "fixture-account", "rateLimits": { "primary": { "usedPercent": 25 } } }));
        let home = Config::new("{}");
        std::fs::write(home.0.join("auth.json"), r#"{"tokens":{"access_token":"synthetic-fixture","account_id":"fixture-account"}}"#).unwrap();
        let env = [("HOME", &home.0), ("CODEX_HOME", &home.0)].map(|(name, path)| (name, path.to_str().unwrap().to_owned())).into_iter().collect();
        let adapter = adapter_with(&peer, CodexAppServerOptions { child_env: Some(env), ..Default::default() });
        for reads in 1..=3 {
            let read = adapter.get_account_quota(tb_engine_api::QuotaOptions { refresh: true, ..Default::default() }).await.unwrap();
            assert_eq!(read.snapshot["state"], "ready", "read {reads}: {}", read.snapshot);
            assert_eq!(peer.starts(), reads);
            assert!(peer.all_ended());
        }
    });
}
