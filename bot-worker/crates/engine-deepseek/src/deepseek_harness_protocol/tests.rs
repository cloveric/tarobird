//! `tests/deepseek-harness-protocol.test.ts`, with a scripted harness on
//! loopback.
use std::time::Duration;

use super::*;
use crate::testing::harness::{FakeHarness, answer, refusal, snapshot, until};
use crate::testing::run;

const REMOTE: &str = "/api/remote.mux";

#[derive(Default)]
struct Seen {
    mux: RefCell<Vec<ServerRequest>>,
    host: RefCell<Vec<ServerRequest>>,
    malformed: RefCell<Vec<String>>,
    handler_errors: RefCell<Vec<String>>,
    disconnects: Cell<usize>,
    reconnects: RefCell<Vec<ReconnectReason>>,
}

fn options(seen: &Rc<Seen>) -> ProtocolOptions {
    let (malformed, handler) = (seen.clone(), seen.clone());
    ProtocolOptions {
        reconnect_initial_delay_ms: 1,
        reconnect_max_delay_ms: 1,
        on_malformed_frame: Some(Rc::new(move |error| malformed.malformed.borrow_mut().push(error.message().to_owned()))),
        on_handler_error: Some(Rc::new(move |error| handler.handler_errors.borrow_mut().push(error.message().to_owned()))),
        ..ProtocolOptions::default()
    }
}

fn handlers(seen: &Rc<Seen>) -> ProtocolHandlers {
    let (mux, host, lost, again) = (seen.clone(), seen.clone(), seen.clone(), seen.clone());
    ProtocolHandlers {
        on_mux_frame: Rc::new(move |frame| {
            mux.mux.borrow_mut().push(frame);
            Promise::resolved(())
        }),
        on_host_frame: Rc::new(move |frame| {
            host.host.borrow_mut().push(frame);
            Promise::resolved(())
        }),
        on_disconnect: Some(Rc::new(move |_| {
            lost.disconnects.set(lost.disconnects.get() + 1);
            Promise::resolved(())
        })),
        on_reconnect: Some(Rc::new(move |reason| {
            again.reconnects.borrow_mut().push(reason);
            Promise::resolved(())
        })),
    }
}

struct Fixture {
    server: Rc<FakeHarness>,
    client: DeepSeekHarnessProtocolClient,
    seen: Rc<Seen>,
}

async fn legacy() -> Fixture {
    let (server, seen) = (FakeHarness::start().await, Rc::new(Seen::default()));
    let client = DeepSeekHarnessProtocolClient::new(&server.url(), options(&seen)).unwrap();
    Fixture { server, client, seen }
}

async fn remote() -> Fixture {
    let (server, seen) = (FakeHarness::start().await, Rc::new(Seen::default()));
    let url = server.require_authentication("launch-token", "dsh_browser_session=test");
    let client = DeepSeekHarnessProtocolClient::new(&url, options(&seen)).unwrap();
    Fixture { server, client, seen }
}

impl Fixture {
    async fn connected(self) -> Self {
        self.client.connect(handlers(&self.seen)).await.unwrap();
        self
    }

    async fn request(&self, method: &str, payload: Value) -> Res<Value> {
        self.client.request(method, payload, None).await
    }

    async fn history(&self, session_id: &str) -> HistoryPage {
        self.client.history(json!({ "sessionId": session_id }), None).await.unwrap()
    }

    fn body(&self, index: usize) -> Value {
        self.server.requests.borrow()[index].body.clone()
    }

    async fn close(self) {
        self.client.close().await;
        self.server.close();
    }
}

/// Every key of `expected` is in `actual` with the same value.
fn assert_holds(actual: &Value, expected: &Value) {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => {
            for (key, value) in expected {
                assert_holds(actual.get(key).unwrap_or_else(|| panic!("no {key} in {actual:?}")), value);
            }
        }
        _ => assert_eq!(actual, expected),
    }
}

#[test]
fn refuses_an_unsafe_startup_address() {
    for query in ["?token=", "?token=a&token=b", "?token=a&other=1", "?other=1"] {
        let error = DeepSeekHarnessProtocolClient::new(&format!("http://127.0.0.1:1/{query}"), ProtocolOptions::default()).err().unwrap();
        assert_eq!(error.message(), "Invalid authenticated DeepSeek Harness startup URL");
    }
}

#[test]
fn exchanges_a_launch_token_for_one_cookie_of_both_transports() {
    run(async {
        let f = remote().await.connected().await;
        assert_eq!(f.request("session.list", json!({})).await.unwrap(), json!({}));
        assert_eq!(*f.server.authentication_requests.borrow(), ["/?token=launch-token"]);
        assert_eq!(f.server.paths(), ["/api/session/list"]);
        assert_eq!(f.server.requests.borrow()[0].cookie.as_deref(), Some("dsh_browser_session=test"));
        assert_holds(&f.body(0), &json!({ "method": "session/list", "payload": { "args": { "_request": {} } } }));
        assert_eq!(f.server.connections(REMOTE), 1);
        for endpoint in ["$events", "session/control"] {
            assert_eq!(f.server.opened(endpoint), 1);
        }
        f.close().await;
    });
}

