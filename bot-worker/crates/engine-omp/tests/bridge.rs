//! The approval bridge: `tests/omp-rpc-adapter.test.ts` (Bug #1, Fable 5 #5a)
//! and the private socket itself. `Extension` plays the JavaScript extension
//! inside OMP.
#![cfg(unix)]
mod common;

use common::*;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::rc::Rc;
use tb_engine_api::*;
use tb_engine_kit::Pipe;
use tb_engine_omp::omp_bridge_extension::OmpBridgeToolOrigin;
use tb_engine_omp::omp_bridge_host::*;
use tb_engine_omp::omp_rpc_adapter::{OmpRpcAdapter, OmpRpcAdapterOptions, OpenOmpBridgeFn};
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::{Deferred, Value, json, obj};

const ENDPOINT: &str = "TAROBIRD_OMP_BRIDGE_ENDPOINT";
const TOKEN: &str = "TAROBIRD_OMP_BRIDGE_TOKEN";

struct Extension {
    pipe: Pipe,
    gate: Cell<bool>,
    host_tools: RefCell<HashSet<String>>,
    pending: RefCell<HashMap<String, Deferred<Value>>>,
    hello: Deferred<Value>,
    policies: Cell<usize>,
}

impl Extension {
    async fn socket(endpoint: &OmpBridgeEndpoint) -> Pipe {
        Pipe::from_socket(tokio::net::UnixStream::connect(endpoint.env().get(ENDPOINT).unwrap()).await.unwrap())
    }

    async fn connect(endpoint: &OmpBridgeEndpoint) -> Rc<Self> {
        let extension = Rc::new(Self {
            pipe: Self::socket(endpoint).await,
            gate: Cell::new(true),
            host_tools: RefCell::default(),
            pending: RefCell::default(),
            hello: Deferred::new(),
            policies: Cell::new(0),
        });
        let (me, buffer) = (extension.clone(), RefCell::new(String::new()));
        extension.pipe.on_data(move |chunk| {
            buffer.borrow_mut().push_str(std::str::from_utf8(chunk).unwrap());
            loop {
                let line = {
                    let mut buffer = buffer.borrow_mut();
                    let Some(end) = buffer.find('\n') else { break };
                    buffer.drain(..=end).collect::<String>()
                };
                me.receive(&parse(&line).unwrap());
            }
        });
        let hello = extension.request("hello", json!({ "token": endpoint.env().get(TOKEN).unwrap(), "protocol": 1 }));
        let reply = hello.promise().await.unwrap();
        extension.adopt(&reply["result"]);
        extension.hello.resolve(reply);
        extension
    }

    fn adopt(&self, policy: &Value) {
        self.gate.set(policy["gate"] != false);
        if let Some(tools) = policy.arr_prop("hostTools") {
            *self.host_tools.borrow_mut() = tools.iter().filter_map(Value::as_str).map(str::to_owned).collect();
        }
    }

    fn receive(&self, frame: &Value) {
        let id = text(frame, "id").to_owned();
        match text(frame, "type") {
            "response" => {
                let waiting = self.pending.borrow_mut().remove(&id);
                if let Some(waiting) = waiting {
                    waiting.resolve(frame.clone());
                }
            }
            "request" => {
                assert_eq!(frame["method"], "policy");
                self.adopt(&frame["payload"]);
                self.policies.set(self.policies.get() + 1);
                self.write(json!({ "v": 1, "type": "response", "id": id, "result": { "gate": self.gate.get() } }));
            }
            _ => {}
        }
    }

    fn write(&self, frame: Value) {
        drop(self.pipe.write(stringify(&frame) + "\n"));
    }

    fn request(&self, method: &str, payload: Value) -> Deferred<Value> {
        let (id, waiting) = (tb_js::hash::uuid(), Deferred::new());
        self.pending.borrow_mut().insert(id.clone(), waiting.clone());
        self.write(json!({ "v": 1, "type": "request", "id": id, "method": method, "payload": payload }));
        waiting
    }

