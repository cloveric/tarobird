//! `tests/claude-app-mcp.test.ts`, "Claude SDK App MCP boundary"; the adapter's cases are in the recording.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::{AppPlatformTools, ToolCall, ToolCallResult, ToolCaller, ToolDefinition};
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::{AbortController, AbortSignal, JsError, Res, Value, json, spawn};

use super::{run, settle};
use crate::app_mcp::ClaudeAppMcp;

const FULL_NAME: &str = "mcp__tarocub_app__app_send_file";

fn args() -> Value {
    json!({ "path": "/workspace/result.txt", "kind": "file" })
}

type Answer = Box<dyn Fn(usize, AbortSignal) -> LocalFuture<'static, Res<ToolCallResult>>>;

struct Server {
    host: ClaudeAppMcp,
    tools: AppPlatformTools,
    written: Rc<RefCell<Vec<Value>>>,
    calls: Rc<RefCell<Vec<ToolCall>>>,
    turn: AbortController,
}

fn delivered() -> LocalFuture<'static, Res<ToolCallResult>> {
    Box::pin(async { Ok(ToolCallResult { text: r#"{"delivered":true}"#.to_owned(), is_error: false }) })
}

/// `answer` gets the number of the call and its signal.
fn server(answer: Answer) -> Server {
    let definition = |name: &str, description: &str| ToolDefinition {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema: json!({ "type": "object" }).as_object().unwrap().clone(),
    };
    let calls: Rc<RefCell<Vec<ToolCall>>> = Rc::default();
    let seen = calls.clone();
    let call: ToolCaller = Rc::new(move |call| {
        let number = seen.borrow().len();
        let signal = call.abort_signal.clone();
        seen.borrow_mut().push(call);
        answer(number, signal)
    });
    let tools = AppPlatformTools {
        background_artifact_signal: None,
        codex_background_artifacts: None,
        definitions: Rc::new(vec![definition("app_send_file", "Deliver a file"), definition("app_capability", "Read guidance")]),
        instructions: "Native App: use app_send_file and app_capability.".to_owned(),
        turn_instructions: None,
        execution_instructions: None,
        is_registered: Rc::new(|_| Box::pin(async { Ok(false) })),
        for_session: None,
        register: Rc::new(|_| Box::pin(async { Ok(()) })),
        call,
    };
    let written: Rc<RefCell<Vec<Value>>> = Rc::default();
    let out = written.clone();
    let host = ClaudeAppMcp::new(tools.definitions.clone(), move |frame| out.borrow_mut().push(frame), None);
    Server { host, tools, written, calls, turn: AbortController::new() }
}

/// Ends with its signal, as an upload does.
fn until_cancelled(signal: AbortSignal) -> LocalFuture<'static, Res<ToolCallResult>> {
    Box::pin(async move {
        signal.cancelled().await;
        Ok(ToolCallResult { text: "cancelled".to_owned(), is_error: false })
    })
}

fn mcp_from(server: &str, request_id: &str, message: Value) -> Value {
    json!({ "type": "control_request", "request_id": request_id, "request": { "subtype": "mcp_message", "server_name": server, "message": message } })
}

fn mcp(request_id: &str, message: Value) -> Value {
    mcp_from("tarocub_app", request_id, message)
}

fn invoke_with(id: u64, tool_id: &str, name: &str, input: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": input, "_meta": { "claudecode/toolUseId": tool_id } } })
}

fn invoke(id: u64, tool_id: &str) -> Value {
    invoke_with(id, tool_id, "app_send_file", args())
}

impl Server {
    fn grant(&self, id: &str) {
        self.host.observe(id, FULL_NAME, Some(&args()), &self.tools, "session-1", &self.turn.signal());
    }

    fn answered(&self, request_id: &str) -> Option<Value> {
        let written = self.written.borrow();
        written.iter().map(|frame| &frame["response"]).find(|response| response.str_prop("request_id") == Some(request_id)).cloned()
    }

    async fn ask(&self, request_id: &str, frame: Value) -> Value {
        self.host.handle(&frame);
        settle().await;
        self.answered(request_id).unwrap_or_else(|| panic!("no response to {request_id}"))["response"]["mcp_response"].clone()
    }

    fn acknowledge(&self, subtype: &str) {
        let id = self.written.borrow()[0]["request_id"].clone();
        self.host.handle(&json!({ "type": "control_response", "response": { "subtype": subtype, "request_id": id, "error": "sensitive" } }));
    }
}

#[test]
fn waits_for_both_the_acknowledgment_and_a_real_tools_listing() {
    run(async {
        let f = server(Box::new(|_, _| delivered()));
        let ready: Rc<Cell<bool>> = Rc::default();
        let (seen, waiting) = (ready.clone(), f.host.ready());
        spawn(async move {
            waiting.await.unwrap();
            seen.set(true);
        });
        f.host.start();
        f.acknowledge("success");
        settle().await;
        assert!(!ready.get());
        let answer =
            f.ask("init", mcp("init", json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": "2025-11-25" } }))).await;
        assert_eq!((&answer["result"]["protocolVersion"], &answer["result"]["capabilities"]), (&json!("2025-11-25"), &json!({ "tools": {} })));
        assert!(!ready.get());
        let answer = f.ask("list", mcp("list", json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))).await;
        assert_eq!(answer["result"]["tools"], json!(&*f.tools.definitions));
        assert!(ready.get());
        f.host.close(None);
    });
}

#[test]
fn requires_matching_native_tool_id_arguments_server_and_active_turn() {
    run(async {
        let f = server(Box::new(|_, _| delivered()));
        f.grant("native-1");
        let changed = json!({ "path": "/another/file", "kind": "file" });
        let wrong = [
            (
                "missing",
                mcp("missing", json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "app_send_file", "arguments": args() } })),
            ),
            ("foreign", mcp("foreign", invoke(2, "foreign"))),
            ("changed", mcp("changed", invoke_with(3, "native-1", "app_send_file", changed))),
            ("wrong-server", mcp_from("other", "wrong-server", invoke(4, "native-1"))),
            ("wrong-tool", mcp("wrong-tool", invoke_with(5, "native-1", "unregistered", args()))),
        ];
        for (id, frame) in wrong {
            let answer = f.ask(id, frame).await;
            assert!(answer["result"]["isError"] == true || answer.get("error").is_some(), "{id}: {answer}");
        }
        let mut notification = invoke(6, "native-1");
        notification.as_object_mut().unwrap().shift_remove("id");
        f.ask("notification", mcp("notification", notification)).await;
        assert!(f.calls.borrow().is_empty());

        let answer = f.ask("ok", mcp("ok", invoke(7, "native-1"))).await;
        assert_eq!(answer["result"]["content"][0]["text"], r#"{"delivered":true}"#);
        {
            let calls = f.calls.borrow();
            let call = &calls[0];
            assert_eq!(
                (call.session_id.as_str(), call.call_id.as_str(), call.name.as_str(), &call.arguments),
                ("session-1", "native-1", "app_send_file", &args())
            );
        }
        f.turn.abort();
        assert_eq!(f.ask("late", mcp("late", invoke(8, "native-1"))).await["result"]["isError"], true);
        assert_eq!(f.calls.borrow().len(), 1);
        f.host.close(None);
    });
}

#[test]
fn passes_cancellation_through_and_never_exposes_an_exception() {
    run(async {
        let f = server(Box::new(|number, signal| match number {
            0 => until_cancelled(signal),
            _ => Box::pin(async { Err(JsError::new("private-secret-never-return")) }),
        }));
        f.grant("native-1");
        f.host.handle(&mcp("running", invoke(1, "native-1")));
        settle().await;
        let signal = f.calls.borrow()[0].abort_signal.clone();
        assert!(f.host.handle(&json!({ "type": "control_cancel_request", "request_id": "running" })));
        assert!(signal.is_aborted());
        settle().await;
        assert!(f.answered("running").is_none());

        f.grant("failure-2");
        f.host.handle(&mcp("failure", invoke(2, "failure-2")));
        settle().await;
        assert_eq!(f.answered("failure").unwrap()["subtype"], "error");
        assert!(!json!(&*f.written.borrow()).to_string().contains("private-secret"));
        f.host.close(None);
    });
}

#[test]
fn negotiates_protocol_versions_and_runs_each_tool_use_at_most_once() {
    run(async {
        let f = server(Box::new(|_, _| delivered()));
        let initialize = json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } });
        assert_eq!(f.ask("old-cli", mcp("old-cli", initialize)).await["result"]["protocolVersion"], "2025-06-18");
        f.grant("native-1");
        f.host.handle(&mcp("first", invoke(1, "native-1")));
        let replay = f.ask("replay", mcp("replay", invoke(2, "native-1"))).await;
        assert_eq!(f.answered("first").unwrap()["response"]["mcp_response"]["result"], replay["result"]);
        assert_eq!(f.calls.borrow().len(), 1);
        f.host.close(None);
    });
}

