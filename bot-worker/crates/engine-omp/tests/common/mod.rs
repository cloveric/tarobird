//! Shared by the test files; each uses a part of it. `FakeOmp` plays the `omp`
//! process: no real program is ever started, and no real process is signalled.
#![allow(dead_code, reason = "every test file uses a part of it")]
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tb_engine_api::*;
use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::{ChildProcess, SpawnFn};
use tb_engine_omp::omp_rpc_adapter::{OmpRpcAdapter, OmpRpcAdapterOptions};
use tb_engine_omp::omp_rpc_client::{KillProcessTreeFn, OmpLaunchSpec};
use tb_js::json::{ValueExt, stringify};
use tb_js::{Promise, Res, Value, json, obj};

/// Runs a test on one thread, like the worker.
pub fn run<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async { tokio::time::timeout(Duration::from_secs(60), work).await.expect("the test hangs") })
}

pub async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// `vi.waitFor`
pub async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        sleep(2).await;
    }
}

/// A directory under the system's temporary one, removed at the end.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!("tb-omp-{}", &tb_js::hash::uuid()[..13]));
        std::fs::create_dir_all(&path).unwrap();
        Self(std::fs::canonicalize(path).unwrap())
    }
    pub fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
    pub fn text(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
    pub fn write(&self, name: &str, content: impl AsRef<[u8]>) -> String {
        let path = self.path(name);
        std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }
    pub fn dir(&self, name: &str) -> String {
        std::fs::create_dir_all(self.0.join(name)).unwrap();
        self.path(name)
    }
    pub fn config(&self, config: Value) -> String {
        self.write("config.json", stringify(&config))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn default_state() -> Value {
    json!({
        "model": { "id": "claude-sonnet-4-6", "name": "Claude Sonnet 4.6", "provider": "anthropic", "reasoning": true, "input": ["text"], "contextWindow": 200000, "maxTokens": 16384 },
        "thinkingLevel": "medium",
        "isStreaming": false,
        "isCompacting": false,
        "isSettled": true,
        "hasPendingAsyncWork": false,
        "steeringMode": "one-at-a-time",
        "followUpMode": "one-at-a-time",
        "interruptMode": "immediate",
        "sessionId": "omp-sess-1",
        "sessionFile": "/tmp/omp-sess-1.jsonl",
        "autoCompactionEnabled": true,
        "messageCount": 0,
        "pendingMessageCount": 0,
    })
}

/// `{ ...value, ...changes }`
pub fn with(mut value: Value, changes: Value) -> Value {
    for (key, change) in changes.as_object().unwrap() {
        value.as_object_mut().unwrap().insert(key.clone(), change.clone());
    }
    value
}

thread_local!(static LAST_PID: Cell<u32> = const { Cell::new(1_000_051_514) });

struct Inner {
    child: FakeChild,
    pid: u32,
    received: RefCell<Vec<Value>>,
    killed: Cell<bool>,
}

/// The test's side of an `omp` process.
#[derive(Clone)]
pub struct FakeOmp(Rc<Inner>);

impl FakeOmp {
    pub fn new(on_command: impl Fn(&Value, &FakeOmp) + 'static) -> Self {
        // Above the numbers a system gives out, so nothing done to it reaches a real process.
        Self::with_pid(LAST_PID.replace(LAST_PID.get() + 1) + 1, on_command)
    }

    pub fn with_pid(pid: u32, on_command: impl Fn(&Value, &FakeOmp) + 'static) -> Self {
        let child = FakeChild::new(pid);
        let fake = Self(Rc::new(Inner { child: child.clone(), pid, received: RefCell::default(), killed: Cell::new(false) }));
        let buffer = RefCell::new(Vec::new());
        let me = fake.clone();
        child.stdin().on_data(move |chunk| {
            buffer.borrow_mut().extend_from_slice(chunk);
            loop {
                let line = {
                    let mut buffer = buffer.borrow_mut();
                    let Some(end) = buffer.iter().position(|byte| *byte == b'\n') else { break };
                    buffer.drain(..=end).collect::<Vec<u8>>()
                };
                let command = tb_js::json::parse(std::str::from_utf8(&line).unwrap().trim()).unwrap();
                me.0.received.borrow_mut().push(command.clone());
                on_command(&command, &me);
            }
        });
        let me = fake.clone();
        child.stdin().on_end(move || me.kill());
        let me = fake.clone();
        child.on_kill(move |_| {
            me.kill();
            true
        });
        fake
    }

    pub fn is(&self, other: &FakeOmp) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub fn child(&self) -> ChildProcess {
        self.0.child.child.clone()
    }

    pub fn send(&self, frame: Value) {
        self.raw(&format!("{}\n", stringify(&frame)));
    }

    pub fn raw(&self, text: &str) {
        drop(self.0.child.stdout().write(text.as_bytes().to_vec()));
    }

    pub fn ready(&self) {
        self.send(json!({ "type": "ready", "protocolVersion": 1, "supportedProtocolVersions": [1, 2], "maxFrameBytes": 1048576, "maxReassembledFrameBytes": 67108864 }));
    }

    pub fn reply(&self, command: &Value, data: Value) {
        self.send(json!({ "id": command["id"], "type": "response", "command": command["type"], "success": true, "data": data }));
    }

    pub fn reply_empty(&self, command: &Value) {
        self.send(json!({ "id": command["id"], "type": "response", "command": command["type"], "success": true }));
    }

    pub fn fail(&self, command: &Value, error: &str, code: Option<&str>) {
        self.send(obj! { "id": command["id"], "type": "response", "command": command["type"], "success": false, "error": error, "code" ?: code });
    }

    /// `prompt_result` of a finished turn.
    pub fn finish(&self, command: &Value, agent_invoked: bool) {
        self.send(json!({ "type": "prompt_result", "id": command["id"], "agentInvoked": agent_invoked, "status": "completed", "sessionSettled": true }));
    }

    pub fn answer(&self, text: &str) {
        self.send(json!({ "type": "message_end", "message": { "role": "assistant", "content": [{ "type": "text", "text": text }], "stopReason": "stop" } }));
    }

    pub fn send_chunked(&self, frame: &Value, size: usize) {
        let raw = stringify(frame).into_bytes();
        let chunks: Vec<&[u8]> = raw.chunks(size).collect();
        for (index, part) in chunks.iter().enumerate() {
            self.send(json!({ "type": "rpc_chunk", "chunkId": "rpc-1", "index": index, "count": chunks.len(), "byteLength": raw.len(), "data": tb_js::hash::base64(part) }));
        }
    }

    /// Ends the process: exit code 0, as in the original's fake.
    pub fn kill(&self) {
        if !self.0.killed.replace(true) {
            self.0.child.exit(Some(0), None);
        }
    }

    pub fn exit(&self, code: i64) {
        self.0.killed.set(true);
        self.0.child.exit(Some(code), None);
    }

    pub fn stderr(&self, text: &str) {
        drop(self.0.child.stderr().write(text.as_bytes().to_vec()));
    }

    pub fn killed(&self) -> bool {
        self.0.killed.get()
    }

    pub fn received(&self) -> Vec<Value> {
        self.0.received.borrow().clone()
    }

    pub fn received_types(&self) -> Vec<String> {
        self.0.received.borrow().iter().map(|command| kind(command).to_owned()).collect()
    }
}

pub fn kind(command: &Value) -> &str {
    command.str_prop("type").unwrap_or_default()
}

pub fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.str_prop(key).unwrap_or_else(|| panic!("no text {key} in {value}"))
}

/// The processes an adapter started, oldest first.
#[derive(Clone, Default)]
pub struct Spawned {
    pub processes: Rc<RefCell<Vec<FakeOmp>>>,
    pub args: Rc<RefCell<Vec<Vec<String>>>>,
    pub cwds: Rc<RefCell<Vec<String>>>,
    pub envs: Rc<RefCell<Vec<Vec<(String, String)>>>>,
}

impl Spawned {
    pub fn count(&self) -> usize {
        self.processes.borrow().len()
    }
    pub fn get(&self, index: usize) -> FakeOmp {
        self.processes.borrow()[index].clone()
    }
    pub fn last(&self) -> FakeOmp {
        self.processes.borrow().last().unwrap().clone()
    }
    pub fn folders(&self) -> Vec<Vec<String>> {
        self.args.borrow().iter().map(|args| args.iter().filter(|arg| arg.starts_with("--add-dir")).cloned().collect()).collect()
    }
}

/// `spawn_fn` and `kill_process_tree_fn` for processes made by `make`, whose
/// argument is the number of processes started before.
pub fn spawner(make: impl Fn(usize) -> FakeOmp + 'static) -> (SpawnFn, KillProcessTreeFn, Spawned) {
    let spawned = Spawned::default();
    let list = spawned.clone();
    let spawn: SpawnFn = Rc::new(move |_, args, options| {
        list.args.borrow_mut().push(args.to_vec());
        list.cwds.borrow_mut().push(options.cwd.clone().unwrap_or_default());
        list.envs.borrow_mut().push(options.env.iter().flat_map(|env| env.iter()).map(|(name, value)| (name.to_owned(), value.to_owned())).collect());
        let fake = make(list.count());
        list.processes.borrow_mut().push(fake.clone());
        Ok(fake.child())
    });
    let list = spawned.clone();
    let kill: KillProcessTreeFn = Rc::new(move |pid| {
        let fake = list.processes.borrow().iter().find(|fake| Some(fake.0.pid) == pid).cloned();
        if let Some(fake) = fake {
            fake.kill();
        }
        Promise::resolved(())
    });
    (spawn, kill, spawned)
}

/// Every process here is a fake; this one could not be started for real either.
pub fn launch() -> OmpLaunchSpec {
    OmpLaunchSpec { command: "/nonexistent/omp".into(), args: Vec::new() }
}

pub fn options(dir: &TempDir) -> OmpRpcAdapterOptions {
    OmpRpcAdapterOptions { launch: launch(), workspace_path: dir.text(), state_dir: dir.text(), ..Default::default() }
}

/// An adapter whose process answers every command with a plausible default,
/// unless `handler` returns `true`.
pub fn scripted(options: OmpRpcAdapterOptions, handler: impl Fn(&Value, &FakeOmp) -> bool + 'static) -> (OmpRpcAdapter, Spawned) {
    let handler = Rc::new(handler);
    let (spawn, kill, spawned) = spawner(move |_| {
        let handler = handler.clone();
        let fake = FakeOmp::new(move |command, omp| {
            if !handler(command, omp) {
                answer_default(command, omp);
            }
        });
        fake.ready();
        fake
    });
    let adapter = OmpRpcAdapter::new(OmpRpcAdapterOptions { spawn_fn: Some(spawn), kill_process_tree_fn: Some(kill), ..options });
    (adapter, spawned)
}

pub fn answer_default(command: &Value, omp: &FakeOmp) {
    let data = match kind(command) {
        // Not commands: they have no answer.
        "extension_ui_response" | "host_tool_result" | "host_tool_update" => return,
        "get_state" => default_state(),
        "get_available_commands" => json!({ "commands": [] }),
        "get_entries" => json!({ "entries": [], "leafId": null }),
        "negotiate_protocol" => json!({ "protocolVersion": 2 }),
        _ => json!({}),
    };
    omp.reply(command, data);
}

/// Answers a prompt at once, without a model reply.
pub fn finish_prompt(command: &Value, omp: &FakeOmp) -> bool {
    if kind(command) != "prompt" {
        return false;
    }
    omp.reply(command, json!({}));
    omp.finish(command, false);
    true
}

pub fn message(text: &str) -> UserMessageInput {
    UserMessageInput { text: text.into(), ..Default::default() }
}

/// A slash command typed by the user.
pub fn typed(text: &str) -> UserMessageInput {
    UserMessageInput { text: text.into(), authored_text: Some(text.into()), ..Default::default() }
}

/// Calls `sendUserMessage` now; the promise is its result.
pub fn send(adapter: &OmpRpcAdapter, session: &str, input: UserMessageInput) -> Promise<AdapterResponse> {
    let (adapter, session) = (adapter.clone(), session.to_owned());
    Promise::start(async move { adapter.send_user_message(&session, input).await })
}

pub fn steer(text: &str) -> SteerInput {
    SteerInput { media: Vec::new(), text: text.into(), throw_on_error: false, on_outcome: None, native_input: None }
}

/// Everything the engine reported, as JSON.
#[derive(Clone, Default)]
pub struct Events(pub Rc<RefCell<Vec<Value>>>);

impl Events {
    pub fn sink(&self) -> EventSink {
        let events = self.0.clone();
        event_sink(move |event| events.borrow_mut().push(serde_json::to_value(event).unwrap()))
    }
    pub fn all(&self) -> Vec<Value> {
        self.0.borrow().clone()
    }
    pub fn of(&self, kind: &str) -> Vec<Value> {
        self.0.borrow().iter().filter(|event| event["type"] == kind).cloned().collect()
    }
    pub fn statuses(&self, kind: &str) -> Vec<String> {
        self.of(kind).iter().map(|event| text(event, "status").to_owned()).collect()
    }
}

/// Answers approval requests with a function.
pub fn approvals(answer: impl Fn(ApprovalRequest) -> ApprovalDecision + 'static) -> ApprovalHandler {
    let answer = Rc::new(answer);
    Rc::new(move |request| {
        let answer = answer.clone();
        Box::pin(async move { Ok(answer(request)) })
    })
}

pub fn allow(updated_input: Option<Value>) -> ApprovalDecision {
    ApprovalDecision::Allow { session: false, updated_input, on_answer_progress: None }
}

pub fn error<T: std::fmt::Debug>(result: Res<T>) -> tb_js::JsError {
    result.expect_err("a failure")
}

#[track_caller]
pub fn fails_with<T: std::fmt::Debug>(result: Res<T>, part: &str) {
    let error = error(result);
    assert!(error.message().contains(part), "{:?} does not contain {part:?}", error.message());
}
