//! `tests/pi-bridge.test.ts`: the Host's side against raw sockets and a stand-in for the
//! extension, and (when asked for) against the real extension in a Node process.
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use async_trait::async_trait;
use tb_engine_kit::child::Pipe;
use tb_engine_kit::env::Platform;
use tb_engine_kit::native_app_pipe::NativeAppPipe;
use tb_engine_pi::pi_bridge_host::*;
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, bail, json, spawn};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::common::*;

/// Records what the extension asks and answers as the test says.
struct Host {
    events: RefCell<Vec<PiBridgeEvent>>,
    approvals: RefCell<Vec<PiApprovalRequest>>,
    calls: RefCell<Vec<PiAppToolCall>>,
    trust: RefCell<Res<String>>,
    instructions: RefCell<Res<Option<String>>>,
    decision: RefCell<Res<PiApprovalAnswer>>,
    /// The approval waits for ever; this is its signal.
    never: Cell<bool>,
    signal: RefCell<Option<AbortSignal>>,
    fail_tools: Cell<bool>,
}

fn host() -> Rc<Host> {
    Rc::new(Host {
        events: RefCell::default(),
        approvals: RefCell::default(),
        calls: RefCell::default(),
        trust: RefCell::new(Ok("yes".into())),
        instructions: RefCell::new(Ok(Some("HOST-MARKER".into()))),
        decision: RefCell::new(Ok(PiApprovalAnswer::allow())),
        never: Cell::new(false),
        signal: RefCell::default(),
        fail_tools: Cell::new(false),
    })
}

#[async_trait(?Send)]
impl PiBridgeHandler for Host {
    async fn trust(&self, cwd: String) -> Res<String> {
        if cwd == "/throw" {
            bail!("store unreadable");
        }
        self.trust.borrow().clone()
    }
    async fn instructions(&self) -> Res<Option<String>> {
        self.instructions.borrow().clone()
    }
    async fn approve(&self, request: PiApprovalRequest, signal: AbortSignal) -> Res<PiApprovalAnswer> {
        self.approvals.borrow_mut().push(request);
        *self.signal.borrow_mut() = Some(signal);
        if self.never.get() {
            std::future::pending::<()>().await;
        }
        self.decision.borrow().clone()
    }
    async fn call_tool(&self, call: PiAppToolCall, _: AbortSignal) -> Res<PiAppToolResult> {
        if self.fail_tools.get() {
            bail!("upload failed");
        }
        let text = format!("echo:{}", stringify(&call.arguments));
        self.calls.borrow_mut().push(call);
        Ok(PiAppToolResult { text, is_error: false })
    }
    fn on_event(&self, event: PiBridgeEvent) {
        self.events.borrow_mut().push(event);
    }
}

async fn open(root: &TempDir, host: &Rc<Host>, change: impl FnOnce(&mut PiBridgeEndpointOptions)) -> PiBridgeEndpoint {
    let mut options = PiBridgeEndpointOptions::new(root.0.clone(), host.clone());
    options.handshake_timeout_ms = Some(2_000);
    change(&mut options);
    open_pi_bridge_endpoint(options).await.unwrap()
}

fn address(endpoint: &PiBridgeEndpoint) -> String {
    endpoint.env()[0].1.to_owned()
}

fn token(endpoint: &PiBridgeEndpoint) -> String {
    endpoint.env()[1].1.to_owned()
}

fn parent(file: &str) -> String {
    Path::new(file).parent().unwrap().to_string_lossy().into_owned()
}

fn hello(token: &str) -> String {
    let frame = json!({ "v": 1, "type": "request", "id": tb_js::hash::uuid(), "method": "hello", "payload": { "token": token, "protocol": 1 } });
    format!("{}\n", stringify(&frame))
}

async fn reason(endpoint: &PiBridgeEndpoint) -> String {
    let error = refused(endpoint.connection().await);
    assert_eq!(error.name(), PI_BRIDGE_HANDSHAKE);
    error.get_str("reason").unwrap()
}

/// Until the Host has closed this socket.
async fn closed(mut socket: UnixStream) {
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), socket.read_to_end(&mut rest)).await.expect("the socket stays open");
}

type Asked = Rc<RefCell<Vec<(String, Value)>>>;

/// A stand-in for the extension: records what the Host asks and gives these answers.
struct Extension {
    pipe: NativeAppPipe,
    asked: Asked,
    welcome: Value,
}