    /// Whether the tool is blocked.
    async fn tool_call(&self, tool: &str, origin: &str) -> bool {
        if !self.gate.get() || self.host_tools.borrow().contains(tool) {
            return false;
        }
        let payload = json!({ "toolName": tool, "toolCallId": "", "origin": origin, "input": { "command": "echo 1" } });
        let reply = self.request("approve", payload).promise().await.unwrap();
        reply["result"]["allow"] != true
    }
}

/// Opens the real endpoint and connects an extension to it, as OMP does when
/// it loads the one named on its command line.
fn loaded_extension() -> (OpenOmpBridgeFn, Rc<RefCell<Option<Rc<Extension>>>>) {
    let loaded: Rc<RefCell<Option<Rc<Extension>>>> = Rc::default();
    let slot = loaded.clone();
    let open: OpenOmpBridgeFn = Rc::new(move |input| {
        let slot = slot.clone();
        Box::pin(async move {
            let endpoint = open_omp_bridge_endpoint(input).await?;
            let connecting = endpoint.clone();
            tb_js::spawn(async move {
                let extension = Extension::connect(&connecting).await;
                *slot.borrow_mut() = Some(extension);
            });
            Ok(endpoint)
        })
    });
    (open, loaded)
}

/// An OMP that calls these tools during a prompt and answers with a JSON list
/// of `true` for the blocked ones.
fn tool_user(dir: &TempDir, calls: &'static [(&'static str, &'static str)]) -> (OmpRpcAdapter, Spawned, Rc<RefCell<Option<Rc<Extension>>>>) {
    let (open, loaded) = loaded_extension();
    let extension = loaded.clone();
    let options = OmpRpcAdapterOptions {
        config_path: Some(dir.path("config.json")),
        bridge_extension_path: Some(Some("/synthetic/omp-bridge-extension.js".into())),
        open_bridge_fn: Some(open),
        ..options(dir)
    };
    let (adapter, spawned) = scripted(options, move |cmd, omp| {
        if kind(cmd) != "prompt" {
            return false;
        }
        omp.reply_empty(cmd);
        let (extension, cmd, omp) = (extension.borrow().clone().unwrap(), cmd.clone(), omp.clone());
        tb_js::spawn(async move {
            let mut blocked = Vec::new();
            for (tool, origin) in calls {
                blocked.push(extension.tool_call(tool, origin).await);
            }
            omp.answer(&stringify(&blocked));
            omp.finish(&cmd, true);
            omp.send(json!({ "type": "session_settled" }));
        });
        true
    });
    (adapter, spawned, loaded)
}

