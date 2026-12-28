//! Cases that need the engine's side of the wire in the test's own hands.
use tb_engine_api::errors::TURN_CANCELLED;
use tb_engine_kit::child::fake::FakeChild;
use tb_js::AbortController;

use super::*;
use crate::testing::{expect, run, run_paused, until};

/// An OpenCode process played by the test. `on_request` answers a request
/// itself and returns true, or leaves it to the defaults.
#[derive(Clone)]
struct Child {
    fake: FakeChild,
    requests: Rc<RefCell<Vec<Value>>>,
}

type OnRequest = Rc<dyn Fn(&Child, &Value) -> bool>;

impl Child {
    fn new(pid: u32, on_request: OnRequest) -> Self {
        let child = Self { fake: FakeChild::new(pid), requests: Rc::default() };
        let (own, input) = (child.clone(), RefCell::new(String::new()));
        child.fake.stdin().on_data(move |chunk| {
            input.borrow_mut().push_str(std::str::from_utf8(chunk).unwrap());
            loop {
                let line = {
                    let mut input = input.borrow_mut();
                    let Some(end) = input.find('\n') else { break };
                    let rest = input.split_off(end + 1);
                    std::mem::replace(&mut *input, rest)
                };
                let request = tb_js::json::parse(&line).unwrap();
                own.requests.borrow_mut().push(request.clone());
                if !on_request(&own, &request) {
                    own.answer(&request);
                }
            }
        });
        child
    }

    fn answer(&self, request: &Value) {
        let result = match request.str_prop("method").unwrap() {
            "initialize" => json!({
                "protocolVersion": 1,
                "agentCapabilities": { "sessionCapabilities": { "close": {}, "resume": {}, "fork": {}, "delete": {} } },
                "_meta": { "steering": { "supported": true } },
            }),
            "session/new" => json!({ "sessionId": "ses_wire_main" }),
            "session/fork" => json!({ "sessionId": "ses_wire_side" }),
            "session/prompt" => {
                self.say("Wire reply.");
                json!({ "stopReason": "end_turn" })
            }
            _ => json!({}),
        };
        self.reply(request, result);
    }

    fn send(&self, message: Value) {
        if !self.fake.child.has_exited() {
            drop(self.fake.stdout().write(format!("{}\n", tb_js::json::stringify(&message))));
        }
    }
    fn reply(&self, request: &Value, result: Value) {
        if let Some(id) = request.get("id") {
            self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
        }
    }
    fn update(&self, update: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "ses_wire_main", "update": update } }));
    }
    fn say(&self, text: &str) {
        self.update(json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } }));
    }
    fn methods(&self) -> Vec<String> {
        self.requests.borrow().iter().map(|request| request.str_prop("method").unwrap().to_owned()).collect()
    }
    fn asked(&self, method: &str) -> bool {
        self.methods().iter().any(|asked| asked == method)
    }
}

struct Wire {
    _dir: TempDir,
    adapter: OpenCodeAcpAdapter,
    children: Rc<RefCell<Vec<Child>>>,
    killed: Rc<RefCell<Vec<Option<u32>>>>,
}

impl Wire {
    fn new(on_request: impl Fn(&Child, &Value) -> bool + 'static) -> Self {
        Self::with(on_request, OpenCodeAcpAdapterOptions::default(), 1)
    }

    /// The process ends with the `kills`-th signal.
    fn with(on_request: impl Fn(&Child, &Value) -> bool + 'static, options: OpenCodeAcpAdapterOptions, kills: usize) -> Self {
        let dir = TempDir::new("wire");
        let (children, killed) = (Rc::new(RefCell::new(Vec::<Child>::new())), Rc::new(RefCell::new(Vec::new())));
        let on_request: OnRequest = Rc::new(on_request);
        let (spawned, stopping, stopped) = (children.clone(), children.clone(), killed.clone());
        let adapter = OpenCodeAcpAdapter::new(
            "fake-opencode",
            OpenCodeAcpAdapterOptions {
                workspace_path: dir.text(),
                mcp_servers: Some(Vec::new()),
                idle_sweep_interval_ms: Some(0),
                close_timeout_ms: Some(100),
                initialize_timeout_ms: Some(600),
                cancel_grace_ms: Some(75),
                spawn_fn: Some(Rc::new(move |_, _, _| {
                    let child = Child::new(900 + spawned.borrow().len() as u32, on_request.clone());
                    spawned.borrow_mut().push(child.clone());
                    Ok(child.fake.child)
                })),
                kill_process_tree_fn: Some(Rc::new(move |pid, _| {
                    stopped.borrow_mut().push(pid);
                    if stopped.borrow().iter().filter(|other| **other == pid).count() >= kills {
                        let child = stopping.borrow().iter().find(|child| child.fake.child.pid() == pid).cloned();
                        if let Some(child) = child {
                            child.fake.exit(Some(0), None);
                        }
                    }
                    Promise::resolved(())
                })),
                ..options
            },
        );
        Self { _dir: dir, adapter, children, killed }
    }