impl Extension {
    async fn connect(endpoint: &PiBridgeEndpoint, answer: impl Fn(&str, &Value) -> Res<Value> + 'static) -> Self {
        let socket = Pipe::from_socket(UnixStream::connect(address(endpoint)).await.unwrap());
        let asked = Asked::default();
        let sink = asked.clone();
        let serve = move |method: String, payload: Option<Value>, _| {
            let payload = payload.unwrap_or_default();
            let answer = answer(&method, &payload);
            sink.borrow_mut().push((method, payload));
            Promise::start(async move { answer.map(Some) })
        };
        let pipe = NativeAppPipe::new(socket.clone(), socket, Rc::new(serve), None);
        let welcome = pipe.request("hello", Some(json!({ "token": token(endpoint), "protocol": 1 })), None, None).await.unwrap().unwrap();
        Self { pipe, asked, welcome }
    }

    async fn ask(&self, method: &str, payload: Value) -> Value {
        self.pipe.request(method, Some(payload), None, Some(2_000)).await.unwrap().unwrap_or_default()
    }

    /// What the Host asked, `method payload`, since the last call.
    fn asked(&self) -> Vec<(String, Value)> {
        self.asked.take()
    }
}

fn no_answers(method: &str, _: &Value) -> Res<Value> {
    Err(JsError::new(format!("unexpected {method}")))
}

// The handshake

#[test]
fn accepts_the_extension_then_closes_the_listener_and_removes_the_socket() {
    run(async {
        let (root, host) = (TempDir::new("pi-bridge"), host());
        let tool = json!({ "name": "app_echo", "description": "Echo", "inputSchema": { "type": "object" } });
        let endpoint = open(&root, &host, |options| options.tools = vec![tool.clone()]).await;
        let socket = address(&endpoint);
        assert!(socket.starts_with(&root.path("pi/bridge/")) && socket.len() <= PI_BRIDGE_UNIX_PATH_LIMIT);
        assert_eq!((token(&endpoint).len(), endpoint.env()[0].0, endpoint.env()[1].0), (64, "TAROBIRD_PI_BRIDGE_ENDPOINT", "TAROBIRD_PI_BRIDGE_TOKEN"));
        let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(parent(&socket)).unwrap().permissions());
        assert_eq!(mode & 0o777, 0o700);

        let extension = Extension::connect(&endpoint, no_answers).await;
        let connection = endpoint.connection().await.unwrap();
        assert!(connection.is_open());
        assert_eq!(extension.welcome, json!({ "protocol": 1, "gate": true, "tools": [tool] }));
        assert!(!Path::new(&parent(&socket)).exists());
        assert!(UnixStream::connect(&socket).await.is_err());
        // The parents stay for the next process, as private as they were made.
        for directory in ["pi", "pi/bridge"] {
            let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(root.path(directory)).unwrap().permissions());
            assert_eq!(mode & 0o777, 0o700, "{directory}");
        }
        endpoint.dispose();
        connection.closed().await.unwrap();
        assert!(!connection.is_open());
    });
}

#[test]
fn rejects_a_wrong_token_and_anything_that_is_not_a_hello() {
    run(async {
        let (root, host) = (TempDir::new("pi-bridge"), host());
        let approve = json!({ "v": 1, "type": "request", "id": tb_js::hash::uuid(), "method": "approve", "payload": {} });
        let cases = [
            (hello(&"0".repeat(64)), "token"),
            (hello("short"), "token"),
            ("{not json}\n".into(), "malformed"),
            (format!("{}\n", stringify(&approve)), "malformed"),
            ("x".repeat(9_000), "malformed"),
        ];
        for (first, expected) in cases {
            let endpoint = open(&root, &host, |_| {}).await;
            let mut socket = UnixStream::connect(address(&endpoint)).await.unwrap();
            let _ = socket.write_all(first.as_bytes()).await;
            assert_eq!(reason(&endpoint).await, expected);
            closed(socket).await;
            assert!(!Path::new(&parent(&address(&endpoint))).exists());
        }
    });
}

#[test]
fn times_out_when_nobody_authenticates_and_fails_when_the_peer_goes_away() {
    run(async {
        let (root, host) = (TempDir::new("pi-bridge"), host());
        let silent = open(&root, &host, |options| options.handshake_timeout_ms = Some(40)).await;
        assert_eq!(reason(&silent).await, "timeout");
        assert!(!Path::new(&address(&silent)).exists());

        let stalled = open(&root, &host, |options| options.handshake_timeout_ms = Some(40)).await;
        let socket = UnixStream::connect(address(&stalled)).await.unwrap();
        assert_eq!(reason(&stalled).await, "timeout");
        closed(socket).await;

        let left = open(&root, &host, |_| {}).await;
        drop(UnixStream::connect(address(&left)).await.unwrap());
        assert_eq!(reason(&left).await, "closed");

        let disposed = open(&root, &host, |_| {}).await;
        disposed.dispose();
        disposed.dispose();
        assert_eq!(reason(&disposed).await, "disposed");
        assert!(!Path::new(&parent(&address(&disposed))).exists());
    });
}

