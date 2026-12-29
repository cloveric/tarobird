//! What the recordings cannot show, because the original tests reach into the
//! adapter for it.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::errors::{CODEX_THREAD_ARCHIVED, CODEX_THREAD_MISSING};
use tb_engine_api::{ApprovalDecision, EngineAdapter, EngineStreamEvent, SetGoal, UserMessageInput, WatchGoal};
use tb_engine_kit::child::fake::FakeChild;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, json};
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

/// The words of codex-cli 0.180.0, the same for a deleted history and for a
/// thread that never received anything.
const GONE: &str = "no rollout found for thread id thread-1";

/// One turn that Codex answers at once. The threads its events named.
fn turn(peer: &Peer, adapter: &CodexAppServerAdapter, session_id: &str, input: UserMessageInput) -> (Promise<String>, Seen) {
    let named = Seen::default();
    let (seen, before) = (named.clone(), peer.requests("turn/start").len());
    let sink = move |event| {
        if let EngineStreamEvent::Session { session_id } = event {
            seen.borrow_mut().extend(session_id);
        }
        Promise::resolved(())
    };
    let sent = send(adapter, session_id, UserMessageInput { on_engine_event: Some(Rc::new(sink)), ..input });
    let peer = peer.clone();
    tb_js::spawn(async move {
        peer.asked("turn/start", before + 1).await;
        settle().await;
        let thread = peer.requests("turn/start")[before]["params"]["threadId"].clone();
        let done = json!({ "id": format!("turn-{}", before + 1), "status": "completed", "items": [], "error": null });
        let said = json!({ "type": "agentMessage", "id": "item", "text": "done" });
        peer.notifies("item/completed", json!({ "threadId": thread, "turnId": done["id"], "item": said }));
        peer.notifies("turn/completed", json!({ "threadId": thread, "turn": done }));
    });
    (sent, named)
}

#[test]
fn a_chat_whose_history_is_gone_runs_nothing_and_gets_no_other_thread() {
    run(async {
        let peer = Peer::default();
        let adapter = adapter(&peer);
        peer.refuses("thread/resume", GONE);
        let committed = Rc::new(Cell::new(0));
        let count = committed.clone();
        let input = UserMessageInput { on_engine_input_committed: Some(Rc::new(move || count.set(count.get() + 1))), ..says("second") };
        // The message, and what was queued behind it.
        for input in [input, says("queued")] {
            let (sent, named) = turn(&peer, &adapter, "thread-1", input);
            let error = sent.await.unwrap_err();
            assert!(error.is(CODEX_THREAD_MISSING), "{}", error.message());
            assert_eq!(error.get_str("threadId").as_deref(), Some("thread-1"));
            assert!(named.borrow().is_empty());
        }
        for started in [adapter.set_thread_goal("thread-1", goal()).await, watched(&adapter).await] {
            assert!(started.unwrap_err().is(CODEX_THREAD_MISSING));
        }
        assert_eq!(committed.get(), 0);
        for method in ["thread/start", "turn/start", "thread/goal/set"] {
            assert!(peer.requests(method).is_empty(), "{method}");
        }
        // The original context goes on once its history is back.
        peer.accepts("thread/resume");
        assert_eq!(turn(&peer, &adapter, "thread-1", says("second")).0.await.unwrap(), "done");
        assert_eq!(peer.requests("turn/start")[0]["params"]["threadId"], "thread-1");
    });
}

fn goal() -> SetGoal {
    SetGoal { objective: "New goal".into(), token_budget: None, workspace_override: None }
}

async fn watched(adapter: &CodexAppServerAdapter) -> tb_js::Res<tb_engine_api::ThreadGoalResponse> {
    adapter
        .watch_thread_goal(
            "thread-1",
            WatchGoal {
                source_message_id: None,
                is_current_session: None,
                mode: None,
                objective: "New goal".into(),
                token_budget: None,
                workspace_override: None,
                on_engine_event: None,
                on_approval_request: None,
                abort_signal: None,
            },
        )
        .await
}