#[test]
fn exchanges_the_token_again_and_retries_once_after_a_401() {
    run(async {
        let f = remote().await.connected().await;
        f.server.require_authentication("launch-token", "dsh_browser_session=second");
        assert_eq!(f.request("session.list", json!({})).await.unwrap(), json!({}));
        assert_eq!(f.server.authentication_requests.borrow().len(), 2);
        assert_eq!(f.server.paths(), ["/api/session/list"]);
        assert_eq!(f.server.requests.borrow()[0].cookie.as_deref(), Some("dsh_browser_session=second"));
        f.close().await;
    });
}

#[test]
fn uses_the_catalog_method_the_server_knows() {
    for method in ["models/catalog", "session/modelCatalog"] {
        run(async move {
            let f = remote().await;
            if method == "session/modelCatalog" {
                f.server.status_by_path.borrow_mut().insert("/api/models/catalog".into(), 404);
            }
            let next = json!({ "provider": "deepseek-official", "model": "v4.1", "reasoningEffort": "high" });
            let selected = next.clone();
            f.server.on_follow(move |session_id| {
                let mut snapshot = snapshot(session_id, "/tmp/workspace");
                snapshot["projections"] = json!({ "asOfSeq": 4, "values": { "modelSelection": { "lastUsed": { "provider": "deepseek-official", "model": "v4" }, "next": selected } } });
                snapshot
            });
            let route = format!("/api/{method}");
            f.server.on_request(move |path, body| {
                answer(
                    body,
                    if path == route {
                        json!({
                            "default": { "provider": "deepseek-official", "model": "v4" }, "routableProviders": ["deepseek-official"],
                            "groups": [{ "id": "deepseek-official", "name": "DeepSeek", "models": [] }], "failures": [],
                        })
                    } else {
                        json!({})
                    },
                )
            });
            let f = f.connected().await;
            assert_eq!(f.client.read_model_catalog(None).await.unwrap()["routableProviders"], json!(["deepseek-official"]));
            let models = f.request("session.models", json!({ "sessionId": "session-1" })).await.unwrap();
            assert_holds(&models, &json!({ "current": next, "routable": true, "failures": [] }));
            assert_eq!(models["groups"][0]["id"], "deepseek-official");
            assert_eq!(f.request("host.describe", json!({})).await.unwrap(), json!({ "provider": "deepseek-official", "model": "v4" }));
            let methods: Vec<_> = f.server.requests.borrow().iter().map(|request| request.body["method"].as_str().unwrap().to_owned()).collect();
            let expected = if method == "session/modelCatalog" { vec!["models/catalog", method, method, method] } else { vec![method; 3] };
            assert_eq!(methods, expected);
            f.close().await;
        });
    }
}

#[test]
fn does_not_switch_catalog_methods_on_another_status() {
    for status in [401, 403, 429, 500] {
        run(async move {
            let f = remote().await;
            f.server.status_by_path.borrow_mut().insert("/api/models/catalog".into(), status);
            let error = f.client.read_model_catalog(None).await.unwrap_err();
            assert_eq!(error.message(), format!("DeepSeek Harness transport failure for /api/models/catalog: HTTP {status}"));
            assert_eq!(f.server.paths(), vec!["/api/models/catalog"; if status == 401 { 2 } else { 1 }]);
            f.close().await;
        });
    }
}

#[test]
fn a_not_found_answer_is_not_a_missing_route() {
    run(async {
        let f = remote().await;
        f.server.on_request(|_, body| refusal(body, "not_found", "provider unavailable"));
        assert_eq!(f.client.read_model_catalog(None).await.unwrap_err().code(), Some("not_found"));
        assert_eq!(f.server.paths(), ["/api/models/catalog"]);
        f.close().await;
    });
}

#[test]
fn translates_requests_for_an_authenticated_harness() {
    run(async {
        let f = remote().await.connected().await;
        f.server.on_request(|path, body| {
            answer(body, if path.starts_with("/api/goals/") { json!({ "id": "g", "revision": 5 }) } else { json!({ "accepted": true }) })
        });
        let selection = json!({ "sessionId": "session-1", "provider": "p", "model": "m", "reasoningEffort": "high" });
        f.request("session.selectModel", selection.clone()).await.unwrap();
        f.request("session.prompt", json!({ "sessionId": "session-1", "content": [{ "type": "text", "text": "ping" }] })).await.unwrap();
        f.request("commands/execute", json!({ "args": { "agentId": "session-1", "line": "/x" } })).await.unwrap();
        f.request("goal.create", json!({ "sessionId": "session-1", "objective": "o", "maxGoalRounds": 3 })).await.unwrap();
        let goal = json!({ "id": "g", "revision": 4 });
        let paused = f.request("goal.pause", json!({ "sessionId": "session-1", "ref": goal })).await.unwrap();
        let cleared = f.request("goal.clear", json!({ "sessionId": "session-1", "ref": goal })).await.unwrap();
        assert_eq!(
            f.server.paths(),
            ["/api/session/selectModel", "/api/session/prompt", "/api/commands/execute", "/api/goals/create", "/api/goals/pause", "/api/goals/clear"]
        );
        let args = |index: usize| f.body(index)["payload"]["args"].clone();
        assert_eq!(args(0), json!({ "request": selection }));
        assert!(args(1)["request"]["requestId"].is_string());
        assert_holds(&args(1)["request"], &json!({ "sessionId": "session-1", "content": [{ "type": "text", "text": "ping" }] }));
        assert_eq!(args(2), json!({ "agentId": "session-1", "line": "/x" }));
        assert_eq!(args(3), json!({ "agentId": "session-1", "request": { "objective": "o", "maxGoalRounds": 3 } }));
        assert_eq!(args(4), json!({ "agentId": "session-1", "ref": goal }));
        assert_eq!(paused, json!({ "id": "g", "revision": 5, "ref": { "id": "g", "revision": 5 } }));
        assert_eq!(cleared, json!({ "cleared": true, "ref": { "id": "g", "revision": 5 } }));
        f.close().await;
    });
}