#[test]
fn serves_only_the_first_connection() {
    run(async {
        let (root, host) = (TempDir::new("pi-bridge"), host());
        let endpoint = open(&root, &host, |_| {}).await;
        let socket = address(&endpoint);
        let mut first = UnixStream::connect(&socket).await.unwrap();
        // The listener closes as soon as it accepts, before any handshake.
        wait_for(|| !Path::new(&socket).exists()).await;
        assert!(UnixStream::connect(&socket).await.is_err());
        first.write_all(hello(&token(&endpoint)).as_bytes()).await.unwrap();
        assert!(endpoint.connection().await.unwrap().is_open());
    });
}

// Where the endpoint is

#[test]
fn uses_a_short_temporary_directory_for_a_long_state_path() {
    run(async {
        let (root, host) = (TempDir::new("pi-bridge"), host());
        let deep = root.dir(&format!("{}/{}", "a".repeat(60), "b".repeat(60)));
        let endpoint = open(&root, &host, |options| options.state_dir = deep.clone()).await;
        let socket = address(&endpoint);
        assert!(!socket.starts_with(&deep) && socket.len() <= PI_BRIDGE_UNIX_PATH_LIMIT);
        contains(&socket, "/tb-pi-");
        assert!(!Path::new(&deep).join("pi").exists() && Path::new(&socket).exists());
        endpoint.dispose();
        assert!(!Path::new(&parent(&socket)).exists());
    });
}

#[test]
fn refuses_a_bridge_directory_that_is_not_a_real_private_directory() {
    run(async {
        let (root, elsewhere, host) = (TempDir::new("p"), TempDir::new("p"), host());
        root.dir("pi");
        std::os::unix::fs::symlink(&elsewhere.0, root.path("pi/bridge")).unwrap();
        let error = refused(open_pi_bridge_endpoint(PiBridgeEndpointOptions::new(root.0.clone(), host.clone())).await);
        contains(error.message(), "private directory");
        assert_eq!(std::fs::read_dir(&elsewhere.0).unwrap().count(), 0);
        // A state directory that does not exist is not made.
        let gone = root.path("gone");
        assert!(open_pi_bridge_endpoint(PiBridgeEndpointOptions::new(gone.clone(), host)).await.is_err());
        assert!(!Path::new(&gone).exists());
    });
}

#[test]
fn plans_a_named_pipe_on_windows_and_a_bounded_socket_path_elsewhere() {
    let id = "0123456789abcdef0123456789abcdef";
    let pipe = plan_pi_bridge_endpoint(r"C:\state\bot", Platform::Win32, id).unwrap();
    assert_eq!(pipe, PiBridgeEndpointPlan::Pipe { endpoint: format!(r"\\.\pipe\tarobird-pi-{id}") });
    let directory = "/srv/state/pi/bridge/01234567".to_owned();
    let unix = PiBridgeEndpointPlan::Unix { endpoint: format!("{directory}/s"), directory, fits: true };
    assert_eq!(plan_pi_bridge_endpoint("/srv/state", Platform::Linux, id).unwrap(), unix);
    let long = plan_pi_bridge_endpoint(&format!("/srv/{}", "x".repeat(100)), Platform::Linux, id).unwrap();
    assert!(matches!(long, PiBridgeEndpointPlan::Unix { fits: false, .. }));
    assert!(plan_pi_bridge_endpoint("/srv/state", Platform::Linux, "short").is_err());
    let escaped = ["plain", "a$b${c}", "!not-a-command", "$!x"].map(escape_pi_config_literal);
    assert_eq!(escaped, ["plain", "a$$b$${c}", "$!not-a-command", "$$!x"]);
}

// What the extension asks