    fn child(&self, index: usize) -> Child {
        self.children.borrow()[index].clone()
    }
    fn asked(&self, method: &str) -> bool {
        self.children.borrow().first().is_some_and(|child| child.asked(method))
    }
}

fn is(request: &Value, method: &str) -> bool {
    request.str_prop("method") == Some(method)
}

#[test]
fn ignores_a_late_retired_tool_call_without_suppressing_the_next_wake() {
    run(async {
        let retired = |title: &str| json!({ "sessionUpdate": "tool_call", "toolCallId": "retired", "title": title, "status": "in_progress" });
        let wire = Wire::with(
            move |child, request| {
                if is(request, "session/prompt") {
                    child.update(retired("Read"));
                    child.say("First reply.");
                    child.reply(request, json!({ "stopReason": "end_turn" }));
                }
                is(request, "session/prompt")
            },
            OpenCodeAcpAdapterOptions { wake_quiet_ms: Some(20), ..Default::default() },
            1,
        );
        let events = Events::default();
        assert_eq!(ask(&wire.adapter, "tarobot-wire", events.message("first")).await, "First reply.");
        wire.child(0).update(retired("Late read"));
        wire.child(0).say("Real wake.");
        until("the wake", || !events.of("task_notification").is_empty()).await;
        expect(events.of("task_notification"), json!([{ "text": "Real wake." }]));
        assert!(!wire.adapter.has_pending_native_work());
        wire.adapter.destroy().await.unwrap();
    });
}

#[test]
fn signals_the_captured_process_again_when_its_exit_was_not_confirmed() {
    run_paused(async {
        let wire = Wire::with(|_, _| false, OpenCodeAcpAdapterOptions::default(), 2);
        let id = wire.adapter.send_user_message("tarobot-wire", message("seed")).await.unwrap().session_id.unwrap();
        let first = wire.adapter.restart_session(&id, RestartOptions::default()).await.unwrap();
        assert_eq!(first, RestartOutcome::ExitUnconfirmed);
        assert_eq!(*wire.killed.borrow(), [Some(900)]);
        assert!(wire.adapter.session_restart_pending(&id).is_some());
        let retry = wire.adapter.restart_session(&id, RestartOptions::default()).await.unwrap();
        assert_eq!(retry, RestartOutcome::Closed);
        assert_eq!(*wire.killed.borrow(), [Some(900), Some(900)]);
        assert_eq!(wire.children.borrow().len(), 1);
        wire.adapter.destroy().await.unwrap();
    });
}

#[test]
fn isolates_the_next_message_from_a_cancelled_cold_startup() {
    run(async {
        let wire = Wire::new(|child, request| child.fake.child.pid() == Some(900) && is(request, "initialize"));
        let stop = Rc::new(AbortController::new());
        let first = begin(&wire.adapter, "tarobot-wire", UserMessageInput { abort_signal: Some(stop.signal()), ..message("cancelled") });
        until("the first process", || wire.asked("initialize")).await;
        let next = begin(&wire.adapter, "tarobot-wire", UserMessageInput { on_turn_config_captured: Some(Rc::new(move || stop.abort())), ..message("next") });
        assert!(first.await.unwrap_err().is(TURN_CANCELLED));
        assert_eq!(next.await.unwrap().text, "Wire reply.");
        assert_eq!(wire.children.borrow().len(), 2);
        assert_eq!(wire.child(0).methods(), ["initialize"]);
        assert_eq!(wire.child(1).methods().iter().filter(|method| *method == "session/prompt").count(), 1);
        wire.adapter.destroy().await.unwrap();
    });
}