#[test]
fn preserves_the_exact_session_identity() {
    for existing in [true, false] {
        run(async move {
            let f = remote().await;
            f.server.on_request(move |path, body| {
                answer(
                    body,
                    if path == "/api/session/list" {
                        json!({ "items": if existing { json!([{ "sessionId": "session-1" }]) } else { json!([]) } })
                    } else {
                        json!({ "sessionId": "session-1" })
                    },
                )
            });
            let f = f.connected().await;
            let input = json!({ "sessionId": "session-1", "cwd": "/tmp/workspace", "agentPreset": "standard" });
            let creates = || f.server.paths().iter().filter(|path| *path == "/api/session/create").count();
            if !existing {
                assert!(f.request("session.resume", input.clone()).await.unwrap_err().message().contains("missing session"));
                assert_eq!(creates(), 0);
            }
            assert_eq!(f.request("session.create", input).await.unwrap(), json!({ "sessionId": "session-1" }));
            assert_eq!(creates(), usize::from(!existing));
            assert_eq!(f.server.opened("session/follow"), 1);
            f.close().await;
        });
    }
}

#[test]
fn refuses_a_mismatched_session_without_creating_one() {
    for header in [json!({ "id": "session-1", "cwd": "/other" }), json!({ "id": "other-session", "cwd": "/tmp/workspace" }), json!({ "id": "session-1" })] {
        run(async move {
            let f = remote().await;
            f.server.on_request(|_, body| answer(body, json!({ "items": [{ "sessionId": "session-1" }] })));
            f.server.on_follow(move |session_id| {
                let mut snapshot = snapshot(session_id, "");
                snapshot["header"] = header.clone();
                snapshot
            });
            let f = f.connected().await;
            assert!(f.request("session.create", json!({ "sessionId": "session-1", "cwd": "/tmp/workspace" })).await.is_err());
            assert_eq!(f.server.paths(), ["/api/session/list"]);
            f.close().await;
        });
    }
}

#[test]
fn does_not_create_a_replacement_after_a_failed_lookup() {
    for failure in ["invalid-list", "gateway/forbidden", "session/writer-held"] {
        run(async move {
            let f = remote().await.connected().await;
            f.server.on_request(move |_, body| if failure == "invalid-list" { answer(body, json!({})) } else { refusal(body, failure, "lookup failed") });
            assert!(f.request("session.create", json!({ "sessionId": "session-1", "cwd": "/tmp/workspace" })).await.is_err());
            assert_eq!(f.server.requests.borrow().len(), 1);
            assert_eq!(f.server.opened("session/follow"), 0);
            f.close().await;
        });
    }
}

#[test]
fn refuses_a_replacement_identity_before_following_it() {
    run(async {
        let f = remote().await.connected().await;
        f.server
            .on_request(|path, body| answer(body, if path == "/api/session/list" { json!({ "items": [] }) } else { json!({ "sessionId": "other-session" }) }));
        let error = f.request("session.create", json!({ "sessionId": "session-1", "cwd": "/tmp/workspace" })).await.unwrap_err();
        assert!(error.message().contains("identity"));
        assert_eq!(f.server.opened("session/follow"), 0);
        f.close().await;
    });
}