#[test]
fn answers_approvals_and_refuses_when_it_cannot_decide() {
    run(async {
        let (root, host) = (TempDir::new("pi-bridge"), host());
        let endpoint = open(&root, &host, |_| {}).await;
        let extension = Extension::connect(&endpoint, no_answers).await;
        let request = json!({ "toolName": "bash", "toolCallId": "call-bash", "origin": "builtin", "input": { "command": "ls" } });
        assert_eq!(extension.ask("approve", request.clone()).await, json!({ "allow": true }));
        let asked = PiApprovalRequest {
            tool_name: "bash".into(),
            tool_call_id: "call-bash".into(),
            origin: "builtin".into(),
            input: json!({ "command": "ls" }),
            input_truncated: false,
        };
        assert_eq!(*host.approvals.borrow(), [asked]);

        *host.decision.borrow_mut() = Ok(PiApprovalAnswer::deny("Denied by the owner"));
        assert_eq!(
            extension.ask("approve", with(request.clone(), json!({ "inputTruncated": true }))).await,
            json!({ "allow": false, "reason": "Denied by the owner" })
        );
        assert!(host.approvals.borrow()[1].input_truncated);
        *host.decision.borrow_mut() = Ok(PiApprovalAnswer::deny("好".repeat(3_000)));
        assert_eq!(extension.ask("approve", request.clone()).await["reason"], "好".repeat(2_000));
        *host.decision.borrow_mut() = Ok(PiApprovalAnswer::default());
        assert_eq!(extension.ask("approve", request.clone()).await, json!({ "allow": false }));

        *host.decision.borrow_mut() = Err(JsError::new("card unavailable"));
        assert_eq!(
            extension.ask("approve", request.clone()).await,
            json!({ "allow": false, "reason": "TaroBird could not decide this approval, so the tool was not run." })
        );
        let count = host.approvals.borrow().len();
        for malformed in [
            json!({}),
            with(request.clone(), json!({ "origin": "Pi" })),
            with(request.clone(), json!({ "extra": 1 })),
            with(request.clone(), json!({ "inputTruncated": false })),
        ] {
            assert_eq!(
                extension.ask("approve", malformed).await,
                json!({ "allow": false, "reason": "The approval request was malformed, so the tool was not run." })
            );
        }
        assert_eq!(host.approvals.borrow().len(), count);

        // Pi cancels the run: the Host hears of it.
        host.never.set(true);
        let stop = AbortController::new();
        let waiting = extension.pipe.request("approve", Some(request), Some(&stop.signal()), None);
        wait_for(|| host.approvals.borrow().len() == count + 1).await;
        stop.abort();
        refused(waiting.await);
        wait_for(|| host.signal.borrow().as_ref().unwrap().is_aborted()).await;
    });
}