#[test]
fn an_archived_history_is_told_apart_from_a_missing_one() {
    run(async {
        let peer = Peer::default();
        let adapter = adapter(&peer);
        peer.refuses("thread/resume", "session thread-1 is archived. Run `codex unarchive thread-1` to unarchive it first.");
        let error = turn(&peer, &adapter, "thread-1", says("second")).0.await.unwrap_err();
        assert!(error.is(CODEX_THREAD_ARCHIVED) && !error.is(CODEX_THREAD_MISSING), "{}", error.message());
        assert_eq!(error.get_str("threadId").as_deref(), Some("thread-1"));
        assert!(peer.requests("thread/start").is_empty());
        peer.accepts("thread/resume");
        assert_eq!(turn(&peer, &adapter, "thread-1", says("second")).0.await.unwrap(), "done");
    });
}

/// Codex keeps no history of a thread before its first input, so a chat bound to
/// one that a later process cannot find would be stuck.
#[test]
fn a_new_thread_is_named_only_with_its_first_input() {
    run(async {
        let peer = Peer::default();
        let adapter = adapter(&peer);
        let (asked, started) = (Rc::new(Cell::new(0)), peer.clone());
        // The thread starts; then the host begins to drain, just before the input is sent.
        let draining = move || {
            asked.set(asked.get() + usize::from(!started.requests("thread/start").is_empty()));
            if asked.get() == 2 { Err(deferred_receipt()) } else { Ok(()) }
        };
        let input = UserMessageInput { assert_before_input_commit: Some(Rc::new(draining)), ..says("first") };
        let (sent, named) = turn(&peer, &adapter, "telegram-1", input);
        assert_eq!(sent.await.unwrap_err().name(), "ReceiptDeferredError");
        assert!(named.borrow().is_empty() && peer.requests("turn/start").is_empty());
        assert_eq!(peer.requests("thread/start").len(), 1);

        // Named before the turn runs, so that a stop during it keeps the thread.
        peer.holds("turn/start");
        let (sent, named) = turn(&peer, &adapter, "telegram-1", says("first"));
        peer.asked("turn/start", 1).await;
        assert_eq!(*named.borrow(), ["thread-1"]);
        peer.release();
        assert_eq!(sent.await.unwrap(), "done");
        assert_eq!(*named.borrow(), ["thread-1"]);
    });
}

/// Only a thread that has received nothing may be replaced: nothing is lost with it.
#[test]
fn an_unused_thread_is_replaced_after_a_restart_and_a_used_one_never() {
    run(async {
        let peer = Peer::default();
        let adapter = adapter(&peer);
        let stop = AbortController::new();
        let (signal, stopping) = (stop.signal(), stop.clone());
        let input = UserMessageInput { abort_signal: Some(signal), on_engine_input_committed: Some(Rc::new(move || stopping.abort())), ..says("first") };
        assert!(turn(&peer, &adapter, "telegram-1", input).0.await.is_err());
        assert_eq!((peer.requests("thread/start").len(), peer.requests("turn/start").len()), (1, 0));

        drop(adapter.destroy().await);
        peer.refuses("thread/resume", GONE);
        peer.answers("thread/start", json!({ "thread": { "id": "thread-2" } }));
        let (sent, named) = turn(&peer, &adapter, "thread-1", says("second"));
        assert_eq!(sent.await.unwrap(), "done");
        assert_eq!(*named.borrow(), ["thread-2"]);
        assert_eq!(peer.requests("thread/start").len(), 2);

        // The replacement has received something, so it is not replaceable any more.
        drop(adapter.destroy().await);
        let error = turn(&peer, &adapter, "thread-2", says("third")).0.await.unwrap_err();
        assert!(error.is(CODEX_THREAD_MISSING), "{}", error.message());
        assert_eq!(peer.requests("thread/start").len(), 2);
    });
}