#[test]
fn maps_follow_and_control_streams_into_history_and_live_frames() {
    run(async {
        let f = remote().await;
        *f.server.control_baseline.borrow_mut() = json!({
            "queues": {}, "jobs": { "session-1": [{ "id": "job-1", "kind": "task", "label": "Indexing", "status": "running", "startedAt": 1 }] },
            "projections": { "session-1": { "asOfSeq": 3, "values": { "goal": { "phase": "active" } } } },
        });
        let first = json!({ "type": "event", "event": { "type": "turn/start", "seq": 4, "time": 4, "data": { "turn": 1 } } });
        let record = first.clone();
        f.server.on_follow(move |session_id| {
            let mut snapshot = snapshot(session_id, "/tmp/workspace");
            snapshot["records"] = json!([record]);
            snapshot["hasMore"] = json!(true);
            snapshot["projections"] = json!({ "asOfSeq": 3, "values": { "goal": { "phase": "active" } } });
            snapshot
        });
        let f = f.connected().await;
        let page = f.history("session-1").await;
        assert_eq!(page.events, [Rc::new(first)]);
        assert!(page.has_more);
        let projections = page.projections.unwrap();
        assert_eq!((projections.as_of_seq, &*projections.values["goal"]), (Some(3.0), &json!({ "phase": "active" })));

        f.server
            .send_remote("session/follow", json!({ "type": "event", "event": { "type": "assistant/message", "seq": 5, "time": 5, "data": { "turn": 1 } } }));
        f.server.send_remote("session/control", json!({ "type": "jobs", "sessionId": "session-1", "jobs": [] }));
        f.server.send_remote(
            "session/control",
            json!({ "type": "projection", "sessionId": "session-1", "key": "goal", "value": { "phase": "complete" }, "seq": 6 }),
        );
        f.server.send_remote("session/control", json!({ "type": "projection", "sessionId": "session-1", "seq": 7, "changes": [{ "key": "title", "val": "Fixture title" }, { "key": "goal", "val": null }] }));
        f.server.send_remote("session/control", json!({ "type": "projection", "sessionId": "session-1", "seq": 8, "changes": { "title": "Earlier format" } }));
        let projections = || -> Vec<(f64, String, Value)> {
            f.seen
                .mux
                .borrow()
                .iter()
                .filter_map(|frame| match &frame.payload {
                    Payload::Projection { key, value, seq, .. } => Some((*seq, key.clone(), (**value).clone())),
                    _ => None,
                })
                .collect()
        };
        until("the last projection", || projections().len() == 5).await;
        assert_eq!(
            projections(),
            [
                (3.0, "goal".to_owned(), json!({ "phase": "active" })),
                (6.0, "goal".to_owned(), json!({ "phase": "complete" })),
                (7.0, "title".to_owned(), json!("Fixture title")),
                (7.0, "goal".to_owned(), Value::Null),
                (8.0, "title".to_owned(), json!("Earlier format")),
            ]
        );
        let frames = f.seen.mux.borrow().clone();
        let jobs: Vec<_> = frames
            .iter()
            .filter_map(|frame| match &frame.payload {
                Payload::Other(payload) if payload["type"] == "session/jobs" => Some(payload["jobs"].as_array().unwrap().len()),
                _ => None,
            })
            .collect();
        assert_eq!(jobs, [1, 0]);
        let events: Vec<_> = frames
            .iter()
            .filter_map(|frame| match &frame.payload {
                Payload::Event { session_id, record } => Some((session_id.to_string(), record["event"]["seq"].clone())),
                _ => None,
            })
            .collect();
        assert_eq!(events, [("session-1".to_owned(), json!(5))]);
        assert_eq!(f.history("session-1").await.events.len(), 2);
        f.close().await;
    });
}

#[test]
fn reads_older_pages_up_to_the_followed_cursor() {
    run(async {
        let f = remote().await.connected().await;
        f.server.on_request(|_, body| answer(body, json!({ "records": [{ "event": { "seq": 1 } }], "hasMore": true })));
        let page = f.client.history(json!({ "sessionId": "session-1", "maxMessages": 50, "beforeSeq": 9 }), None).await.unwrap();
        assert_eq!((page.events.len(), page.has_more), (1, true));
        assert_eq!(
            f.body(0)["payload"]["args"],
            json!({ "request": {
            "address": { "kind": "session", "sessionId": "session-1" }, "throughSeq": 0, "beforeSeq": 9, "maxMessages": 50,
        } })
        );
        f.close().await;
    });
}

#[test]
fn a_lost_follow_is_not_a_turn_end() {
    for (frame, status, code) in [
        (json!({ "type": "end" }), "ended", None),
        (json!({ "type": "error", "error": { "code": "internal", "message": "follow lost", "details": {} } }), "error", Some("internal")),
    ] {
        run(async move {
            let f = remote().await.connected().await;
            f.history("session-1").await;
            let mut frame = frame.clone();
            frame["streamId"] = json!(f.server.remote_stream("session/follow").await);
            f.server.send(REMOTE, frame);
            until("the error frame", || !f.seen.host.borrow().is_empty()).await;
            let frames = f.seen.host.borrow().clone();
            let Payload::Other(payload) = &frames[0].payload else { panic!() };
            assert_holds(payload, &json!({ "type": "host/agent-error", "sessionId": "session-1", "source": "reply-stream", "status": status }));
            assert_eq!(payload.str_prop("code"), code);
            f.close().await;
        });
    }
}