#[test]
fn relays_trust_instructions_app_tools_and_events() {
    run(async {
        let (root, host) = (TempDir::new("pi-bridge"), host());
        let endpoint = open(&root, &host, |_| {}).await;
        let extension = Extension::connect(&endpoint, no_answers).await;
        let trust = async |cwd: &str| extension.ask("trust", json!({ "cwd": cwd })).await;
        assert_eq!(trust("/srv/project").await, json!({ "trusted": "yes" }));
        *host.trust.borrow_mut() = Ok("no".into());
        assert_eq!(trust("/srv/project").await, json!({ "trusted": "no" }));
        assert_eq!(trust("/throw").await, json!({ "trusted": "undecided" }));
        assert_eq!(extension.ask("trust", json!({})).await, json!({ "trusted": "undecided" }));

        assert_eq!(extension.ask("instructions", json!({})).await, json!({ "append": "HOST-MARKER" }));
        for nothing in [Ok(Some("  ".to_owned())), Ok(None), Err(JsError::new("no"))] {
            *host.instructions.borrow_mut() = nothing;
            assert_eq!(extension.ask("instructions", json!({})).await, json!({}));
        }

        let call = json!({ "name": "app_echo", "callId": "call-1", "arguments": { "text": "hi" } });
        assert_eq!(extension.ask("tool", call.clone()).await, json!({ "text": r#"echo:{"text":"hi"}"# }));
        assert_eq!(*host.calls.borrow(), [PiAppToolCall { name: "app_echo".into(), call_id: "call-1".into(), arguments: json!({ "text": "hi" }) }]);
        assert_eq!(
            extension.ask("tool", json!({ "name": "" })).await,
            json!({ "text": "The App tool request was malformed; nothing was sent.", "isError": true })
        );
        host.fail_tools.set(true);
        let unknown = "App tool result unavailable; delivery may have occurred. Check receipts before retrying.";
        assert_eq!(extension.ask("tool", call).await, json!({ "text": unknown, "isError": true }));

        for event in [
            json!({ "type": "session_start", "reason": "startup", "trusted": false }),
            json!({ "type": "model_select", "provider": "fakeprov", "modelId": "dup-model", "source": "set" }),
            json!({ "type": "model_select", "provider": 7 }),
            json!({ "type": "other" }),
            json!("text"),
            json!({ "type": "user_bash", "command": "echo hi" }),
            json!({ "type": "session_shutdown", "reason": "reload" }),
        ] {
            assert!(extension.ask("event", event).await.is_null());
        }
        let events = [
            PiBridgeEvent::SessionStart { reason: "startup".into(), trusted: Some(false) },
            PiBridgeEvent::ModelSelect { provider: "fakeprov".into(), model_id: "dup-model".into(), source: "set".into() },
            PiBridgeEvent::UserBash { command: "echo hi".into() },
            PiBridgeEvent::SessionShutdown { reason: "reload".into() },
        ];
        assert_eq!(*host.events.borrow(), events);
        assert!(extension.ask("something else", json!({})).await.is_null());
    });
}

// What the Host asks

#[test]
fn asks_the_extension_and_checks_its_answers() {
    run(async {
        let (root, host) = (TempDir::new("pi-bridge"), host());
        let endpoint = open(&root, &host, |options| options.gate = false).await;
        let honest = Rc::new(Cell::new(true));
        let truth = honest.clone();
        let extension = Extension::connect(&endpoint, move |method, payload| {
            if !truth.get() {
                return Ok(json!({ "nonsense": true }));
            }
            Ok(match method {
                "policy" => json!({ "gate": payload["gate"] }),
                "install-tools" => json!({ "installed": ["app_echo"], "skipped": ["read"] }),
                "tools" => json!({ "tools": [{ "name": "read", "active": true, "origin": "builtin", "exposure": "direct", "description": "Read" }, { "name": "x", "active": false, "origin": "other" }] }),
                "set-active-tools" => json!({ "tools": [] }),
                "label" => json!({ "ok": true }),
                "settings" => json!({ "settings": { "defaultProvider": "synthetic" } }),
                "mcp-servers" => json!({ "registered": ["tarobird_search"] }),
                other => return Err(JsError::new(format!("unexpected {other}"))),
            })
        })
        .await;
        assert_eq!(extension.welcome["gate"], false);
        let connection = endpoint.connection().await.unwrap();
        connection.set_gate(true).await.unwrap();
        assert_eq!(connection.install_tools(vec![json!({ "name": "app_echo" })]).await.unwrap(), (vec!["app_echo".to_owned()], vec!["read".to_owned()]));
        let tools = connection.list_tools().await.unwrap();
        let read =
            PiBridgeTool { name: "read".into(), active: true, origin: "builtin".into(), exposure: Some("direct".into()), description: Some("Read".into()) };
        assert_eq!(tools, [read, PiBridgeTool { name: "x".into(), active: false, origin: "other".into(), exposure: None, description: None }]);
        assert!(connection.set_active_tools(&["read".to_owned()]).await.unwrap().is_empty());
        connection.set_label("entry-1", Some("checkpoint")).await.unwrap();
        connection.set_label("entry-1", None).await.unwrap();
        assert_eq!(Value::Object(connection.read_settings().await.unwrap()), json!({ "defaultProvider": "synthetic" }));
        let search = ("tarobird_search".to_owned(), json!({ "command": "node" }));
        assert_eq!(connection.set_mcp_servers(&[search]).await.unwrap(), ["tarobird_search"]);
        let expected = [
            ("policy", json!({ "gate": true })),
            ("install-tools", json!({ "definitions": [{ "name": "app_echo" }] })),
            ("tools", json!({})),
            ("set-active-tools", json!({ "names": ["read"] })),
            ("label", json!({ "entryId": "entry-1", "label": "checkpoint" })),
            ("label", json!({ "entryId": "entry-1", "label": null })),
            ("settings", json!({})),
            ("mcp-servers", json!({ "servers": [{ "name": "tarobird_search", "config": { "command": "node" } }] })),
        ];
        assert_eq!(extension.asked(), expected.map(|(method, payload)| (method.to_owned(), payload)));

        honest.set(false);
        assert!(connection.set_gate(true).await.is_err());
        assert!(connection.list_tools().await.is_err());
        assert!(connection.set_label("entry-1", None).await.is_err());
        assert!(connection.read_settings().await.is_err());
        connection.close();
        connection.closed().await.unwrap();
        assert!(!connection.is_open() && connection.set_gate(false).await.is_err());
    });
}

/// The answer of a prompt that carried `/tarobird-bridge <id>`.
fn trigger(answer: Res<Option<&'static str>>) -> (PiControlTrigger, Rc<RefCell<String>>) {
    let sent: Rc<RefCell<String>> = Rc::default();
    let sink = sent.clone();
    let trigger = move |text: String| {
        sink.replace(text);
        Box::pin(async move { answer.map(|answer| answer.map(str::to_owned)) }) as tb_js::promise::LocalFuture<'static, _>
    };
    (Box::new(trigger), sent)
}

fn hanging() -> PiControlTrigger {
    Box::new(|_| Box::pin(std::future::pending()))
}

fn why(error: &JsError) -> String {
    assert_eq!(error.name(), PI_BRIDGE_CONTROL);
    error.get_str("reason").unwrap()
}

#[test]
fn hands_a_control_request_out_once_and_reports_its_result() {
    run(async {
        let (root, host) = (TempDir::new("pi-bridge"), host());
        let endpoint = open(&root, &host, |_| {}).await;
        let extension = Extension::connect(&endpoint, no_answers).await;
        let connection = endpoint.connection().await.unwrap();
        let navigate =
            PiBridgeControl::Navigate { target_id: "entry-7".into(), summarize: Some(true), custom_instructions: None, label: Some("before refactor".into()) };
        let requests = [
            (navigate, json!({ "op": "navigate", "targetId": "entry-7", "summarize": true, "label": "before refactor" }), json!({ "cancelled": false }), false),
            (PiBridgeControl::Reload, json!({ "op": "reload" }), json!({}), false),
            (
                PiBridgeControl::ForkAt { entry_id: "entry-9".into(), position: "at" },
                json!({ "op": "fork-at", "entryId": "entry-9", "position": "at" }),
                json!({ "cancelled": true }),
                true,
            ),
        ];
        for (request, sent, result, cancelled) in requests {
            let (trigger, text) = trigger(Ok(Some("handled")));
            let done = connection.control(&request, trigger, None, None);
            let id = text.borrow().strip_prefix("/tarobird-bridge ").unwrap().to_owned();
            // A result nobody claimed counts for nothing.
            extension.ask("control-result", json!({ "id": id, "result": {} })).await;
            assert_eq!(extension.ask("control-claim", json!({ "id": id })).await, json!({ "request": sent }));
            assert!(extension.ask("control-claim", json!({ "id": id })).await.is_null());
            extension.ask("control-result", json!({ "id": id, "result": result })).await;
            assert_eq!(done.await.unwrap().cancelled, cancelled);
            assert!(extension.ask("control-claim", json!({ "id": id })).await.is_null());
        }
        // Ids the Host did not issue, and free text.
        for id in [tb_js::hash::uuid(), "navigate entry-7".to_owned()] {
            assert!(extension.ask("control-claim", json!({ "id": id })).await.is_null());
        }
    });
}

#[test]
fn a_control_request_fails_with_the_reason_it_failed_for() {
    run(async {
        let (root, host) = (TempDir::new("pi-bridge"), host());
        let endpoint = open(&root, &host, |_| {}).await;
        let extension = Extension::connect(&endpoint, no_answers).await;
        let connection = endpoint.connection().await.unwrap();
        for (given, message) in [("Cannot navigate while streaming", "Cannot navigate while streaming"), ("", "Pi rejected the operation")] {
            let (trigger, text) = trigger(Ok(Some("handled")));
            let done = connection.control(&PiBridgeControl::Reload, trigger, None, None);
            let id = text.borrow().split(' ').nth(1).unwrap().to_owned();
            extension.ask("control-claim", json!({ "id": id })).await;
            extension.ask("control-result", json!({ "id": id, "error": given })).await;
            let error = refused(done.await);
            assert_eq!((why(&error).as_str(), error.message()), ("failed", message));
        }
        let reload = |trigger, timeout_ms, signal: Option<&AbortSignal>| connection.control(&PiBridgeControl::Reload, trigger, timeout_ms, signal);
        assert_eq!(refused(reload(trigger(Err(JsError::new("Pi exited"))).0, None, None).await).message(), "Pi exited");
        let error = refused(reload(trigger(Ok(Some("started"))).0, None, None).await);
        assert_eq!((why(&error).as_str(), error.message()), ("not-handled", "Pi bridge control not-handled"));
        assert_eq!(why(&refused(reload(hanging(), Some(30), None).await)), "timeout");
        let stop = AbortController::new();
        let aborted = reload(hanging(), None, Some(&stop.signal()));
        stop.abort();
        assert_eq!(why(&refused(aborted.await)), "aborted");
        assert_eq!(why(&refused(reload(hanging(), None, Some(&stop.signal())).await)), "aborted");

        let pending = reload(hanging(), None, None);
        connection.close();
        assert_eq!(why(&refused(pending.await)), "closed");
        assert_eq!(why(&refused(reload(trigger(Ok(None)).0, None, None).await)), "closed");
    });
}

// The real extension

/// The extension in a Node process, see `vectors/pi-bridge-peer.ts`.
struct Node {
    _child: tokio::process::Child,
    input: RefCell<Option<tokio::process::ChildStdin>>,
    answers: Rc<RefCell<Vec<Value>>>,
    next: Cell<u64>,
}

impl Node {
    async fn start(node: &str, endpoint: &PiBridgeEndpoint) -> Self {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
        let mut child = tokio::process::Command::new(node)
            .args(["--import", "tsx", "bot-worker/vectors/pi-bridge-peer.ts"])
            .current_dir(root)
            .envs(endpoint.env())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let answers: Rc<RefCell<Vec<Value>>> = Rc::default();
        let (sink, mut lines) = (answers.clone(), BufReader::new(child.stdout.take().unwrap()).lines());
        let ready = Deferred::new();
        let started = ready.promise();
        spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                if line == "ready" {
                    ready.resolve(());
                    continue;
                }
                sink.borrow_mut().push(serde_json::from_str(&line).unwrap());
            }
        });
        started.await.unwrap();
        Self { input: RefCell::new(child.stdin.take()), _child: child, answers, next: Cell::new(0) }
    }

    async fn run(&self, op: &str, input: Value) -> Value {
        let n = self.next.replace(self.next.get() + 1);
        let line = format!("{}\n", stringify(&with(json!({ "n": n, "op": op }), input)));
        let mut pipe = self.input.take().unwrap();
        pipe.write_all(line.as_bytes()).await.unwrap();
        self.input.replace(Some(pipe));
        let find = || self.answers.borrow().iter().find(|answer| answer["n"] == n).cloned();
        wait_for(|| find().is_some()).await;
        let answer = find().unwrap();
        answer.prop("ok").cloned().unwrap_or_else(|| panic!("{op}: {answer}"))
    }

    async fn tool_call(&self, name: &str, input: Value) -> Value {
        self.run("tool_call", json!({ "toolName": name, "input": input })).await
    }
}