#[test]
fn preserves_the_details_of_acp_errors() {
    run(async {
        for method in ["initialize", "session/prompt", "_session/steering"] {
            let wire = Wire::new(move |child, request| {
                if is(request, method) {
                    let error = json!({ "code": -32603, "message": "Internal error", "data": { "details": "OpenCode rate limit exceeded" } });
                    child.send(json!({ "jsonrpc": "2.0", "id": request.get("id"), "error": error }));
                    return true;
                }
                method == "_session/steering" && is(request, "session/prompt")
            });
            let result = begin(&wire.adapter, "tarobot-wire", message("test error"));
            let error = if method == "_session/steering" {
                until("the prompt", || wire.asked("session/prompt")).await;
                let input = SteerInput { media: Vec::new(), text: "steer".to_owned(), throw_on_error: true, on_outcome: None, native_input: None };
                wire.adapter.steer_active_turn("ses_wire_main", input).await.unwrap_err()
            } else {
                result.await.unwrap_err()
            };
            assert_eq!(error.message(), "Internal error: OpenCode rate limit exceeded", "{method}");
            wire.adapter.destroy().await.unwrap();
        }
    });
}

#[test]
fn cancels_at_input_commit_without_a_prompt_or_a_stop_of_the_idle_process() {
    run(async {
        let wire = Wire::new(|_, _| false);
        say(&wire.adapter, "tarobot-wire", "seed").await;
        let before = wire.child(0).methods().len();
        let stop = Rc::new(AbortController::new());
        let error = refusal(
            &wire.adapter,
            "ses_wire_main",
            UserMessageInput {
                abort_signal: Some(stop.signal()),
                assert_before_input_commit: Some(Rc::new(move || {
                    stop.abort();
                    Ok(())
                })),
                ..message("cancelled")
            },
        )
        .await;
        assert!(error.is(TURN_CANCELLED), "{}", error.message());
        assert_eq!(wire.child(0).methods().len(), before);
        assert!(wire.killed.borrow().is_empty());
        assert_eq!(say(&wire.adapter, "ses_wire_main", "next").await, "Wire reply.");
        assert_eq!(wire.children.borrow().len(), 1);
        wire.adapter.destroy().await.unwrap();
    });
}

#[test]
fn settles_the_start_of_a_side_session_on_abort() {
    run(async {
        let wire = Wire::new(|_, request| is(request, "initialize"));
        let stop = AbortController::new();
        let opening = Promise::start(wire.adapter.clone().open_side(OpenSideInput {
            source_session_id: "ses_wire_main".to_owned(),
            abort_signal: Some(stop.signal()),
            ..Default::default()
        }));
        until("the process", || wire.asked("initialize")).await;
        stop.abort();
        assert_eq!(opening.await.err().unwrap().message(), "Task was stopped by user");
        assert_eq!(*wire.killed.borrow(), [Some(900)]);
        assert!(!wire.child(0).asked("session/prompt"));
        wire.adapter.destroy().await.unwrap();
    });
}