#[test]
fn accepts_cancellation_only_from_the_installed_server_and_the_exact_request() {
    run(async {
        let f = server(Box::new(|_, signal| until_cancelled(signal)));
        f.grant("native-1");
        f.host.handle(&mcp("running", invoke(42, "native-1")));
        settle().await;
        let signal = f.calls.borrow()[0].abort_signal.clone();
        let cancel = |id: Value| json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": id } });
        f.ask("foreign-cancel", mcp_from("other", "foreign-cancel", cancel(json!(42)))).await;
        f.ask("text-cancel", mcp("text-cancel", cancel(json!("42")))).await;
        assert!(!signal.is_aborted());
        f.ask("cancel", mcp("cancel", cancel(json!(42)))).await;
        assert!(signal.is_aborted());
        assert!(f.answered("running").is_none());
        f.host.close(None);
    });
}

#[test]
fn rejects_a_failed_initialization_and_times_out() {
    run(async {
        let f = server(Box::new(|_, _| delivered()));
        f.host.start();
        let ready = f.host.ready();
        tokio::time::advance(Duration::from_millis(60_000)).await;
        assert!(ready.await.unwrap_err().message().contains("initialization timed out"));
        f.host.close(None);

        let g = server(Box::new(|_, _| delivered()));
        g.host.start();
        g.acknowledge("error");
        assert!(g.host.ready().await.unwrap_err().message().contains("rejected native App tools"));
        g.host.close(None);
    });
}

/// The end of a turn drops its bindings and lets go of its signal.
#[test]
fn a_finished_turn_leaves_nothing_behind() {
    run(async {
        let f = server(Box::new(|_, _| delivered()));
        for id in ["a", "b"] {
            f.grant(id);
            assert!(f.host.permits(Some(id), FULL_NAME, Some(&args())));
        }
        f.turn.abort();
        for id in ["a", "b"] {
            assert!(!f.host.permits(Some(id), FULL_NAME, Some(&args())));
        }
        f.host.close(None);
    });
}