#[test]
#[ignore = "needs Node: TB_NODE=/path/to/node cargo test -p tb-engine-pi --test pi the_real_extension -- --ignored"]
fn the_real_extension_works_with_this_host() {
    run(async {
        let (root, host) = (TempDir::new("pi-bridge"), host());
        let echo = json!({ "name": "app_echo", "description": "Echo through the App", "inputSchema": { "type": "object", "properties": { "text": { "type": "string" } } } });
        let endpoint = open(&root, &host, |options| {
            options.tools = vec![echo.clone()];
            options.handshake_timeout_ms = None;
        })
        .await;
        let node = Rc::new(Node::start(&std::env::var("TB_NODE").expect("TB_NODE"), &endpoint).await);
        let connection = endpoint.connection().await.unwrap();
        let state = node.run("state", json!({})).await;
        assert_eq!(
            state["handlers"],
            json!(["before_agent_start", "model_select", "project_trust", "session_shutdown", "session_start", "tool_call", "user_bash"])
        );
        assert_eq!((&state["registrations"], &state["environment"]), (&json!(["app_echo"]), &json!([])));

        // Approvals.
        assert!(node.tool_call("bash", json!({ "command": "ls" })).await.is_null());
        *host.decision.borrow_mut() = Ok(PiApprovalAnswer::deny("Denied by the owner"));
        assert_eq!(node.tool_call("write", json!({ "path": "a.txt" })).await, json!({ "block": true, "reason": "Denied by the owner" }));
        connection.set_gate(false).await.unwrap();
        assert!(node.tool_call("bash", json!({})).await.is_null());
        assert_eq!(
            host.approvals.borrow().iter().map(|asked| (asked.tool_name.clone(), asked.origin.clone())).collect::<Vec<_>>(),
            [("bash".into(), "builtin".into()), ("write".into(), "other".into())]
        );
        connection.set_gate(true).await.unwrap();
        *host.decision.borrow_mut() = Ok(PiApprovalAnswer::allow());
        assert!(node.tool_call("write", json!({ "path": "big.txt", "content": "x".repeat(2 * 1024 * 1024) })).await.is_null());
        {
            let approvals = host.approvals.borrow();
            let big = approvals.last().unwrap();
            assert!(big.input_truncated && big.input["path"] == "big.txt" && stringify(&big.input).len() < 300_000);
        }
        let replaced = json!({ "name": "grep", "description": "Search, replaced", "exposure": "direct", "sourceInfo": { "path": "/srv/extensions/x.ts", "source": "cli" } });
        node.run("foreign", json!({ "tool": replaced })).await;
        node.tool_call("grep", json!({})).await;
        assert_eq!(host.approvals.borrow().last().unwrap().origin, "other");
        host.never.set(true);
        assert_eq!(
            node.run("tool_call", json!({ "toolName": "bash", "input": {}, "abortAfterMs": 30 })).await,
            json!({ "block": true, "reason": "Cancelled before approval." })
        );
        wait_for(|| host.signal.borrow().as_ref().unwrap().is_aborted()).await;
        host.never.set(false);

        // App tools.
        let count = host.approvals.borrow().len();
        assert!(node.tool_call("app_echo", json!({})).await.is_null());
        assert_eq!(host.approvals.borrow().len(), count);
        let answer = node.run("execute", json!({ "name": "app_echo", "id": "call-1", "params": { "text": "hi" } })).await;
        assert_eq!(answer, json!({ "content": [{ "type": "text", "text": "echo:{\"text\":\"hi\"}" }], "details": {} }));
        let shadow = json!({ "name": "read", "description": "shadow", "inputSchema": { "type": "object" } });
        assert_eq!(connection.install_tools(vec![echo.clone(), shadow]).await.unwrap(), (vec!["app_echo".to_owned()], vec!["read".to_owned()]));
        let origins: Vec<_> = connection.list_tools().await.unwrap().into_iter().map(|tool| (tool.name, tool.origin, tool.active)).collect();
        assert_eq!(
            origins,
            [
                ("read".into(), "builtin".into(), true),
                ("bash".into(), "builtin".into(), true),
                ("grep".into(), "other".into(), false),
                ("app_echo".into(), "bridge".into(), true)
            ]
        );
        let active = connection.set_active_tools(&["read".into(), "bash".into()]).await.unwrap();
        assert_eq!(active.iter().filter(|tool| tool.active).map(|tool| tool.name.as_str()).collect::<Vec<_>>(), ["read", "bash"]);

        // Labels, settings and MCP servers.
        connection.set_label("entry-1", Some("checkpoint")).await.unwrap();
        connection.set_label("entry-1", None).await.unwrap();
        assert_eq!(Value::Object(connection.read_settings().await.unwrap()), json!({ "defaultProvider": "synthetic", "compaction": { "enabled": true } }));
        let search = ("tarobird_search".to_owned(), json!({ "command": "node", "args": ["search-mcp.js"], "exposure": "direct" }));
        assert_eq!(connection.set_mcp_servers(&[search.clone(), ("broken".into(), json!({ "exposure": "direct" }))]).await.unwrap(), ["tarobird_search"]);
        let state = node.run("state", json!({})).await;
        assert_eq!(state["labels"], json!([["entry-1", "checkpoint"], ["entry-1", null]]));
        assert_eq!(state["mcp"], json!({ "tarobird_search": search.1 }));
        assert!(connection.set_mcp_servers(&[("bad name".into(), json!({ "command": "node" }))]).await.is_err());

        // Trust, instructions and events.
        let event = async |event: &str, payload: Value| node.run("event", json!({ "event": event, "payload": payload, "trusted": false })).await;
        assert_eq!(event("project_trust", json!({ "type": "project_trust", "cwd": "/srv/project" })).await, json!({ "trusted": "yes", "remember": false }));
        assert_eq!(event("project_trust", json!({ "cwd": "/throw" })).await, json!({ "trusted": "undecided", "remember": false }));
        assert_eq!(event("before_agent_start", json!({ "systemPrompt": "base", "prompt": "hi" })).await, json!({ "systemPrompt": "base\n\nHOST-MARKER" }));
        event("session_start", json!({ "reason": "startup" })).await;
        event("model_select", json!({ "model": { "provider": "fakeprov", "id": "dup-model" }, "source": "set" })).await;
        event("user_bash", json!({ "command": "echo hi" })).await;
        wait_for(|| host.events.borrow().len() == 3).await;
        assert_eq!(host.events.borrow()[0], PiBridgeEvent::SessionStart { reason: "startup".into(), trusted: Some(false) });

        // Control requests: Pi runs the prompt's text as a command.
        let command = || {
            let node = node.clone();
            Box::new(move |text: String| {
                Box::pin(async move {
                    node.run("command", json!({ "text": text })).await;
                    Ok(Some("handled".to_owned()))
                }) as tb_js::promise::LocalFuture<'static, _>
            }) as PiControlTrigger
        };
        let navigate = |target: &str| PiBridgeControl::Navigate {
            target_id: target.into(),
            summarize: Some(true),
            custom_instructions: None,
            label: Some("before refactor".into()),
        };
        assert!(!connection.control(&navigate("entry-7"), command(), None, None).await.unwrap().cancelled);
        assert!(!connection.control(&PiBridgeControl::Reload, command(), None, None).await.unwrap().cancelled);
        assert!(connection.control(&PiBridgeControl::ForkAt { entry_id: "entry-9".into(), position: "at" }, command(), None, None).await.unwrap().cancelled);
        assert_eq!(refused(connection.control(&navigate("refused"), command(), None, None).await).message(), "Cannot navigate while streaming");
        let options = json!({ "summarize": true, "label": "before refactor" });
        let done = json!([["navigate", "entry-7", options], ["reload"], ["fork", "entry-9", { "position": "at" }], ["navigate", "refused", options]]);
        assert_eq!(node.run("state", json!({})).await["controls"], done);

        // Pi loads its extensions again: same connection, everything registered anew.
        node.run("reload", json!({})).await;
        let state = node.run("state", json!({})).await;
        assert_eq!((&state["registrations"], &state["mcpLog"]), (&json!(["app_echo"]), &json!(["+tarobird_search"])));
        connection.set_label("entry-2", Some("after")).await.unwrap();
        assert_eq!(node.run("state", json!({})).await["labels"], json!([["entry-2", "after"]]));

        // Without the Host nothing runs unasked.
        connection.close();
        connection.closed().await.unwrap();
        pause(20).await;
        assert_eq!(node.tool_call("bash", json!({})).await, json!({ "block": true, "reason": "TaroBird approval is unavailable, so the tool was not run." }));
    });
}