#[test]
fn terminal_cleanup_continues_past_an_error_and_skips_other_turns() {
    run(async {
        let peer = Peer::default();
        let adapter = adapter(&peer);
        let turn = send(&adapter, "thread-1", says("run"));
        peer.asked("turn/start", 1).await;
        settle().await;
        for (id, owner) in [("a", "turn-1"), ("b", "other"), ("c", "turn-1")] {
            adapter.track_live_command("item/started", "thread-1", owner, Some(&json!({"type":"commandExecution", "id":id})));
        }
        let terminate = "thread/backgroundTerminals/terminate";
        peer.answers(
            "thread/backgroundTerminals/list",
            json!({"data":[
                {"itemId":"a","processId":"1"}, {"itemId":"b","processId":"2"}, {"itemId":"c","processId":"3"}
            ]}),
        );
        peer.refuses(terminate, "already exited");
        adapter.interrupt_turn("thread-1", Some("turn-1"));
        peer.asked(terminate, 2).await;
        settle().await;
        let ids: Vec<_> = peer.requests(terminate).iter().map(|request| request["params"]["processId"].clone()).collect();
        assert_eq!(ids, ["1", "3"]);
        adapter.destroy().await.unwrap();
        assert!(turn.await.is_err());
    });
}

fn speed(tier: tb_engine_api::SpeedTier) -> tb_engine_api::SetSpeed {
    tb_engine_api::SetSpeed { tier, conversation_key: None, cancel: None, expected_model: None }
}

#[test]
fn live_speed_reaches_goals_and_foreground_turns_without_interrupt_or_repricing() {
    use tb_engine_api::SpeedTier::{Default, Priority};
    run(async {
        let peer = Peer::default();
        peer.answers("thread/resume", json!({"thread":{"id":"chat"}, "model":"test", "modelProvider":"openai", "serviceTier":"priority"}));
        let engine = adapter(&peer);
        let turn = send(&engine, "chat", says("work"));
        peer.asked("turn/start", 1).await;
        peer.answers("thread/resume", json!({"thread":{"id":"goal"}, "serviceTier":"priority"}));
        engine.ensure_thread_loaded("goal", "/srv/fixture", false).await.unwrap();
        engine.pretend_goal("goal");
        peer.answers("thread/resume", json!({"thread":{"id":"idle"}, "serviceTier":"priority"}));
        engine.ensure_thread_loaded("idle", "/srv/fixture", false).await.unwrap();
        let state = engine.set_speed_state(Some("chat"), speed(Default)).await.unwrap().unwrap();
        assert_eq!((state.configured, state.effective, state.reason_code), (Some(Default), Some(Default), None));
        assert_eq!(engine.speed_state(Some("goal")).unwrap().effective, Some(Default));
        assert_eq!(engine.pending_turns.borrow()["chat"].pricing.tier.as_deref(), Some("priority"));
        assert_eq!(engine.turn_pricing("chat", None).tier.as_deref(), Some("default"));
        let mut params = peer.requests("thread/settings/update");
        params.sort_by_key(|m| m["params"]["threadId"].to_string());
        assert_eq!(params.len(), 2);
        for (request, id) in params.iter().zip(["chat", "goal"]) {
            assert_eq!(request["params"], json!({"threadId":id,"serviceTier":"default"}));
        }
        assert_eq!(engine.speed_state(Some("idle")).unwrap().reason_code.as_deref(), Some("worker_deferred"));
        engine.ensure_thread_loaded("idle", "/srv/fixture", false).await.unwrap();
        assert_eq!(engine.speed_state(Some("idle")).unwrap().effective, Some(Default));
        assert_eq!(peer.requests("thread/settings/update").len(), 3);
        engine.set_speed_state(None, speed(Priority)).await.unwrap().unwrap();
        assert_eq!(engine.speed_state(Some("goal")).unwrap().effective, Some(Priority));
        peer.notifies("thread/settings/updated", json!({"threadId":"chat","threadSettings":{"serviceTier":"default"}}));
        settle().await;
        assert_eq!(engine.speed_state(Some("chat")).unwrap().effective, Some(Priority));
        assert_eq!(peer.starts(), 1);
        assert_eq!(peer.kills(), 0);
        assert_eq!(peer.requests("turn/start").len(), 1);
        assert!(peer.requests("turn/interrupt").is_empty());
        assert!(!turn.is_settled());
        drop(engine.shut_down(None, None));
        assert!(turn.await.is_err());
    });
}