#[test]
fn assistant_frames_rebuild_a_prefix_and_stay_out_of_history() {
    run(async {
        let f = remote().await;
        f.server.on_follow(|session_id| {
            let mut snapshot = snapshot(session_id, "/tmp/workspace");
            snapshot["assistantStream"] = json!({ "revision": 4, "activeAttempt": {
                "attemptId": "a1", "startedAfterSeq": 7, "turn": 1, "step": 2, "nextIndex": 2,
                "stream": [{ "type": "text-chunks", "index": 0, "time0": 1, "dt": [1], "texts": ["你", "好"] }],
            } });
            snapshot
        });
        let f = f.connected().await;
        f.history("session-1").await;
        let opened = f.server.remote_messages.borrow().iter().find(|message| message["endpoint"] == "session/follow").cloned().unwrap();
        assert_eq!(opened["payload"]["args"]["request"]["assistantStream"], true);
        let frame =
            json!({ "type": "chunk", "attemptId": "a1", "revision": 5, "index": 2, "time": 3, "chunk": { "type": "text-delta", "index": 0, "text": "世界" } });
        let mut broken = frame.clone();
        tb_js::json::assign(
            broken.as_object_mut().unwrap(),
            json!({ "revision": 6, "index": 3, "chunk": { "type": "text-delta", "text": 42 } }).as_object().unwrap(),
        );
        for frame in [&frame, &frame, &broken] {
            f.server.send_remote("session/follow", json!({ "type": "assistant-stream", "frame": frame }));
        }
        until("the malformed frame", || f.seen.malformed.borrow().len() == 1).await;
        let texts: Vec<_> = f
            .seen
            .mux
            .borrow()
            .iter()
            .map(|frame| match &frame.payload {
                Payload::AssistantPrefix { prefix, .. } => prefix.text.text().to_owned(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(texts, ["你好", "你好世界"]);
        assert!(f.history("session-1").await.events.is_empty());
        f.close().await;
    });
}

#[test]
fn a_late_snapshot_does_not_roll_projections_back() {
    run(async {
        let f = remote().await.connected().await;
        f.server.auto_follow.set(false);
        let model = |name: &str| json!({ "lastUsed": null, "next": { "provider": "deepseek-official", "model": name } });
        let (new, old) = (model("new-model"), model("old-model"));
        let expected = new.clone();
        let client = f.client.clone();
        let history = Promise::start(async move { client.history(json!({ "sessionId": "session-1" }), None).await });
        f.server.remote_stream("session/follow").await;
        f.server.send_remote(
            "session/control",
            json!({ "type": "projection", "sessionId": "session-1", "changes": [{ "key": "modelSelection", "val": new }], "seq": 8 }),
        );
        let mut late = snapshot("session-1", "/tmp/workspace");
        late["projections"] = json!({ "asOfSeq": 7, "values": { "modelSelection": old } });
        f.server.send_remote("session/follow", late);
        let projections = history.await.unwrap().projections.unwrap();
        assert_eq!((projections.as_of_seq, &*projections.values["modelSelection"]), (Some(8.0), &expected));
        f.close().await;
    });
}

#[test]
fn answers_approvals_and_questions_through_the_event_result_endpoint() {
    run(async {
        let f = remote().await.connected().await;
        f.server.send_remote(
            "$events",
            json!({
                "type": "waterfall", "event": "approval/request", "eventId": "approval-event", "agentId": "session-1",
                "request": { "toolName": "exec", "callId": "call-1", "reason": "run a command" },
            }),
        );
        until("the approval", || f.seen.mux.borrow().len() == 1).await;
        let frame = f.seen.mux.borrow()[0].clone();
        let Payload::Other(payload) = &frame.payload else { panic!() };
        assert_eq!(&*frame.rpc_id, "approval-event");
        assert_holds(payload, &json!({ "type": "approval/requested", "sessionId": "session-1", "approvalId": "approval-event", "toolName": "exec" }));
        let reply = json!({ "sessionId": "session-1", "approvalId": "approval-event", "outcome": "allowed-once" });
        assert_eq!(f.client.respond("approval-event", reply.clone(), None).await.unwrap(), Receipt::accepted());
        assert_eq!(f.server.paths(), ["/api/$events/result"]);
        assert_eq!(
            f.body(0)["payload"]["args"],
            json!({ "clientId": "client-1", "eventId": "approval-event", "outcome": { "kind": "result", "value": "allowed-once" } })
        );
        assert_eq!(f.client.respond("approval-event", reply, None).await.unwrap().reason.as_deref(), Some("not-pending"));

        f.server.send_remote(
            "$events",
            json!({
                "type": "waterfall", "event": "user-questions/request", "eventId": "question-event", "agentId": "session-1",
                "request": { "questions": [{ "id": "choice", "question": "Choose", "options": [{ "label": "A" }] }] },
            }),
        );
        until("the question", || f.seen.mux.borrow().len() == 2).await;
        let answer = json!({ "answers": [{ "id": "choice", "selected": ["A"] }] });
        f.client.respond("question-event", json!({ "sessionId": "session-1", "answer": answer }), None).await.unwrap();
        assert_eq!(f.body(1)["payload"]["args"]["outcome"], json!({ "kind": "result", "value": answer }));
        f.close().await;
    });
}

#[test]
fn reopens_every_stream_after_transport_loss() {
    run(async {
        let f = remote().await.connected().await;
        f.history("session-1").await;
        f.server.terminate(REMOTE);
        until("the reconnect", || !f.seen.reconnects.borrow().is_empty()).await;
        until("the follow", || f.server.opened("session/follow") == 2).await;
        assert_eq!(f.server.connections(REMOTE), 2);
        assert_eq!(f.seen.disconnects.get(), 1);
        assert_eq!((f.server.opened("$events"), f.server.opened("session/control")), (2, 2));
        f.close().await;
    });
}

#[test]
fn authenticates_again_after_the_cookie_was_rejected() {
    run(async {
        let f = remote().await.connected().await;
        f.server.require_authentication("launch-token", "dsh_browser_session=fresh");
        f.server.terminate(REMOTE);
        until("the reconnect", || !f.seen.reconnects.borrow().is_empty()).await;
        assert_eq!(f.server.connections(REMOTE), 2);
        assert_eq!(f.server.authentication_requests.borrow().len(), 2);
        f.close().await;
    });
}

#[test]
fn a_legacy_harness_gets_the_plain_envelope() {
    run(async {
        let f = legacy().await;
        f.server.on_request(|_, body| answer(body, json!({ "items": [{ "sessionId": "session-1" }] })));
        assert_eq!(f.request("session.list", json!({ "cursor": "next" })).await.unwrap(), json!({ "items": [{ "sessionId": "session-1" }] }));
        assert_eq!(f.server.paths(), ["/api/session.list"]);
        assert_holds(&f.body(0), &json!({ "type": "client-request", "method": "session.list", "payload": { "cursor": "next" } }));
        assert!(f.body(0)["rpcId"].is_string());
        f.server.on_request(|_, body| answer(&json!({ "rpcId": "other", "was": body["rpcId"] }), json!({})));
        assert!(f.request("session.list", json!({})).await.unwrap_err().message().starts_with("DeepSeek Harness rpcId mismatch for session.list: sent "));
        f.close().await;
    });
}

#[test]
fn rejects_unsafe_method_paths_before_sending() {
    run(async {
        let f = legacy().await;
        for method in ["", "commands/../session.list", "a//b", "a b", "/a"] {
            let error = f.request(method, json!({})).await.unwrap_err();
            assert_eq!(error.message(), format!("Invalid DeepSeek Harness RPC method: {}", json::stringify(method)));
        }
        assert!(f.server.requests.borrow().is_empty());
        f.close().await;
    });
}

#[test]
fn business_failures_keep_their_code_and_details() {
    run(async {
        let f = legacy().await;
        f.server.on_request(|_, body| json!({ "type": "server-response", "rpcId": body["rpcId"], "result": { "ok": false, "error": { "code": "agent-busy", "message": "session is busy", "details": { "retryable": true } } } }));
        let error = f.request("session.cancel", json!({ "sessionId": "session-1" })).await.unwrap_err();
        assert!(error.is(RPC_ERROR));
        assert_eq!((error.name(), error.code(), error.message()), ("DeepSeekHarnessRpcError", Some("agent-busy"), "session is busy"));
        let failure = error.data::<RpcFailure>().unwrap();
        assert_eq!((failure.method.as_deref(), failure.details.clone()), (Some("session.cancel"), Some(json!({ "retryable": true }))));
        f.close().await;
    });
}

#[test]
fn drops_malformed_frames_and_keeps_delivering() {
    run(async {
        let f = legacy().await.connected().await;
        f.server.send("/api/events.mux", "not-json");
        f.server.send("/api/events.mux", json!({ "type": "server-request", "rpcId": "x", "method": "a", "payload": { "type": "b" } }));
        f.server.send("/api/events.mux", json!({ "type": "server-request", "rpcId": "mux-1", "method": "session/subscribed", "payload": { "type": "session/subscribed", "sessionId": "session-1", "lastSeq": 4 } }));
        f.server.send("/api/events.host", json!({ "type": "server-request", "rpcId": "host-1", "method": "host/status", "payload": { "type": "host/status", "status": "ready", "futureField": true } }));
        until("both frames", || f.seen.mux.borrow().len() == 1 && f.seen.host.borrow().len() == 1).await;
        assert_eq!(f.seen.malformed.borrow().len(), 2);
        assert!(f.seen.malformed.borrow()[1].contains("server-request method must match payload.type"));
        assert_eq!(&*f.seen.mux.borrow()[0].rpc_id, "mux-1");
        let Payload::Other(payload) = f.seen.host.borrow()[0].payload.clone() else { panic!() };
        assert_eq!(payload["futureField"], true);
        f.close().await;
    });
}

#[test]
fn a_failing_handler_does_not_stop_the_stream() {
    run(async {
        let f = legacy().await;
        let delivered = Rc::new(RefCell::new(Vec::new()));
        let seen = delivered.clone();
        let handlers = ProtocolHandlers {
            on_mux_frame: Rc::new(move |frame| {
                if &*frame.rpc_id == "mux-broken" {
                    return Promise::start(async {
                        tb_js::next_turn().await;
                        Err(JsError::new("consumer failed"))
                    });
                }
                seen.borrow_mut().push(frame.rpc_id.to_string());
                Promise::resolved(())
            }),
            ..handlers(&f.seen)
        };
        f.client.connect(handlers).await.unwrap();
        for rpc_id in ["mux-broken", "mux-good"] {
            f.server.send("/api/events.mux", json!({ "type": "server-request", "rpcId": rpc_id, "method": "session/event", "payload": { "type": "session/event", "sessionId": "session-1" } }));
        }
        until("both frames", || !f.seen.handler_errors.borrow().is_empty() && !delivered.borrow().is_empty()).await;
        assert_eq!(*f.seen.handler_errors.borrow(), ["consumer failed"]);
        assert_eq!(*delivered.borrow(), ["mux-good"]);
        f.close().await;
    });
}

#[test]
fn answers_a_legacy_request_with_a_client_response() {
    run(async {
        let f = legacy().await;
        f.server.on_request(|_, _| json!({ "accepted": true }));
        let value = json!({ "sessionId": "session-1", "approvalId": "approval-1", "outcome": "allowed-once" });
        assert_eq!(f.client.respond("approval-rpc", value.clone(), None).await.unwrap(), Receipt::accepted());
        f.client.respond_error("question-rpc", &ReplyError::new("cancelled", "stopped"), None).await.unwrap();
        assert_eq!(f.server.paths(), ["/api/respond", "/api/respond"]);
        assert_eq!(f.body(0), json!({ "type": "client-response", "rpcId": "approval-rpc", "result": { "ok": true, "value": value } }));
        assert_eq!(
            f.body(1),
            json!({ "type": "client-response", "rpcId": "question-rpc", "result": { "ok": false, "error": { "code": "cancelled", "message": "stopped" } } })
        );
        f.close().await;
    });
}

#[test]
fn reconnects_both_legacy_streams_after_one_is_lost() {
    run(async {
        let f = legacy().await.connected().await;
        f.server.terminate("/api/events.mux");
        until("the reconnect", || !f.seen.reconnects.borrow().is_empty()).await;
        assert_eq!((f.server.connections("/api/events.mux"), f.server.connections("/api/events.host")), (2, 2));
        assert_eq!(f.seen.disconnects.get(), 1);
        assert_eq!(*f.seen.reconnects.borrow(), [ReconnectReason::Transport]);
        f.close().await;
    });
}

#[test]
fn a_close_ends_a_connection_attempt() {
    run(async {
        let f = legacy().await;
        f.server.held_upgrades.borrow_mut().insert("/api/events.host".into());
        let (client, handlers) = (f.client.clone(), handlers(&f.seen));
        let connecting = Promise::start(async move { client.connect(handlers).await });
        until("the first stream", || f.server.connections("/api/events.mux") == 1).await;
        f.client.close().await;
        let error = tokio::time::timeout(Duration::from_millis(50), connecting).await.unwrap().unwrap_err();
        assert_eq!(error.message(), "DeepSeek Harness protocol client closed");
        f.server.close();
    });
}

#[test]
fn a_stream_that_never_opens_times_out() {
    run(async {
        let (server, seen) = (FakeHarness::start().await, Rc::new(Seen::default()));
        server.held_upgrades.borrow_mut().insert("/api/events.host".into());
        let client = DeepSeekHarnessProtocolClient::new(&server.url(), ProtocolOptions { connect_timeout_ms: 25, ..ProtocolOptions::default() }).unwrap();
        let error = client.connect(handlers(&seen)).await.unwrap_err();
        assert_eq!(error.message(), "DeepSeek Harness downlinks did not both open within 25ms");
        client.close().await;
        server.close();
    });
}

#[test]
fn a_refused_connection_reads_like_nodes() {
    run(async {
        let server = FakeHarness::start().await;
        let (url, port) = (server.url(), server.port);
        server.close();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let client = DeepSeekHarnessProtocolClient::new(&url, ProtocolOptions::default()).unwrap();
        let error = client.request("session.list", json!({}), None).await.unwrap_err();
        assert_eq!((error.name(), error.message()), ("TypeError", "fetch failed"));
        let cause = error.cause().unwrap();
        assert_eq!((cause.code(), cause.message().to_owned()), (Some("ECONNREFUSED"), format!("connect ECONNREFUSED 127.0.0.1:{port}")));
        let error = client.connect(handlers(&Rc::default())).await.unwrap_err();
        assert_eq!(error.message(), format!("connect ECONNREFUSED 127.0.0.1:{port}"));
        client.close().await;
    });
}

#[test]
fn an_abort_ends_a_request_and_a_wait_for_a_session() {
    run(async {
        let f = remote().await.connected().await;
        f.server.auto_follow.set(false);
        let stop = tb_js::AbortController::new();
        let (client, signal) = (f.client.clone(), stop.signal());
        let waiting = Promise::start(async move { client.history(json!({ "sessionId": "session-1" }), Some(&signal)).await });
        f.server.remote_stream("session/follow").await;
        stop.abort_with(JsError::new("stopped"));
        assert_eq!(waiting.await.unwrap_err().message(), "stopped");
        assert_eq!(f.client.request("session.list", json!({}), Some(&stop.signal())).await.unwrap_err().message(), "stopped");
        assert!(f.server.requests.borrow().is_empty());
        f.close().await;
    });
}

#[test]
fn drops_a_generation_whose_recovery_failed() {
    run(async {
        let f = legacy().await;
        let attempts = Rc::new(Cell::new(0));
        let count = attempts.clone();
        let handlers = ProtocolHandlers {
            on_reconnect: Some(Rc::new(move |_| {
                count.set(count.get() + 1);
                if count.get() == 1 { Promise::rejected(JsError::new("replay failed")) } else { Promise::resolved(()) }
            })),
            ..handlers(&f.seen)
        };
        f.client.connect(handlers).await.unwrap();
        f.server.terminate("/api/events.mux");
        until("the second recovery", || attempts.get() == 2).await;
        assert_eq!((f.server.connections("/api/events.mux"), f.server.connections("/api/events.host")), (3, 3));
        assert_eq!(f.seen.disconnects.get(), 2);
        f.close().await;
    });
}

#[test]
fn replays_subagent_snapshots_before_live_events_and_forgets_removed_trees() {
    run(async {
        let f = remote().await.connected().await;
        f.server.auto_follow.set(false);
        let seqs = || -> Vec<i64> {
            f.seen
                .mux
                .borrow()
                .iter()
                .filter_map(|frame| match &frame.payload {
                    Payload::Event { session_id, record } if &**session_id == "child-1" => record["event"]["seq"].as_i64(),
                    _ => None,
                })
                .collect()
        };
        let child = |cursor: i64, seqs: &[i64]| {
            let mut snapshot = snapshot("child-1", "/tmp/workspace");
            snapshot["cursor"] = json!(cursor);
            snapshot["records"] = seqs.iter().map(|seq| json!({ "event": { "type": "tool/call", "seq": seq, "data": {} } })).collect();
            snapshot
        };
        // The snapshot is followed at once by a live event.
        let client = f.client.clone();
        let follow = Promise::start(async move {
            client.request("session.followSubagent", json!({ "parentSessionId": "parent-1", "childSessionId": "child-1", "mode": "continuable" }), None).await
        });
        f.server.remote_stream("session/follow").await;
        f.server.send_remote("session/follow", child(3, &[1, 2, 3]));
        f.server.send_remote("session/follow", json!({ "type": "event", "event": { "type": "assistant/message", "seq": 4, "data": {} } }));
        assert_eq!(follow.await.unwrap()["sessionId"], "child-1");
        until("the live event", || seqs() == [1, 2, 3, 4]).await;

        // The snapshot after a reconnect replays missed child events.
        f.server.remote_streams.borrow_mut().remove("session/follow");
        f.server.terminate(REMOTE);
        let stream_id = f.server.remote_stream("session/follow").await;
        f.server.send_remote("session/follow", child(5, &[4, 5]));
        until("the replay", || seqs() == [1, 2, 3, 4, 4, 5]).await;

        // An unfollowed stream is cancelled; its late end is no error.
        f.request("session.unfollowSubagent", json!({ "childSessionId": "child-1" })).await.unwrap();
        until("the cancel", || f.server.remote_messages.borrow().contains(&json!({ "type": "cancel", "streamId": stream_id }))).await;
        f.server.send(REMOTE, json!({ "type": "end", "streamId": stream_id }));

        f.server.auto_follow.set(true);
        f.server.on_request(|path, body| {
            answer(
                body,
                match path {
                    "/api/session/list" => json!({ "items": [] }),
                    "/api/session/create" => json!({ "sessionId": "parent-1" }),
                    _ => json!({}),
                },
            )
        });
        f.request("session.create", json!({ "sessionId": "parent-1", "cwd": "/tmp/workspace" })).await.unwrap();
        for (parent, child) in [("parent-1", "child-2"), ("child-2", "grandchild-3")] {
            f.request("session.followSubagent", json!({ "parentSessionId": parent, "childSessionId": child, "mode": "continuable" })).await.unwrap();
        }
        f.server.send_remote("$events", json!({ "type": "emit", "event": "api-session/removed", "args": ["parent-1"] }));
        let cancelled = || f.server.remote_messages.borrow().iter().filter(|message| message["type"] == "cancel").count();
        until("the cancels", || cancelled() == 4).await;
        until("the removal", || !f.seen.host.borrow().is_empty()).await;
        let followed = f.server.opened("session/follow");
        f.server.terminate(REMOTE);
        until("the reconnect", || f.seen.reconnects.borrow().len() == 2).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(f.server.opened("session/follow"), followed);
        assert!(f.seen.malformed.borrow().is_empty());
        f.close().await;
    });
}

#[test]
fn a_long_reply_costs_the_same_per_delta() {
    run(async {
        let f = remote().await.connected().await;
        f.history("session-1").await;
        f.server.send_remote(
            "session/follow",
            json!({ "type": "assistant-stream", "frame": { "type": "start", "attemptId": "a", "revision": 0, "startedAfterSeq": 0, "turn": 1, "step": 1 } }),
        );
        const DELTAS: usize = 20_000;
        for index in 0..DELTAS {
            f.server.send_remote(
                "session/follow",
                json!({ "type": "assistant-stream", "frame": {
                "type": "chunk", "attemptId": "a", "revision": index + 1, "index": index, "time": 1, "chunk": { "type": "text-delta", "text": "0123456789" },
            } }),
            );
        }
        until("every delta", || f.seen.mux.borrow().len() == DELTAS + 1).await;
        {
            let frames = f.seen.mux.borrow();
            let Payload::AssistantPrefix { prefix, .. } = &frames[DELTAS].payload else { panic!() };
            assert_eq!(prefix.text.len(), DELTAS * 10);
        }
        f.close().await;
    });
}