/// The engine closes its input: the write fails later, as `EPIPE`.
#[test]
fn reports_a_closed_input_of_the_engine() {
    run(async {
        let broken: SpawnFn = Rc::new(|_, _, _| {
            let fake = FakeChild::new(999_999);
            let child = fake.child.clone();
            fake.stdin().on_data(move |_| child.stdin().destroy_with(JsError::new("write EPIPE").with_code("EPIPE")));
            // The test's end of the pipes has to stay open.
            let _ = Rc::into_raw(Rc::new(fake.clone()));
            Ok(fake.child)
        });
        let wire = Wire::with(|_, _| false, OpenCodeAcpAdapterOptions::default(), 1);
        let adapter = OpenCodeAcpAdapter::new(
            "fake-opencode",
            OpenCodeAcpAdapterOptions {
                workspace_path: wire._dir.text(),
                mcp_servers: Some(Vec::new()),
                spawn_fn: Some(broken),
                kill_process_tree_fn: Some(Rc::new(|_, _| Promise::resolved(()))),
                close_timeout_ms: Some(50),
                ..Default::default()
            },
        );
        assert_eq!(refusal(&adapter, "tarobot-1-epipe", message("hi")).await.message(), "write EPIPE");
        let error = adapter.list_external_sessions(None, None).await.unwrap_err();
        assert_eq!(error.message(), "write EPIPE");
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn reports_an_unexpected_exit_with_the_error_output() {
    run(async {
        let wire = Wire::new(|child, request| {
            if is(request, "session/prompt") {
                drop(child.fake.stderr().write("fatal: provider missing\n"));
                let fake = child.fake.clone();
                tb_js::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    fake.exit(Some(3), None);
                });
            }
            is(request, "session/prompt")
        });
        let error = refusal(&wire.adapter, "tarobot-wire", message("hi")).await;
        assert_eq!(error.message(), "OpenCode ACP exited unexpectedly (code=3, signal=null)\n\nOpenCode stderr:\nfatal: provider missing");
        assert!(wire.adapter.worker("ses_wire_main").is_none());
        // The next message starts another process, which resumes the session.
        let next = begin(&wire.adapter, "ses_wire_main", message("again"));
        until("the second process", || wire.children.borrow().get(1).is_some_and(|child| child.asked("session/resume"))).await;
        assert!(next.await.is_err());
        wire.adapter.destroy().await.unwrap();
    });
}

/// Thousands of pieces of an answer: each costs the same, all arrive in order.
#[test]
fn streams_a_long_answer() {
    run(async {
        let wire = Wire::new(|child, request| {
            if is(request, "session/prompt") {
                for piece in 0..5_000 {
                    child.say(&format!("{piece},"));
                }
                child.reply(request, json!({ "stopReason": "end_turn" }));
            }
            is(request, "session/prompt")
        });
        let events = Events::default();
        let text = ask(&wire.adapter, "tarobot-wire", events.message("long")).await;
        let expected: String = (0..5_000).map(|piece| format!("{piece},")).collect();
        assert_eq!(text, expected);
        let pieces: String = events.of("assistant_text").iter().map(|event| event.str_prop("text").unwrap().to_owned()).collect();
        assert_eq!(pieces, expected);
        wire.adapter.destroy().await.unwrap();
    });
}

fn goal_event(id: &str, status: &str) -> Value {
    json!({"sessionUpdate":"session_info_update","_meta":{"opencode/goal":{"id":id,"objective":"ship it","status":status}}})
}

#[test]
fn live_goal_waits_beyond_ack_and_ignores_stale_or_child_completion() {
    use tb_engine_api::LiveGoalAction;
    run(async {
        let wire = Wire::new(|child, request| {
            if !is(request, "session/prompt") {
                return false;
            }
            child.reply(request, json!({"stopReason":"end_turn"}));
            true
        });
        let session = wire.adapter.create_session(1).await.unwrap();
        let slot = Rc::new(RefCell::new(None));
        let save = slot.clone();
        let input = UserMessageInput {
            on_live_goal: Some(Rc::new(move |objective, control| {
                assert_eq!(objective, "ship it");
                save.replace(Some(control));
            })),
            ..message("/goal \"ship  \nit\"")
        };
        let pending = begin(&wire.adapter, &session, input);
        until("goal prompt", || wire.asked("session/prompt")).await;
        let child = wire.child(0);
        crate::testing::sleep(25).await;
        assert!(!pending.is_settled());
        child.update(goal_event("current", "active"));
        until("goal start", || slot.borrow().is_some()).await;
        let control = slot.take().unwrap();
        child.update(goal_event("older", "complete"));
        child.send(json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ses_child","update":goal_event("current","complete")}}));
        child.say("After the command.");
        crate::testing::sleep(20).await;
        assert!(!pending.is_settled());
        assert!(control(LiveGoalAction::Status).unwrap().await.unwrap().contains("active"));
        child.update(goal_event("current", "complete"));
        assert_eq!(pending.await.unwrap().text, "After the command.");
        assert!(control(LiveGoalAction::Clear).is_none());
        wire.adapter.destroy().await.unwrap();
    });
}

#[test]
fn live_goal_stop_pauses_then_closes_the_autonomous_session() {
    run(async {
        let wire = Wire::new(|child, request| {
            if !is(request, "session/prompt") {
                return false;
            }
            let pause = request.pointer("/params/prompt/0/text").unwrap() == "/goal pause";
            child.update(goal_event("current", if pause { "paused" } else { "active" }));
            child.reply(request, json!({"stopReason":"end_turn"}));
            true
        });
        let session = wire.adapter.create_session(1).await.unwrap();
        let (stop, started) = (AbortController::new(), Rc::new(Cell::new(false)));
        let seen = started.clone();
        let input = UserMessageInput { on_live_goal: Some(Rc::new(move |_, _| seen.set(true))), abort_signal: Some(stop.signal()), ..message("/goal resume") };
        let pending = begin(&wire.adapter, &session, input);
        until("resume", || started.get()).await;
        stop.abort();
        assert!(pending.await.unwrap_err().is(TURN_CANCELLED));
        until("close after pause", || wire.asked("session/close")).await;
        let methods = wire.child(0).methods();
        assert!(methods.ends_with(&["session/prompt".into(), "session/prompt".into(), "session/close".into()]), "{methods:?}");
        wire.adapter.destroy().await.unwrap();
    });
}