#[test]
fn live_speed_on_old_cli_preserves_the_turn_and_marks_a_deferred_change() {
    use tb_engine_api::SpeedTier::{Default, Priority};
    run(async {
        let peer = Peer::default();
        peer.refuses("thread/settings/update", "Method not found");
        peer.answers("thread/resume", json!({"thread":{"id":"one"},"serviceTier":"priority"}));
        let engine = adapter(&peer);
        let turn = send(&engine, "one", says("work"));
        peer.asked("turn/start", 1).await;
        let result = engine.set_speed_state(Some("one"), speed(Default)).await.unwrap().unwrap();
        assert_eq!((result.effective, result.reason_code.as_deref()), (Some(Priority), Some("worker_deferred")));
        peer.holds("thread/settings/update");
        engine.set_speed_state(Some("one"), speed(Default)).await.unwrap().unwrap();
        assert_eq!(peer.requests("thread/settings/update").len(), 2);
        assert_eq!(peer.kills(), 0);
        peer.notifies("thread/settings/updated", json!({"threadId":"one","threadSettings":{"serviceTier":null}}));
        settle().await;
        assert_eq!(engine.speed_state(Some("one")).unwrap().effective, Some(Default));
        assert_eq!(peer.requests("turn/start").len(), 1);
        assert!(!turn.is_settled());
        drop(engine.shut_down(None, None));
        assert!(turn.await.is_err());
    });
}

#[test]
fn speed_changed_while_resuming_is_applied_before_the_first_turn() {
    use tb_engine_api::SpeedTier::Default;
    run(async {
        let peer = Peer::default();
        peer.holds("thread/resume");
        peer.answers("thread/resume", json!({"thread":{"id":"one"},"serviceTier":"priority"}));
        let engine = adapter(&peer);
        let turn = send(&engine, "one", says("work"));
        peer.asked("thread/resume", 1).await;
        engine.set_speed_state(None, speed(Default)).await.unwrap().unwrap();
        peer.release();
        peer.asked("turn/start", 1).await;
        assert_eq!(peer.requests("thread/settings/update").len(), 1);
        assert_eq!(engine.pending_turns.borrow()["one"].pricing.tier.as_deref(), Some("default"));
        drop(engine.shut_down(None, None));
        assert!(turn.await.is_err());
    });
}