#[test]
fn normal_approval_mode_is_closed_without_a_bridge() {
    run(async {
        let dir = TempDir::new();
        let config_path = dir.config(json!({ "engine": "omp", "approvalMode": "normal" }));
        let options = OmpRpcAdapterOptions { config_path: Some(config_path), bridge_extension_path: Some(None), ..options(&dir) };
        let (adapter, spawned) = scripted(options, finish_prompt);
        let refused = error(adapter.send_user_message("conv-nb", message("run bash")).await);
        assert!(refused.message().to_lowercase().contains("approval bridge"), "{}", refused.message());
        assert!(!spawned.processes.borrow().iter().any(|omp| omp.received_types().contains(&"prompt".into())));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn normal_approval_mode_asks_through_the_bridge_and_remembers_a_session_grant() {
    run(async {
        let dir = TempDir::new();
        dir.config(json!({ "engine": "omp", "approvalMode": "normal" }));
        let (adapter, spawned, loaded) =
            tool_user(&dir, &[("read", "builtin"), ("bash", "builtin"), ("bash", "builtin"), ("bash", "builtin"), ("bash", "builtin")]);
        let (asked, count) = (Rc::new(RefCell::new(Vec::new())), Cell::new(0));
        let list = asked.clone();
        let on_approval_request = approvals(move |request| {
            assert_eq!((request.engine, request.session_id.as_deref()), (Engine::Omp, Some("conv-gated")));
            list.borrow_mut().push(request.tool_name);
            count.set(count.get() + 1);
            match count.get() {
                1 => ApprovalDecision::Deny,
                2 => allow(None),
                3 => ApprovalDecision::Allow { session: true, updated_input: None, on_answer_progress: None },
                _ => ApprovalDecision::Deny,
            }
        });
        let input = || UserMessageInput { on_approval_request: Some(on_approval_request.clone()), ..message("run tools") };
        let answer = adapter.send_user_message("conv-gated", input()).await.unwrap().text;
        // read is harmless; bash: refused, allowed once, allowed for the session, not asked again.
        assert_eq!(answer, "[false,true,false,false,false]");
        assert_eq!(*asked.borrow(), ["bash", "bash", "bash"]);
        assert!(spawned.args.borrow()[0].windows(2).any(|pair| pair == ["--extension", "/synthetic/omp-bridge-extension.js"]));
        let env = spawned.envs.borrow()[0].clone();
        assert!([ENDPOINT, TOKEN].iter().all(|name| env.iter().any(|(key, value)| key == name && !value.is_empty())));

        // In bypass mode the gate opens and nothing is asked.
        dir.config(json!({ "engine": "omp", "approvalMode": "bypass" }));
        assert_eq!(adapter.send_user_message("conv-gated", input()).await.unwrap().text, "[false,false,false,false,false]");
        assert_eq!(asked.borrow().len(), 3);
        assert!(!loaded.borrow().as_ref().unwrap().gate.get());
        adapter.destroy().await.unwrap();
        assert!(!std::fs::exists(dir.path("omp/bridge")).unwrap() || std::fs::read_dir(dir.path("omp/bridge")).unwrap().next().is_none());
    });
}

#[test]
fn only_verified_builtin_tools_are_allowed_unasked_and_grants_belong_to_one_origin() {
    run(async {
        let dir = TempDir::new();
        dir.config(json!({ "engine": "omp", "approvalMode": "normal" }));
        let (adapter, _, _) = tool_user(
            &dir,
            &[("read", "builtin"), ("grep", "other"), ("ls", "other"), ("read", "other"), ("bash", "builtin"), ("bash", "builtin"), ("bash", "other")],
        );
        let asked = Rc::new(RefCell::new(Vec::new()));
        let list = asked.clone();
        let on_approval_request = approvals(move |request| {
            let first_bash = request.tool_name == "bash" && !list.borrow().contains(&"bash".to_owned());
            list.borrow_mut().push(request.tool_name);
            if first_bash { ApprovalDecision::Allow { session: true, updated_input: None, on_answer_progress: None } } else { ApprovalDecision::Deny }
        });
        let input = UserMessageInput { on_approval_request: Some(on_approval_request), ..message("check origins") };
        assert_eq!(adapter.send_user_message("conv-origin", input).await.unwrap().text, "[false,true,true,true,false,false,true]");
        assert_eq!(*asked.borrow(), ["grep", "ls", "read", "bash", "bash"]);
        adapter.destroy().await.unwrap();
    });
}

fn input(dir: &TempDir) -> OpenOmpBridge {
    OpenOmpBridge { state_dir: dir.text(), ..Default::default() }
}

fn bridge_entries(dir: &TempDir) -> usize {
    std::fs::read_dir(dir.path("omp/bridge")).unwrap().count()
}

#[test]
fn the_socket_lives_in_a_private_directory_until_the_first_connection() {
    run(async {
        let dir = TempDir::new();
        let endpoint =
            open_omp_bridge_endpoint(OpenOmpBridge { initial_gate: Some(false), initial_host_tools: vec!["send_file".into()], ..input(&dir) }).await.unwrap();
        let socket = endpoint.env().get(ENDPOINT).unwrap().to_owned();
        let folder = std::path::Path::new(&socket).parent().unwrap().to_owned();
        assert_eq!(folder.parent().unwrap(), std::path::Path::new(&dir.path("omp/bridge")));
        assert_eq!((folder.file_name().unwrap().len(), endpoint.env().get(TOKEN).unwrap().len()), (8, 64));
        assert_eq!(std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700);
        let extension = Extension::connect(&endpoint).await;
        let hello = extension.hello.promise().await.unwrap();
        assert_eq!(hello["result"], json!({ "protocol": 1, "gate": false, "hostTools": ["send_file"] }));
        assert_eq!(bridge_entries(&dir), 0);
        let connection = endpoint.connection().await.unwrap();
        assert!(connection.is_open());
        connection.set_policy(true, Some(vec!["a".into(), "b".into()])).await.unwrap();
        assert!(extension.gate.get() && extension.host_tools.borrow().len() == 2);
        // Without a list the tools stay.
        connection.set_policy(false, None).await.unwrap();
        assert!(!extension.gate.get() && extension.host_tools.borrow().len() == 2);
        endpoint.dispose();
        connection.closed().await.unwrap();
        assert!(!connection.is_open());
        extension.pipe.closed().await.unwrap();
    });
}

#[test]
fn a_wrong_first_line_a_timeout_and_a_disposal_fail_the_handshake() {
    run(async {
        let dir = TempDir::new();
        let hello =
            |token: &str| json!({ "v": 1, "type": "request", "id": tb_js::hash::uuid(), "method": "hello", "payload": { "token": token, "protocol": 1 } });
        for (line, reason) in [
            (stringify(&hello("wrong")), "token"),
            (stringify(&with(hello("x"), json!({ "extra": 1 }))), "malformed"),
            ("{".into(), "malformed"),
            ("x".repeat(9000), "malformed"),
        ] {
            let endpoint = open_omp_bridge_endpoint(input(&dir)).await.unwrap();
            let socket = Extension::socket(&endpoint).await;
            socket.write(line + "\n");
            fails_with(endpoint.connection().await.map(drop), &format!("omp bridge handshake failed: {reason}"));
            socket.closed().await.unwrap();
            assert_eq!(bridge_entries(&dir), 0);
        }
        let endpoint = open_omp_bridge_endpoint(input(&dir)).await.unwrap();
        Extension::socket(&endpoint).await.destroy();
        fails_with(endpoint.connection().await.map(drop), "omp bridge handshake failed: closed");

        let endpoint = open_omp_bridge_endpoint(OpenOmpBridge { handshake_timeout_ms: Some(15), ..input(&dir) }).await.unwrap();
        fails_with(endpoint.connection().await.map(drop), "omp bridge handshake failed: timeout");
        assert_eq!(bridge_entries(&dir), 0);

        let endpoint = open_omp_bridge_endpoint(input(&dir)).await.unwrap();
        assert_eq!(bridge_entries(&dir), 1);
        endpoint.dispose();
        endpoint.dispose();
        fails_with(endpoint.connection().await.map(drop), "omp bridge handshake failed: disposed");
        assert_eq!(bridge_entries(&dir), 0);
    });
}

#[test]
fn a_long_state_directory_uses_the_temporary_one_and_a_missing_one_fails() {
    run(async {
        let dir = TempDir::new();
        let long = dir.dir(&"d".repeat(120));
        let endpoint = open_omp_bridge_endpoint(OpenOmpBridge { state_dir: long.clone(), tmp_dir: Some("/tmp".into()), ..Default::default() }).await.unwrap();
        let socket = endpoint.env().get(ENDPOINT).unwrap().to_owned();
        assert!(socket.starts_with("/tmp/tb-omp-") && socket.ends_with("/s"), "{socket}");
        endpoint.dispose();
        assert!(!std::path::Path::new(&socket).parent().unwrap().exists());
        fails_with(
            open_omp_bridge_endpoint(OpenOmpBridge { state_dir: long.clone(), tmp_dir: Some(long), ..Default::default() }).await.map(drop),
            "No directory short enough for the omp bridge socket",
        );
        let missing = OpenOmpBridge { state_dir: format!("/tmp/{}", tb_js::hash::uuid()), ..Default::default() };
        assert!(error(open_omp_bridge_endpoint(missing).await.map(drop)).has_code("ENOENT"));
    });
}

#[test]
fn approval_requests_are_checked_and_can_be_withdrawn() {
    run(async {
        let dir = TempDir::new();
        let (seen, cancelled) = (Rc::new(RefCell::new(Vec::new())), Deferred::<()>::new());
        let (list, withdrawn) = (seen.clone(), cancelled.clone());
        let handler: OmpBridgeHandler = Rc::new(move |request, signal| {
            let (list, withdrawn) = (list.clone(), withdrawn.clone());
            Box::pin(async move {
                list.borrow_mut().push((request.tool_name.clone(), request.origin, request.input_truncated));
                match &*request.tool_name {
                    "yes" => Ok(OmpBridgeDecision { allow: true, reason: None }),
                    "no" => Ok(OmpBridgeDecision { allow: false, reason: Some("x".repeat(2100)) }),
                    "fail" => Err(tb_js::JsError::new("boom")),
                    _ => {
                        signal.cancelled().await;
                        withdrawn.resolve(());
                        Ok(OmpBridgeDecision { allow: false, reason: None })
                    }
                }
            })
        });
        let endpoint = open_omp_bridge_endpoint(OpenOmpBridge { handler: Some(handler), ..input(&dir) }).await.unwrap();
        let extension = Extension::connect(&endpoint).await;
        let ask = async |payload: Value| extension.request("approve", payload).promise().await.unwrap()["result"].clone();
        let request = |tool: &str| json!({ "toolName": tool, "toolCallId": "c1", "origin": "builtin", "input": { "a": 1 } });
        assert_eq!(ask(request("yes")).await, json!({ "allow": true }));
        assert_eq!(ask(with(request("no"), json!({ "inputTruncated": true, "origin": "other" }))).await, json!({ "allow": false, "reason": "x".repeat(2000) }));
        assert_eq!(ask(request("fail")).await, json!({ "allow": false, "reason": "TaroBird could not decide this approval, so the tool was not run." }));
        let malformed = json!({ "allow": false, "reason": "The approval request was malformed, so the tool was not run." });
        for broken in [
            json!({}),
            json!({ "toolName": "yes", "toolCallId": "c1", "origin": "builtin" }),
            with(request("yes"), json!({ "origin": "native" })),
            with(request("yes"), json!({ "more": 1 })),
            json!(null),
        ] {
            assert_eq!(ask(broken).await, malformed);
        }
        assert_eq!(
            *seen.borrow(),
            [
                ("yes".to_owned(), OmpBridgeToolOrigin::Builtin, false),
                ("no".to_owned(), OmpBridgeToolOrigin::Other, true),
                ("fail".to_owned(), OmpBridgeToolOrigin::Builtin, false),
            ]
        );
        drop(extension.request("approve", request("wait")));
        until("the question", || seen.borrow().len() == 4).await;
        let id = extension.pending.borrow().keys().next().unwrap().clone();
        extension.write(obj! { "v": 1, "type": "cancel", "id": id });
        cancelled.promise().await.unwrap();
        endpoint.dispose();
    });
}

#[test]
fn late_bridge_needs_an_acknowledged_policy_for_the_next_turn() {
    run(async {
        let dir = TempDir::new();
        let endpoint = Rc::new(RefCell::new(None));
        let loaded = endpoint.clone();
        let options = OmpRpcAdapterOptions {
            config_path: Some(dir.config(json!({ "engine": "omp", "approvalMode": "bypass" }))),
            bridge_extension_path: Some(Some("/synthetic/omp-bridge-extension.js".into())),
            open_bridge_fn: Some(Rc::new(move |input| {
                let loaded = loaded.clone();
                Box::pin(async move {
                    let opened = open_omp_bridge_endpoint(input).await?;
                    *loaded.borrow_mut() = Some(opened.clone());
                    Ok(opened)
                })
            })),
            ..options(&dir)
        };
        let (adapter, _) = scripted(options, finish_prompt);
        send(&adapter, "s", message("before")).await.unwrap();
        let endpoint = endpoint.take().unwrap();
        let extension = Extension::connect(&endpoint).await;
        assert!(extension.gate.get());
        send(&adapter, "s", message("after")).await.unwrap();
        assert_eq!(extension.policies.get(), 1);
        assert!(!extension.gate.get());
        dir.config(json!({ "engine": "omp", "approvalMode": "normal" }));
        send(&adapter, "s", message("normal")).await.unwrap();
        assert_eq!(extension.policies.get(), 2);
        assert!(extension.gate.get());
        assert!(extension.tool_call("bash", "builtin").await);
        adapter.destroy().await.unwrap();
    });
}