#[test]
fn resuming_after_follow_preserves_a_non_standard_cli_default() {
    run(async {
        let peer = Peer::default();
        let config = Config::new(r#"{"engine":"codex"}"#);
        std::fs::write(config.0.join("config.toml"), r#"service_tier = "priority""#).unwrap();
        let mut env = tb_engine_kit::Env::default();
        env.set("CODEX_HOME", config.0.to_string_lossy().to_string());
        let engine = adapter_with(&peer, CodexAppServerOptions { child_env: Some(env), ..config.options() });
        engine
            .thread_observed_speed
            .borrow_mut()
            .insert("one".into(), super::ThreadSpeed { model: None, service_tier: tb_engine_api::SpeedTier::Priority, requested: None });
        let turn = send(&engine, "one", says("again"));
        peer.asked("turn/start", 1).await;
        assert_eq!(peer.requests("thread/resume")[0]["params"]["serviceTier"], "priority");
        drop(engine.shut_down(None, None));
        assert!(turn.await.is_err());
    });
}

#[test]
fn only_the_confirmed_active_goal_round_can_dispatch() {
    use tb_engine_api::SteerInput;
    run(async {
        let peer = Peer::default();
        let engine = adapter(&peer);
        turn(&peer, &engine, "goal", says("hello")).0.await.unwrap();
        let setup = tb_js::Deferred::new();
        let watcher = Rc::new(super::turn::GoalWatcher::new(Some("msg_goal".into()), None, None, None, setup.promise()));
        engine.goal_watchers.borrow_mut().insert("goal".into(), watcher.clone());
        let ready = || engine.goal_dispatch_ready("goal", "msg_goal");
        watcher.active_turn_id.replace(Some("round".into()));
        let state = |status: &str| super::readers::read_thread_goal(Some(&json!({"threadId":"goal","objective":"check","status":status})));
        watcher.latest_goal.replace(state("active"));
        assert!(!ready());
        setup.resolve(());
        assert!(ready() && !engine.goal_dispatch_ready("goal", "msg_other"));
        let input = SteerInput { media: Vec::new(), text: "continue".into(), throw_on_error: true, on_outcome: None, native_input: None };
        assert!(engine.steer_goal_turn("goal", input).await.unwrap());
        let params = &peer.requests("turn/steer")[0]["params"];
        assert_eq!(params["input"], json!([{ "type": "text", "text": "continue" }]));
        assert!(params["additionalContext"]["tarocub.app"]["value"].as_str().unwrap().contains("--context-message msg_goal"));
        watcher.refresh_pending.set(true);
        assert!(!ready());
        watcher.refresh_pending.set(false);
        watcher.refresh_in_flight.set(true);
        assert!(!ready());
        watcher.refresh_in_flight.set(false);
        watcher.active_turn_id.take();
        assert!(!ready());
        watcher.active_turn_id.replace(Some("next".into()));
        assert!(ready());
        for status in ["paused", "complete", "budgetLimited"] {
            watcher.latest_goal.replace(state(status));
            assert!(!ready());
        }
        watcher.latest_goal.replace(state("active"));
        watcher.stopping.set(true);
        assert!(!ready());
    });
}

#[test]
fn a_steer_for_the_goal_names_the_goals_own_turn() {
    use tb_engine_api::SteerInput;
    run(async {
        let steer = |text: &str| SteerInput { media: Vec::new(), text: text.into(), throw_on_error: true, on_outcome: None, native_input: None };
        let peer = Peer::default();
        let engine = adapter(&peer);
        turn(&peer, &engine, "goal", says("hello")).0.await.unwrap();
        engine.pretend_goal("goal");
        let round = |event: &str, id: &str| peer.notifies(&format!("turn/{event}"), json!({ "threadId": "goal", "turn": { "id": id, "status": "completed" } }));
        assert!(!engine.supports_goal_steering("goal") && !engine.steer_goal_turn("goal", steer("too early")).await.unwrap());
        round("started", "round-1");
        settle().await;
        // The goal's turn is not that of a message.
        assert!(engine.supports_goal_steering("goal") && engine.supports_session_steering("goal") == Some(false));
        assert!(!engine.steer_active_turn("goal", steer("for a message")).await.unwrap());
        assert!(engine.steer_goal_turn("goal", steer("new direction")).await.unwrap());
        round("completed", "round-1");
        settle().await;
        assert!(!engine.supports_goal_steering("goal") && !engine.steer_goal_turn("goal", steer("in between")).await.unwrap());
        round("started", "round-2");
        settle().await;
        assert!(engine.steer_goal_turn("goal", steer("once more")).await.unwrap());
        let sent: Vec<_> = peer.requests("turn/steer").iter().map(|request| request["params"].clone()).collect();
        assert_eq!(
            sent,
            [("round-1", "new direction"), ("round-2", "once more")]
                .map(|(turn, text)| { json!({ "threadId": "goal", "expectedTurnId": turn, "input": [{ "type": "text", "text": text }] }) })
        );
        engine.goal_watcher("goal").unwrap().stopping.set(true);
        assert!(!engine.supports_goal_steering("goal") && !engine.steer_goal_turn("goal", steer("stopped")).await.unwrap());
        assert_eq!(peer.requests("turn/steer").len(), 2);
    });
}
