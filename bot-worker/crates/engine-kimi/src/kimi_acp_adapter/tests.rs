//! The tests of the original whose recording cannot be replayed: they turn the
//! clock, look inside the adapter, bring their own hook relay or run a real
//! command. All others are in `tests/acp_scenarios.rs`.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Instant;

use tb_engine_api::{EventSink, HistoryBlocked};
use tb_engine_kit::child::fake::FakeChild;
use tb_engine_kit::child::{Signal, kill_pid};
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::{Deferred, json, next_turn, re, spawn};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::types::{Continuation, IgnoredHookTurn};
use super::worker::RuntimeOptions;
use super::*;
use crate::kimi_hook_relay::{KIMI_HOOK_RELAY_TOKEN_ENV, KIMI_HOOK_RELAY_URL_ENV, KimiHook, KimiHookEvent};

/// The startup locks belong in the home directory: the tests have their own.
fn own_home() {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let home = std::env::temp_dir().join("tb-kimi-unit");
        std::fs::create_dir_all(&home).unwrap();
        // SAFETY: every test comes here first and waits for this.
        unsafe {
            std::env::set_var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, &home);
            std::env::set_var("TAROBOT_NODE_EXECUTABLE", "node-is-not-started-here");
            // No engine of this computer can be started from here.
            std::env::set_var("PATH", if cfg!(windows) { r"C:\Windows\System32" } else { "/usr/bin:/bin:/usr/sbin:/sbin" });
        }
        home
    });
}

fn run(work: impl Future<Output = ()>) {
    own_home();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        tokio::time::timeout(Duration::from_secs(60), work).await.expect("the test hangs");
    });
}

/// With a clock that jumps to the next timer when nothing else happens.
fn run_paused(work: impl Future<Output = ()>) {
    own_home();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work);
}

async fn pass(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// Lets everything that is ready run.
async fn settle() {
    for _ in 0..50 {
        tb_js::next_turn().await;
    }
}

#[track_caller]
fn until(mut check: impl FnMut() -> bool) -> impl Future<Output = ()> {
    let place = std::panic::Location::caller();
    async move {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !check() {
            assert!(Instant::now() < deadline, "Condition was not met in time: {place}");
            // Yields only: a paused clock stays where it is.
            tb_js::next_turn().await;
            std::thread::sleep(Duration::from_micros(200));
        }
    }
}

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("tb-kimi-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
    fn text(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
    fn write_wire(&self, records: &[Value]) {
        let file = self.0.join("sessions/wd-test/session_kimi-session-1/agents/main/wire.jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, records.iter().map(|record| stringify(record) + "\n").collect::<String>()).unwrap();
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Prompt {
    id: Value,
    session: String,
    updated: bool,
}

/// A scripted `kimi acp`.
struct Server {
    fake: FakeChild,
    pid: u32,
    env: Env,
    session_id: String,
    capabilities: Value,
    session_capabilities: RefCell<Value>,
    options: RefCell<Vec<Value>>,
    received: RefCell<Vec<Value>>,
    answers: RefCell<HashMap<i64, Value>>,
    pending: RefCell<Vec<Prompt>>,
    next_request: Cell<i64>,
    /// `session/cancel` ends the prompt.
    cancels: Cell<bool>,
    lists: Cell<bool>,
}

impl Server {
    fn new(pid: u32, session_id: String, env: Env) -> Rc<Self> {
        let choice = |id: &str, category: &str, current: &str, values: &[&str]| {
            let options: Vec<Value> = values.iter().map(|value| json!({ "value": value, "name": value })).collect();
            json!({ "id": id, "name": id, "category": category, "type": "select", "currentValue": current, "options": options })
        };
        let server = Rc::new(Self {
            fake: FakeChild::new(pid),
            pid,
            env,
            session_id,
            capabilities: json!({ "loadSession": true }),
            session_capabilities: RefCell::new(json!({ "list": {} })),
            options: RefCell::new(vec![
                choice("model", "model", "kimi-default", &["kimi-default", "kimi-k2.5"]),
                choice("thinking", "thought_level", "high", &["low", "high", "max"]),
                choice("mode", "mode", "default", &["default", "yolo", "auto"]),
            ]),
            received: RefCell::default(),
            answers: RefCell::default(),
            pending: RefCell::default(),
            next_request: Cell::new(10_000),
            cancels: Cell::new(true),
            lists: Cell::new(true),
        });
        let (weak, rest) = (Rc::downgrade(&server), RefCell::new(String::new()));
        server.fake.stdin().on_data(move |chunk| {
            let mut buffer = rest.borrow_mut();
            buffer.push_str(std::str::from_utf8(chunk).unwrap());
            while let Some(end) = buffer.find('\n') {
                let line: String = buffer.drain(..=end).collect();
                if let Some(server) = weak.upgrade().filter(|_| !line.trim().is_empty()) {
                    server.receive(parse(&line).unwrap());
                }
            }
        });
        server
    }

    fn send(&self, message: Value) {
        let stdout = self.fake.stdout().clone();
        spawn(async move {
            next_turn().await;
            drop(stdout.write(stringify(&message) + "\n"));
        });
    }

    fn reply(&self, message: &Value, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }));
    }

    fn update_in(&self, session: &str, update: Value) {
        for prompt in self.pending.borrow_mut().iter_mut().filter(|prompt| prompt.session == session) {
            prompt.updated = true;
        }
        self.send(json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": session, "update": update } }));
    }

    fn update(&self, update: Value) {
        self.update_in(&self.session_id, update);
    }

    fn say(&self, text: &str) {
        self.update(json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } }));
    }

    /// Kimi streams at least one update for a prompt it runs.
    fn respond_prompt(&self) {
        let prompt = self.pending.borrow_mut().remove(0);
        if !prompt.updated {
            self.update_in(&prompt.session, json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "" } }));
        }
        self.send(json!({ "jsonrpc": "2.0", "id": prompt.id, "result": { "stopReason": "end_turn" } }));
    }

    async fn ask(&self, method: &str, params: Value) -> Value {
        let id = self.next_request.replace(self.next_request.get() + 1);
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        until(|| self.answers.borrow().contains_key(&id)).await;
        self.answers.borrow_mut().remove(&id).unwrap()["result"].take()
    }

    fn count(&self, method: &str) -> usize {
        self.received.borrow().iter().filter(|message| message.str_prop("method") == Some(method)).count()
    }

    fn prompts(&self) -> usize {
        self.count("session/prompt")
    }

    fn receive(&self, message: Value) {
        self.received.borrow_mut().push(message.clone());
        let Some(method) = message.str_prop("method") else {
            if let Some(id) = message.i64_prop("id") {
                self.answers.borrow_mut().insert(id, message);
            }
            return;
        };
        let session = message["params"].str_prop("sessionId").unwrap_or_default().to_owned();
        let options = || json!({ "configOptions": *self.options.borrow() });
        match method {
            "initialize" => {
                let mut capabilities = self.capabilities.clone();
                capabilities["sessionCapabilities"] = self.session_capabilities.borrow().clone();
                self.reply(
                    &message,
                    json!({ "protocolVersion": 1, "agentInfo": { "name": "Fake Kimi", "version": "test" }, "agentCapabilities": capabilities, "authMethods": [] }),
                );
            }
            "session/list" if !self.lists.get() => {}
            "session/list" => self.reply(&message, json!({ "sessions": [], "nextCursor": null })),
            "session/new" => self.reply(&message, json!({ "sessionId": self.session_id, "configOptions": *self.options.borrow() })),
            "session/fork" => self.reply(&message, json!({ "sessionId": "kimi-fork", "configOptions": *self.options.borrow() })),
            "session/load" => {
                self.update_in(&session, json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "old replay" } }));
                self.reply(&message, options());
            }
            "session/set_config_option" => {
                let (id, value) = (message["params"]["configId"].clone(), message["params"]["value"].clone());
                for option in self.options.borrow_mut().iter_mut().filter(|option| option["id"] == id) {
                    option["currentValue"] = value.clone();
                }
                self.reply(&message, options());
            }
            "session/prompt" => self.pending.borrow_mut().push(Prompt { id: message["id"].clone(), session, updated: false }),
            "session/cancel" => {
                let mut pending = self.pending.borrow_mut();
                if let Some(index) = pending.iter().position(|prompt| prompt.session == session).filter(|_| self.cancels.get()) {
                    let prompt = pending.remove(index);
                    self.send(json!({ "jsonrpc": "2.0", "id": prompt.id, "result": { "stopReason": "cancelled" } }));
                }
            }
            "session/close" | "session/delete" => self.reply(&message, json!({})),
            other => {
                self.send(json!({ "jsonrpc": "2.0", "id": message["id"], "error": { "code": -32601, "message": format!("Unsupported fake method {other}") } }))
            }
        }
    }
}

type Configure = Rc<dyn Fn(&Server)>;

#[derive(Default)]
struct Harness {
    servers: RefCell<Vec<Rc<Server>>>,
    killed: RefCell<Vec<Option<u32>>>,
    /// A real process that is killed for real.
    terminal: Cell<Option<u32>>,
    /// A killed Kimi ends.
    close_on_kill: Cell<bool>,
    configure: RefCell<Option<Configure>>,
}

impl Harness {
    fn new() -> Rc<Self> {
        Rc::default()
    }

    fn configured(configure: impl Fn(&Server) + 'static) -> Rc<Self> {
        let harness = Self::new();
        harness.configure.replace(Some(Rc::new(configure)));
        harness
    }

    fn server(&self, index: usize) -> Rc<Server> {
        self.servers.borrow()[index].clone()
    }

    fn prompts(&self, index: usize) -> usize {
        self.servers.borrow().get(index).map_or(0, |server| server.prompts())
    }

    fn killed(&self, pid: u32) -> bool {
        self.killed.borrow().contains(&Some(pid))
    }

    fn adapter(self: &Rc<Self>, change: impl FnOnce(&mut KimiAcpAdapterOptions)) -> KimiAcpAdapter {
        let (spawned, killed) = (self.clone(), self.clone());
        let mut child_env = Env::current();
        for name in ["BRAVE_API_KEY", "BRAVE_SEARCH_API_KEY", "TAVILY_API_KEY"] {
            child_env.set(name, "");
        }
        let mut options = KimiAcpAdapterOptions {
            child_env: Some(child_env),
            spawn: Some(Rc::new(move |_, _, options| {
                let index = spawned.servers.borrow().len() as u32 + 1;
                let server = Server::new(700 + index, format!("kimi-session-{index}"), options.env.unwrap_or_default());
                if let Some(configure) = &*spawned.configure.borrow() {
                    configure(&server);
                }
                let child = server.fake.child.clone();
                spawned.servers.borrow_mut().push(server);
                Ok(child)
            })),
            kill_process_tree: Some(Rc::new(move |pid| {
                killed.killed.borrow_mut().push(pid);
                if let Some(pid) = pid.filter(|_| pid.is_some() && pid == killed.terminal.get()) {
                    let _ = kill_pid(pid, Some(Signal::SIGTERM));
                }
                let server = killed.servers.borrow().iter().find(|server| Some(server.pid) == pid).cloned();
                if let Some(server) = server.filter(|_| killed.close_on_kill.get()) {
                    spawn(async move {
                        next_turn().await;
                        server.fake.exit(None, None);
                    });
                }
                Promise::resolved(())
            })),
            // Its own, because the adapter locks a workspace while Kimi starts there.
            workspace_path: Some(path::join(&[&path::tmp(), &format!("tb-kimi-workspace-{}", tb_js::hash::uuid())])),
            idle_worker_ttl_ms: Some(0),
            idle_sweep_interval_ms: Some(0),
            background_continuation_grace_ms: Some(25),
            hook_terminal_grace_ms: Some(25),
            turn_timeout_ms: Some(None),
            inactivity_timeout_ms: Some(None),
            sync_workspace_instructions: Some(Rc::new(|_, instructions| Box::pin(async move { Ok(instructions.unwrap_or_default()) }))),
            ..KimiAcpAdapterOptions::default()
        };
        change(&mut options);
        KimiAcpAdapter::new("kimi", options)
    }

    async fn hook(&self, body: Value) {
        let mut event = json!({ "session_id": "kimi-session-1" });
        event.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
        let body = stringify(&event);
        let (url, token) = {
            let server = self.server(0);
            let env = |name| server.env.get(name).expect("the hook relay is running").to_owned();
            (env(KIMI_HOOK_RELAY_URL_ENV), env(KIMI_HOOK_RELAY_TOKEN_ENV))
        };
        let (host, route) = url.strip_prefix("http://").and_then(|rest| rest.split_once('/')).unwrap();
        let mut socket = tokio::net::TcpStream::connect(host).await.unwrap();
        let length = body.len();
        let head = format!(
            "POST /{route} HTTP/1.1\r\nhost: {host}\r\ncontent-type: application/json\r\nx-tarocub-kimi-hook-token: {token}\r\ncontent-length: {length}\r\n\r\n"
        );
        socket.write_all((head + &body).as_bytes()).await.unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 202 "), "{answer}");
    }
}

#[derive(Clone, Default)]
struct Events(Rc<RefCell<Vec<Value>>>);

impl Events {
    fn sink(&self) -> Option<EventSink> {
        let events = self.0.clone();
        Some(Rc::new(move |event| {
            events.borrow_mut().push(serde_json::to_value(&event).unwrap());
            Promise::resolved(())
        }))
    }
    fn has(&self, expected: Value) -> bool {
        self.count(expected) > 0
    }
    /// Events with at least these fields.
    fn count(&self, expected: Value) -> usize {
        let expected = expected.as_object().unwrap();
        self.0.borrow().iter().filter(|event| expected.iter().all(|(key, value)| event.get(key) == Some(value))).count()
    }
}

fn message(text: &str) -> UserMessageInput {
    UserMessageInput { text: text.to_owned(), ..UserMessageInput::default() }
}

fn watched(text: &str, events: &Events) -> UserMessageInput {
    UserMessageInput { on_engine_event: events.sink(), ..message(text) }
}

/// The turn runs whether or not somebody waits for the reply.
fn send(adapter: &KimiAcpAdapter, session: &str, input: UserMessageInput) -> Promise<AdapterResponse> {
    let (adapter, session) = (KimiAcpAdapter(adapter.0.clone()), session.to_owned());
    Promise::start(async move { adapter.send_user_message(&session, input).await })
}

fn start<T: Clone + 'static, F: Future<Output = Res<T>> + 'static>(adapter: &KimiAcpAdapter, call: impl FnOnce(KimiAcpAdapter) -> F) -> Promise<T> {
    Promise::start(call(KimiAcpAdapter(adapter.0.clone())))
}

async fn failure<T: Clone + 'static>(promise: Promise<T>) -> String {
    match tokio::time::timeout(Duration::from_secs(20), promise).await.expect("the call does not settle") {
        Ok(_) => panic!("the call did not fail"),
        Err(error) => error.message().to_owned(),
    }
}

impl KimiAcpAdapter {
    fn worker(&self) -> Rc<Worker> {
        self.0.workers.values().remove(0)
    }
}

fn task_notification(task: &str) -> String {
    format!(r#"<notification id="task:{task}:completed" type="task.completed" source_kind="background_task" source_id="{task}">done</notification>"#)
}

/// Two detached tasks whose results Kimi has already reviewed (as when a
/// notification is steered into an earlier turn) and therefore tombstoned.
async fn review_two_tasks(harness: &Rc<Harness>, adapter: &KimiAcpAdapter, events: &Events) -> Rc<Server> {
    let first = send(adapter, "telegram-kimi-owned-turn", watched("start both checks", events));
    until(|| harness.prompts(0) == 1).await;
    let server = harness.server(0);
    for task in ["bash-steered-a", "bash-steered-b"] {
        let description = format!("Check {task}");
        harness.hook(json!({ "hook_event_name": "TaskStarted", "task_id": task, "kind": "process", "description": description, "detached": true })).await;
    }
    server.say("Started both checks.");
    server.respond_prompt();
    assert_eq!(first.await.unwrap().text, "Started both checks.");
    for (turn, task) in [("17", "bash-steered-a"), ("18", "bash-steered-b")] {
        harness.hook(json!({ "hook_event_name": "TurnStarted", "turn_id": turn, "origin_kind": "task", "prompt": task_notification(task) })).await;
        harness.hook(json!({ "hook_event_name": "Stop", "turn_id": turn, "stop_hook_active": false })).await;
        until(|| events.has(json!({ "type": "task_notification", "taskId": task }))).await;
    }
    server
}

/// Kimi then starts one turn per steered notification: a zero-length
/// prompt_only turn (no Stop hook) and a long-running task-origin turn.
async fn two_steered_turns(harness: &Rc<Harness>, root: &Directory) {
    for (turn, task) in [("19", "bash-steered-a"), ("20", "bash-steered-b")] {
        harness.hook(json!({ "hook_event_name": "TurnStarted", "turn_id": turn, "origin_kind": "task", "prompt": task_notification(task) })).await;
    }
    let prompt = |turn: i64, task: &str, time: i64| json!({ "type": "turn.prompt", "turnId": turn, "origin": { "kind": "task", "taskId": task }, "input": [{ "type": "text", "text": task_notification(task) }], "time": time });
    root.write_wire(&[
        prompt(19, "bash-steered-a", 1),
        json!({ "type": "turn.ended", "turnId": 19, "reason": "completed", "durationMs": 0, "stopReason": "prompt_only", "time": 2 }),
        prompt(20, "bash-steered-b", 3),
    ]);
}

#[test]
fn holds_a_prompt_until_an_ignored_task_turn_really_ends_even_after_five_seconds() {
    run(async {
        let (root, harness, tasks, events) = (Directory::new(), Harness::new(), Events::default(), Events::default());
        let adapter = harness.adapter(|options| {
            options.engine_home_path = Some(root.text());
            options.hook_terminal_grace_ms = Some(0);
            options.hook_relay_enabled = Some(true);
        });
        let server = review_two_tasks(&harness, &adapter, &tasks).await;
        two_steered_turns(&harness, &root).await;
        until(|| adapter.worker().ignored_hook_turn.get().is_some_and(|turn| turn.turn_id == "20")).await;
        // Six seconds later.
        let worker = adapter.worker();
        let ignored = worker.ignored_hook_turn.get().unwrap();
        worker.ignored_hook_turn.set(Some(Rc::new(IgnoredHookTurn {
            turn_id: ignored.turn_id.clone(),
            started_at: ignored.started_at - 6_000,
            ended_at: Cell::new(ignored.ended_at.get().map(|at| at - 6_000)),
            native_autonomous: ignored.native_autonomous,
        })));
        worker.ignored_hook_terminal_starts.borrow_mut().iter_mut().for_each(|at| *at -= 6_000);

        let turn = send(&adapter, "kimi-session-1", watched("what is the status?", &events));
        until(|| events.has(json!({ "type": "background_review_wait", "status": "started" }))).await;
        pass(150).await;
        assert_eq!(server.prompts(), 1);

        harness.hook(json!({ "hook_event_name": "Stop", "turn_id": "20", "stop_hook_active": false })).await;
        until(|| server.prompts() == 2).await;
        assert!(events.has(json!({ "type": "background_review_wait", "status": "finished" })));
        server.say("Both checks passed.");
        server.respond_prompt();
        assert_eq!(turn.await.unwrap().text, "Both checks passed.");
        assert!(!events.has(json!({ "text": "Kimi completed the request." })));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn stops_holding_a_prompt_when_its_worker_is_removed_while_the_hold_is_announced() {
    run(async {
        let (root, harness, tasks) = (Directory::new(), Harness::new(), Events::default());
        let adapter = harness.adapter(|options| {
            options.engine_home_path = Some(root.text());
            options.hook_terminal_grace_ms = Some(0);
            options.hook_relay_enabled = Some(true);
        });
        review_two_tasks(&harness, &adapter, &tasks).await;
        two_steered_turns(&harness, &root).await;
        let announced = Rc::new(Cell::new(false));
        // The worker is removed (as a failure, a replacement or the idle sweep does) after the
        // hold was announced and before its waiter exists, so nothing is there to be rejected.
        let sink: EventSink = {
            let (announced, inner) = (announced.clone(), adapter.0.clone());
            Rc::new(move |event| {
                let event = serde_json::to_value(&event).unwrap();
                if event["type"] == "background_review_wait" && event["status"] == "started" {
                    announced.set(true);
                    inner.remove_worker(&inner.workers.values()[0]);
                }
                Promise::resolved(())
            })
        };
        let held = send(&adapter, "kimi-session-1", UserMessageInput { on_engine_event: Some(sink), ..message("what is the status?") });
        let _ = tokio::time::timeout(Duration::from_secs(2), held).await.expect("the held prompt settles");
        assert!(announced.get());
        adapter.destroy().await.unwrap();
    });
}

fn keeps_the_next_task_terminal(order: &'static str) {
    run(async move {
        let (root, harness, events) = (Directory::new(), Harness::new(), Events::default());
        let adapter = harness.adapter(|options| {
            options.engine_home_path = Some(root.text());
            options.hook_relay_enabled = Some(true);
            options.hook_terminal_grace_ms = Some(300);
            options.background_continuation_grace_ms = Some(2_000);
        });
        let turn = send(&adapter, "telegram-stopped-review", watched("start two tasks", &events));
        until(|| harness.prompts(0) == 1).await;
        let server = harness.server(0);
        for task in ["task-stop-a", "task-live-b"] {
            harness.hook(json!({ "hook_event_name": "TaskStarted", "task_id": task, "kind": "process", "detached": true })).await;
        }
        until(|| events.count(json!({ "type": "background_task_started" })) == 2).await;
        server.respond_prompt();
        turn.await.unwrap();
        let review = |turn: &str, task: &str| {
            let prompt = format!(r#"<notification type="task.completed" source_id="{task}">done</notification>"#);
            json!({ "hook_event_name": "TurnStarted", "turn_id": turn, "origin_kind": "task", "origin_name": task, "prompt": prompt })
        };
        let stop = || json!({ "hook_event_name": "Stop", "stop_hook_active": false });
        harness.hook(review("review-stop-a", "task-stop-a")).await;
        // Drain an accepted hook before emitting the ACP tool result.
        let worker = adapter.worker();
        let reviewing = |turn: &str| worker.active_hook_turn.get().is_some_and(|active| *active.turn_id.get() == *turn);
        let pending_terminal = |task: &str| worker.background_continuations.get(task).is_some_and(|continuation| continuation.pending_terminal.is_some());
        until(|| reviewing("review-stop-a")).await;
        if order == "internal-stage-before" || order == "resumed-stage-after" {
            let output = "task_id: nested-stage-a\nstatus: running\ndescription: Intermediate stage\nautomatic_notification: true";
            server.update(
                json!({ "sessionUpdate": "tool_call_update", "toolCallId": "nested-stage", "title": "Bash", "status": "completed", "rawOutput": output }),
            );
            until(|| events.has(json!({ "type": "background_task_started", "taskId": "nested-stage-a" }))).await;
            harness.hook(stop()).await;
            until(|| worker.active_hook_turn.get().is_some_and(|active| active.terminal_observed.get())).await;
            assert!(!pending_terminal("task-stop-a"));
        }
        if order == "resumed-stage-after" {
            // A completed internal stage resumes this same review and owes its own
            // final terminal, even though an intermediate Stop was already seen.
            harness
                .hook(json!({
                    "hook_event_name": "Notification", "notification_type": "task.completed", "source_kind": "background_task",
                    "source_id": "nested-stage-a", "body": "Stage complete."
                }))
                .await;
            until(|| events.has(json!({ "type": "task_notification", "taskId": "nested-stage-a" }))).await;
        }
        if order == "before" {
            harness.hook(stop()).await;
            until(|| pending_terminal("task-stop-a")).await;
        }
        server.update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "stop-review-a", "title": "TaskStop", "kind": "other", "status": "pending",
            "rawInput": { "task_id": "task-stop-a" }
        }));
        server.update(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "stop-review-a", "title": "TaskStop", "status": "completed",
            "rawOutput": "task_id: task-stop-a\nstatus: killed"
        }));
        until(|| events.has(json!({ "type": "task_notification", "taskId": "task-stop-a" }))).await;
        if order == "after" || order == "resumed-stage-after" {
            harness.hook(json!({ "hook_event_name": "StopFailure", "error": "stopped A" })).await;
        }
        harness.hook(review("review-live-b", "task-live-b")).await;
        let live = json!({ "type": "task_notification", "taskId": "task-live-b" });
        until(|| reviewing("review-live-b") || events.has(live.clone())).await;
        assert!(!pending_terminal("task-live-b"));
        server.say("Independent B result.");
        pass(60).await;
        assert!(!events.has(live.clone()));
        harness.hook(stop()).await;
        until(|| events.has(live.clone())).await;
        assert!(events.has(json!({ "type": "task_notification", "taskId": "task-live-b", "status": "completed", "text": "Independent B result." })));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn keeps_the_next_task_terminal_when_the_stopped_review_hook_arrives_before_task_stop() {
    keeps_the_next_task_terminal("before");
}

#[test]
fn keeps_the_next_task_terminal_when_the_stopped_review_hook_arrives_after_task_stop() {
    keeps_the_next_task_terminal("after");
}

#[test]
fn keeps_the_next_task_terminal_when_an_internal_stage_stops_before_task_stop() {
    keeps_the_next_task_terminal("internal-stage-before");
}

#[test]
fn keeps_the_next_task_terminal_when_a_resumed_stage_stops_after_task_stop() {
    keeps_the_next_task_terminal("resumed-stage-after");
}

/// A hook relay that a test plays itself.
struct Relay {
    env: Vec<(String, String)>,
    drain: Box<dyn Fn() -> Promise<()>>,
    on_close: Box<dyn Fn() -> Promise<()>>,
}

impl KimiHookRelayRuntime for Relay {
    fn env(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
    fn drain_accepted_events(&self) -> Promise<()> {
        (self.drain)()
    }
    fn tells_sessions_apart(&self) -> bool {
        false
    }
    fn pending_for_session(&self, _session_id: &str) -> Option<Promise<()>> {
        None
    }
    fn close(&self) -> Promise<()> {
        (self.on_close)()
    }
}

#[test]
fn waits_for_the_hook_relay_to_drain_before_destroying_workers() {
    run(async {
        let (root, harness) = (Directory::new(), Harness::new());
        let (released, closing) = (Deferred::<()>::new(), Rc::new(Cell::new(false)));
        let relay: Rc<dyn KimiHookRelayRuntime> = {
            let (released, closing) = (released.promise(), closing.clone());
            Rc::new(Relay {
                env: Vec::new(),
                drain: Box::new(|| Promise::resolved(())),
                on_close: Box::new(move || {
                    closing.set(true);
                    released.clone()
                }),
            })
        };
        let adapter = harness.adapter(|options| {
            options.engine_home_path = Some(root.text());
            options.hook_relay_enabled = Some(true);
            options.start_hook_relay = Some(Rc::new(move |_, _| {
                let relay = relay.clone();
                Box::pin(async move { Ok(relay) })
            }));
        });
        let turn = send(&adapter, "telegram-60", message("start and finish normally"));
        until(|| harness.prompts(0) == 1).await;
        harness.server(0).respond_prompt();
        assert_eq!(turn.await.unwrap().text, "Kimi completed the request.");

        let destroyed = start(&adapter, |adapter| async move { adapter.destroy().await });
        until(|| closing.get()).await;
        assert!(harness.killed.borrow().is_empty());
        let refused = failure(send(&adapter, "kimi-session-1", message("must not start during shutdown"))).await;
        assert!(refused.contains("Adapter destroyed"), "{refused}");
        assert_eq!(harness.prompts(0), 1);

        released.resolve(());
        destroyed.await.unwrap();
        assert_eq!(*harness.killed.borrow(), [Some(701)]);
    });
}

#[test]
fn waits_for_hook_relay_startup_and_never_creates_a_worker_after_destroy() {
    run(async {
        let (root, harness) = (Directory::new(), Harness::new());
        let (started, entered) = (Deferred::<()>::new(), Rc::new(Cell::new(false)));
        let closed = Rc::new(Cell::new(0));
        let adapter = harness.adapter(|options| {
            options.engine_home_path = Some(path::join(&[&root.text(), "engine-home"]));
            options.hook_relay_enabled = Some(true);
            let (started, entered, closed) = (started.promise(), entered.clone(), closed.clone());
            options.start_hook_relay = Some(Rc::new(move |_, _| {
                entered.set(true);
                let (started, closed) = (started.clone(), closed.clone());
                Box::pin(async move {
                    started.await?;
                    let relay: Rc<dyn KimiHookRelayRuntime> = Rc::new(Relay {
                        env: Vec::new(),
                        drain: Box::new(|| Promise::resolved(())),
                        on_close: Box::new(move || {
                            closed.set(closed.get() + 1);
                            Promise::resolved(())
                        }),
                    });
                    Ok(relay)
                })
            }));
        });
        let turn = send(&adapter, "telegram-startup-destroy", message("do not start after shutdown"));
        until(|| entered.get()).await;
        let destroyed = start(&adapter, |adapter| async move { adapter.destroy().await });
        pass(20).await;
        assert!(!destroyed.is_settled());
        assert!(!turn.is_settled());
        started.resolve(());
        destroyed.await.unwrap();
        let refused = failure(turn).await;
        assert!(refused.contains("Adapter destroyed"), "{refused}");
        assert_eq!(closed.get(), 1);
        assert!(harness.servers.borrow().is_empty());
    });
}

#[test]
fn defers_a_settings_change_without_killing_a_long_silent_background_task() {
    run(async {
        let (root, harness, events) = (Directory::new(), Harness::new(), Events::default());
        let config = path::join(&[&root.text(), "config.json"]);
        std::fs::write(&config, r#"{"engine":"kimi","effort":"high"}"#).unwrap();
        let adapter = harness.adapter(|options| {
            options.config_path = Some(config.clone());
            options.engine_home_path = Some(root.text());
            options.hook_relay_enabled = Some(true);
        });
        let first = send(&adapter, "telegram-70", watched("start work", &events));
        until(|| harness.prompts(0) == 1).await;
        harness
            .hook(json!({
                "hook_event_name": "TaskStarted", "task_id": "bash-stuck", "kind": "process", "description": "Never reports back", "detached": true
            }))
            .await;
        until(|| events.has(json!({ "type": "background_task_started", "taskId": "bash-stuck" }))).await;
        harness.server(0).respond_prompt();
        assert_eq!(first.await.unwrap().text, "Kimi completed the request.");

        // No Hook heartbeat exists for detached work. Advancing past the old
        // 15-minute silence threshold must not make the adapter kill a real task.
        let worker = adapter.worker();
        let silence = 16 * 60_000;
        worker.last_activity_at.set(worker.last_activity_at.get() - silence);
        worker.background_tasks.values().iter().for_each(|task| task.last_seen_at.set(task.last_seen_at.get() - silence));
        worker.task_list_entries.each_mut(|entry| entry.started_at -= silence);
        std::fs::write(&config, r#"{"engine":"kimi","effort":"max"}"#).unwrap();
        let second = send(&adapter, "kimi-session-1", message("after change"));
        until(|| harness.prompts(0) == 2).await;
        assert_eq!(harness.servers.borrow().len(), 1);
        assert!(harness.killed.borrow().is_empty());
        harness.server(0).respond_prompt();
        assert!(second.await.unwrap().text.contains("Kimi completed the request."));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn times_out_and_kills_a_stalled_session_list_process() {
    run_paused(async {
        let harness = Harness::configured(|server| server.lists.set(false));
        let adapter = harness.adapter(|options| options.initialize_timeout_ms = Some(25));
        let listing = start(&adapter, |adapter| async move { adapter.list_external_sessions(None, None).await });
        until(|| harness.servers.borrow().first().is_some_and(|server| server.count("session/list") == 1)).await;
        let error = failure(listing).await;
        assert!(error.contains("Kimi ACP control request timed out after 25ms"), "{error}");
        assert!(harness.killed(701));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn uncertain_history_worker_must_exit_before_reloading_the_session() {
    run_paused(async {
        let harness = Harness::new();
        let adapter = harness.adapter(|_| {});
        let id = "durable-session";
        let first = send(&adapter, id, message("prepare"));
        until(|| harness.prompts(0) == 1).await;
        harness.server(0).respond_prompt();
        first.await.unwrap();
        adapter.worker().history_settings_uncertain.set(true);
        let next = send(&adapter, id, message("retry"));
        until(|| harness.killed(701)).await;
        settle().await;
        assert!(adapter.session_restart_pending(id).is_some());
        assert_eq!(harness.servers.borrow().len(), 1);
        harness.server(0).fake.exit(Some(0), None);
        until(|| harness.prompts(1) == 1).await;
        harness.server(1).respond_prompt();
        next.await.unwrap();
        assert!(adapter.session_restart_pending(id).is_none());
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn fences_an_unconfirmed_exit_and_retries_the_same_process() {
    run_paused(async {
        let harness = Harness::new();
        let adapter = harness.adapter(|_| {});
        let id = "durable-session";
        let turn = send(&adapter, id, message("prepare"));
        until(|| harness.prompts(0) == 1).await;
        let server = harness.server(0);
        server.respond_prompt();
        turn.await.unwrap();
        let restart = || start(&adapter, move |adapter| async move { adapter.restart_session(id, RestartOptions::default()).await });
        let first = restart();
        pass(8_001).await;
        assert_eq!(first.await.unwrap(), RestartOutcome::ExitUnconfirmed);
        assert!(adapter.session_restart_pending(id).is_some());
        let history = adapter.get_history_state(id, HistoryStateInput::default()).await.unwrap();
        assert_eq!(history.blocked, Some(HistoryBlocked::Busy));
        let side = adapter.open_side_session(OpenSideInput { source_session_id: id.to_owned(), ..OpenSideInput::default() }).await;
        assert!(side.err().unwrap().message().contains("busy"));
        let retry = restart();
        settle().await;
        assert_eq!(*harness.killed.borrow(), [Some(701), Some(701)]);
        server.fake.exit(Some(0), None);
        assert_eq!(retry.await.unwrap(), RestartOutcome::Closed);
        assert!(adapter.session_restart_pending(id).is_none());
        assert_eq!(harness.servers.borrow().len(), 1);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn does_not_fire_the_inactivity_watchdog_while_a_tool_call_is_outstanding() {
    // The field incident: a turn fanned out into Kimi's AgentSwarm, whose
    // subagent progress is NOT forwarded to the parent session in 0.31.1. The
    // parent stream was silent for exactly 30 minutes and the watchdog killed
    // the turn one second before the swarm's tool_result landed.
    run_paused(async {
        let harness = Harness::new();
        let adapter = harness.adapter(|options| options.inactivity_timeout_ms = Some(Some(60_000)));
        let turn = send(&adapter, "telegram-swarm", message("audit the repo"));
        until(|| harness.prompts(0) == 1).await;
        let server = harness.server(0);
        server.update(json!({ "sessionUpdate": "tool_call", "toolCallId": "swarm-1", "title": "AgentSwarm", "kind": "other", "status": "in_progress" }));

        // Way past the inactivity window with ZERO session updates: the outstanding
        // swarm call must keep the turn alive.
        pass(10 * 60_000).await;
        assert_eq!(server.count("session/cancel"), 0);

        // The swarm returns; the turn completes normally.
        server.update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "swarm-1", "status": "completed" }));
        server.say("swarm done");
        server.respond_prompt();
        assert_eq!(turn.await.unwrap().text, "swarm done");

        // With NO outstanding tool, silence must still kill a stalled turn.
        let second = send(&adapter, "kimi-session-1", message("again"));
        until(|| server.prompts() == 2).await;
        pass(61_000).await;
        assert!(second.is_settled());
        let error = failure(second).await;
        assert!(error.contains("inactive"), "{error}");
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn enforces_total_and_inactivity_watchdogs_and_honors_turns_without_them() {
    run_paused(async {
        let harness = Harness::new();
        let adapter = harness.adapter(|options| options.turn_timeout_ms = Some(Some(60_000)));
        let turn = send(&adapter, "telegram-4", message("long"));
        until(|| harness.prompts(0) == 1).await;
        pass(59_000).await;
        assert!(!turn.is_settled());
        pass(1_001).await;
        settle().await;
        assert!(turn.is_settled());
        let error = failure(turn).await;
        assert!(error.contains("timed out after 1 minutes"), "{error}");
        assert_eq!(harness.server(0).count("session/cancel"), 1);
        adapter.destroy().await.unwrap();

        let harness = Harness::new();
        let adapter = harness.adapter(|options| options.inactivity_timeout_ms = Some(Some(60_000)));
        let turn = send(&adapter, "telegram-5", message("silent"));
        until(|| harness.prompts(0) == 1).await;
        let server = harness.server(0);
        pass(60_001).await;
        settle().await;
        assert!(turn.is_settled());
        let error = failure(turn).await;
        assert!(error.contains("became inactive after 1 minutes"), "{error}");
        assert_eq!(server.count("session/cancel"), 1);

        let disabled = UserMessageInput { disable_runtime_timeout: true, ..message("intentionally silent") };
        let turn = send(&adapter, "kimi-session-1", disabled);
        until(|| server.prompts() == 2).await;
        pass(5 * 60_000).await;
        assert_eq!(server.count("session/cancel"), 1);
        server.say("done");
        server.respond_prompt();
        let reply = turn.await.unwrap();
        assert_eq!((reply.text.as_str(), reply.session_id), ("done", None));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn kills_a_wedged_worker_after_the_cancel_grace_period() {
    run_paused(async {
        let harness = Harness::new();
        let adapter = harness.adapter(|options| options.cancel_grace_ms = Some(5_000));
        let stop = AbortController::new();
        let turn = send(&adapter, "telegram-6", UserMessageInput { abort_signal: Some(stop.signal()), ..message("wedge") });
        until(|| harness.prompts(0) == 1).await;
        let server = harness.server(0);
        server.cancels.set(false);
        stop.abort();
        pass(4_900).await;
        assert!(!harness.killed(701));
        pass(101).await;
        settle().await;
        assert!(turn.is_settled());
        assert_eq!(failure(turn).await, "Task was stopped by user");
        assert_eq!(server.count("session/cancel"), 1);
        assert!(harness.killed(701));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn rejects_a_worker_that_dies_after_startup_but_before_the_first_turn() {
    run(async {
        let harness = Harness::new();
        let adapter = harness.adapter(|_| {});
        let inner = &adapter.0;
        let workspace = inner.workspace_path.clone();
        let worker = inner.get_or_create_worker("telegram-9".to_owned(), &workspace, &RuntimeOptions::default(), "test", None, &[]).await.unwrap();
        harness.server(0).fake.fail(JsError::new("worker died before first prompt"));
        settle().await;
        let session = worker.session_id().unwrap();
        let error = inner.run_turn(&worker, &session, "start".to_owned(), &message("start")).await.unwrap_err();
        assert!(error.message().contains("worker died before first prompt"), "{}", error.message());
        assert_eq!(harness.prompts(0), 0);
        adapter.destroy().await.unwrap();
    });
}

/// Runs a shell command as an ACP terminal and reads the process number it prints.
#[cfg(unix)]
async fn terminal(harness: &Harness, server: &Server, script: &str) -> (String, u32) {
    let params = json!({ "sessionId": "kimi-session-1", "command": "/bin/sh", "args": ["-c", script], "cwd": "/", "outputByteLimit": 1_024 });
    let created = server.ask("terminal/create", params).await;
    let id = created.str_prop("terminalId").expect("a terminal").to_owned();
    loop {
        let output = server.ask("terminal/output", json!({ "sessionId": "kimi-session-1", "terminalId": id })).await;
        if let Some(found) = re!(r"PID:(\d+)\n").exec(output.str_prop("output").unwrap_or_default()) {
            let pid = found.at(1).parse().unwrap();
            harness.terminal.set(Some(pid));
            return (id, pid);
        }
        pass(5).await;
    }
}

#[cfg(unix)]
async fn exits(pid: u32) {
    until(move || kill_pid(pid, None).is_err()).await;
}

#[cfg(unix)]
#[test]
fn kills_a_terminal_without_releasing_its_final_output() {
    run(async {
        let harness = Harness::new();
        let adapter = harness.adapter(|_| {});
        let turn = send(&adapter, "telegram-terminal-kill", message("run a long command"));
        until(|| harness.prompts(0) == 1).await;
        let server = harness.server(0);
        let (id, pid) = terminal(&harness, &server, "echo PID:$$; echo READY; exec sleep 1000").await;
        let request = || json!({ "sessionId": "kimi-session-1", "terminalId": id });
        assert_eq!(server.ask("terminal/kill", request()).await, json!({}));
        assert!(harness.killed(pid));
        let status = server.ask("terminal/wait_for_exit", request()).await;
        assert!(status.get("exitCode").is_some() || status.get("signal").is_some(), "{status}");
        let output = server.ask("terminal/output", request()).await;
        assert!(output.str_prop("output").unwrap().contains("READY"));
        assert_eq!(output["exitStatus"], status);
        assert_eq!(server.ask("terminal/release", request()).await, json!({}));
        server.respond_prompt();
        assert_eq!(turn.await.unwrap().text, "Kimi completed the request.");
        exits(pid).await;
        adapter.destroy().await.unwrap();
    });
}

#[cfg(unix)]
#[test]
fn kills_unreleased_terminals_when_their_worker_is_destroyed() {
    run(async {
        let harness = Harness::new();
        let adapter = harness.adapter(|_| {});
        let turn = send(&adapter, "telegram-terminal-cleanup", message("run another long command"));
        until(|| harness.prompts(0) == 1).await;
        let server = harness.server(0);
        let (_, pid) = terminal(&harness, &server, "echo PID:$$; exec sleep 1000").await;
        assert!(adapter.list_restart_tasks("kimi-session-1").await.unwrap().is_empty());
        server.respond_prompt();
        assert_eq!(turn.await.unwrap().text, "Kimi completed the request.");
        let tasks = adapter.list_restart_tasks("kimi-session-1").await.unwrap();
        assert_eq!(tasks.iter().map(|task| task.label.as_str()).collect::<Vec<_>>(), ["Kimi terminal"]);
        adapter.destroy().await.unwrap();
        assert!(harness.killed(pid));
        exits(pid).await;
    });
}

#[cfg(unix)]
#[test]
fn reaps_an_unreleased_noisy_terminal_after_the_worker_becomes_idle() {
    run(async {
        let harness = Harness::new();
        let adapter = harness.adapter(|options| {
            options.idle_worker_ttl_ms = Some(30);
            options.idle_sweep_interval_ms = Some(10);
        });
        let turn = send(&adapter, "telegram-terminal-noisy-leak", message("run a noisy command and forget to release it"));
        until(|| harness.prompts(0) == 1).await;
        let server = harness.server(0);
        let (_, pid) = terminal(&harness, &server, "echo PID:$$; while :; do echo tick; sleep 0.005; done").await;
        server.respond_prompt();
        assert_eq!(turn.await.unwrap().text, "Kimi completed the request.");
        exits(pid).await;
        assert!(harness.killed(pid));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn never_admits_a_fork_while_a_turn_or_background_work_is_active() {
    run(async {
        let harness = Harness::configured(|server| *server.session_capabilities.borrow_mut() = json!({ "list": {}, "close": {}, "fork": {} }));
        let adapter = harness.adapter(|_| {});
        let turn = send(&adapter, "source", message("held"));
        until(|| harness.prompts(0) == 1).await;
        let state = || adapter.get_history_state("source", HistoryStateInput::default());
        let busy = state().await.unwrap();
        assert_eq!((busy.head, busy.blocked), (None, Some(HistoryBlocked::Busy)));
        let fork = adapter.fork_history("source", HistoryChange::default()).await.unwrap();
        assert_eq!(fork, HistoryResult::rejected(HistoryRejection::Busy));
        harness.server(0).respond_prompt();
        turn.await.unwrap();
        let worker = adapter.worker();
        worker.background_continuations.set("fixture", Rc::new(Continuation::new("fixture", "fixture".to_owned(), 0, false)));
        assert_eq!(state().await.unwrap().blocked, Some(HistoryBlocked::BackgroundWork));
        worker.background_continuations.clear();
        assert_eq!(harness.server(0).count("session/fork"), 0);
        adapter.destroy().await.unwrap();
    });
}

/// The harness of the side conversations: a killed Kimi ends.
fn side_harness() -> Rc<Harness> {
    let harness = Harness::configured(|server| *server.session_capabilities.borrow_mut() = json!({ "close": {}, "delete": {}, "fork": {} }));
    harness.close_on_kill.set(true);
    harness
}

async fn idle_parent(harness: &Rc<Harness>, adapter: &KimiAcpAdapter) {
    let turn = send(adapter, "tarobot-kimi", message("Remember GUAVA-9"));
    until(|| harness.prompts(0) == 1).await;
    harness.server(0).say("OK");
    harness.server(0).respond_prompt();
    let reply = turn.await.unwrap();
    assert_eq!((reply.text.as_str(), reply.session_id.as_deref()), ("OK", Some("kimi-session-1")));
}

fn side_input() -> OpenSideInput {
    OpenSideInput { source_session_id: "kimi-session-1".to_owned(), ..OpenSideInput::default() }
}

#[test]
fn refuses_a_side_conversation_while_a_turn_has_obtained_the_worker_but_not_prompted() {
    run(async {
        let harness = side_harness();
        let adapter = harness.adapter(|_| {});
        idle_parent(&harness, &adapter).await;
        let worker = adapter.worker();
        let turn = send(&adapter, "kimi-session-1", message("Main follow-up"));
        // The side open is issued exactly when the main turn has obtained its worker.
        while worker.turn_reservations.get() == 0 {
            tb_js::next_turn().await;
        }
        assert!(worker.pending_turn.is_none(), "the side conversation was opened too late");
        let refused = adapter.open_side_session(side_input()).await.err().expect("the side conversation is refused");
        assert!(refused.message().contains("busy"), "{}", refused.message());
        until(|| harness.prompts(0) == 2).await;
        assert!(!harness.killed(701));
        assert_eq!(harness.servers.borrow().len(), 1);
        harness.server(0).say("Done");
        harness.server(0).respond_prompt();
        assert_eq!(turn.await.unwrap().text, "Done");
        // The claim ends with the turn, so the now idle parent can be released.
        let side = adapter.open_side_session(side_input()).await.unwrap();
        assert!(harness.killed(701));
        side.dispose().await.unwrap();
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn settles_accepted_hook_events_before_judging_the_parent_idle() {
    run(async {
        let (root, harness) = (Directory::new(), side_harness());
        let accepted: Rc<RefCell<Option<KimiHookEvent>>> = Rc::default();
        let adapter = harness.adapter(|options| {
            options.engine_home_path = Some(root.text());
            options.hook_relay_enabled = Some(true);
            let accepted = accepted.clone();
            options.start_hook_relay = Some(Rc::new(move |_, deliver| {
                let accepted = accepted.clone();
                let relay: Rc<dyn KimiHookRelayRuntime> = Rc::new(Relay {
                    env: vec![
                        (KIMI_HOOK_RELAY_URL_ENV.to_owned(), "http://127.0.0.1:9/unused".to_owned()),
                        (KIMI_HOOK_RELAY_TOKEN_ENV.to_owned(), "fixture".to_owned()),
                    ],
                    // A real relay answers 202 before its handler runs; draining runs it.
                    drain: Box::new(move || {
                        let (event, deliver) = (accepted.borrow_mut().take(), deliver.clone());
                        event.map_or_else(|| Promise::resolved(()), |event| Promise::start(deliver(event)))
                    }),
                    on_close: Box::new(|| Promise::resolved(())),
                });
                Box::pin(async move { Ok(relay) })
            }));
        });
        idle_parent(&harness, &adapter).await;
        *accepted.borrow_mut() = Some(KimiHookEvent {
            session_id: "kimi-session-1".to_owned(),
            cwd: None,
            hook: KimiHook::TaskStarted {
                task_id: "bg-1".to_owned(),
                kind: Some("process".to_owned()),
                description: Some("Build".to_owned()),
                status: None,
                detached: Some(true),
                started_at: None,
            },
        });
        let refused = adapter.open_side_session(side_input()).await.err().expect("the side conversation is refused");
        assert!(refused.message().contains("busy"), "{}", refused.message());
        assert!(accepted.borrow().is_none());
        assert!(!harness.killed(701));
        assert_eq!(harness.servers.borrow().len(), 1);
        adapter.destroy().await.unwrap();
    });
}

/// The title process of a scripted Kimi: answers `--version` and one prompt, and notes the command line.
#[cfg(unix)]
fn title_process(args: &[String], seen: &Rc<RefCell<Vec<Vec<String>>>>) -> tb_engine_kit::ChildProcess {
    let fake = FakeChild::new(1_000_080_000);
    let child = fake.child.clone();
    let is_probe = args.iter().any(|arg| arg == "--version");
    if !is_probe {
        seen.borrow_mut().push(args.to_vec());
    }
    let answer = if is_probe { "2.11.0\n".to_owned() } else { stringify(&json!({ "role": "assistant", "content": "{}" })) + "\n" };
    fake.stdin().on_data(|_| ());
    let process = fake.clone();
    fake.stdin().on_end(move || {
        drop(process.stdout().write(answer.clone()));
        process.exit(Some(0), None);
    });
    child
}

#[cfg(unix)]
#[test]
fn a_title_uses_the_model_of_the_live_conversation_and_leaves_its_process_alone() {
    run(async {
        let (root, harness) = (Directory::new(), Harness::new());
        std::fs::write(root.0.join("config.toml"), "default_model = \"native\"\n").unwrap();
        let config = root.0.join("bot.json");
        let configure = |model: &str| std::fs::write(&config, stringify(&json!({ "engine": "kimi", "model": model }))).unwrap();
        configure("kimi-k2.5");
        let seen: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
        let adapter = harness.adapter(|options| {
            options.engine_home_path = Some(root.text());
            options.config_path = Some(config.to_string_lossy().into_owned());
            let (conversation, seen) = (options.spawn.take().unwrap(), seen.clone());
            options.spawn =
                Some(Rc::new(
                    move |command, args, options| {
                        if args.iter().any(|arg| arg == "acp") { conversation(command, args, options) } else { Ok(title_process(args, &seen)) }
                    },
                ));
        });
        let title_of = async |session: &str| {
            let input = OpenTitleInput { source_session_id: session.to_owned(), ..OpenTitleInput::default() };
            let title = adapter.open_title_session(input).await.unwrap();
            let question = tb_engine_api::SideMessage {
                text: "the excerpts".to_owned(),
                attachments: vec![],
                app_platform_tools: None,
                turn_instructions: None,
                on_engine_event: Rc::new(|_| Promise::resolved(())),
                abort_signal: AbortController::new().signal(),
            };
            assert_eq!(title.send(question).await.unwrap().text, "{}");
            title.dispose().await.unwrap();
            let args = seen.borrow_mut().pop().unwrap();
            args.into_iter().find(|arg| arg.starts_with("--model"))
        };
        idle_parent(&harness, &adapter).await;
        let before = harness.server(0).received.borrow().len();
        configure("kimi-default");
        assert_eq!(title_of("kimi-session-1").await.as_deref(), Some("--model=kimi-k2.5"));
        // No process is up for this one: the Bot's model, else the one of Kimi's own configuration.
        assert_eq!(title_of("another").await.as_deref(), Some("--model=kimi-default"));
        configure("");
        assert_eq!(title_of("another").await.as_deref(), Some("--model=native"));
        assert_eq!(harness.server(0).received.borrow().len(), before);
        assert!(!harness.killed(701));
        assert_eq!(harness.servers.borrow().len(), 1);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn reconfiguration_cannot_replace_a_worker_reviewing_a_stopped_task() {
    run_paused(async {
        let (harness, root) = (Harness::new(), Directory::new());
        let adapter = harness.adapter(|_| {});
        let id = "durable-session";
        let first = send(&adapter, id, message("prepare"));
        until(|| harness.prompts(0) == 1).await;
        harness.server(0).respond_prompt();
        first.await.unwrap();

        // The task itself has stopped. Its late review still owns the session
        // until a terminal hook arrives, even after ownership was resolved.
        let worker = adapter.worker();
        adapter.0.mark_ignored_kimi_hook_turn(&worker, "late-review", tb_js::time::now_ms(), false);
        let result = adapter.0.get_or_create_worker(id.to_owned(), &root.text(), &RuntimeOptions::default(), "changed", None, &[]).await;
        let Err(error) = result else { panic!("reconfigured a live review") };
        assert!(error.is("KimiPromptBusyError"));
        assert!(!harness.killed(701));
        assert_eq!(harness.servers.borrow().len(), 1);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn reconfiguration_waits_for_exit_before_starting_a_replacement() {
    run_paused(async {
        for workspace in [true, false] {
            let (harness, root) = (Harness::new(), Directory::new());
            let adapter = harness.adapter(|_| {});
            let id = "durable-session";
            let first = send(&adapter, id, message("prepare"));
            until(|| harness.prompts(0) == 1).await;
            harness.server(0).respond_prompt();
            first.await.unwrap();
            let mut input = message("reload");
            if workspace {
                input.workspace_override = Some(root.text());
            } else {
                input.engine_override = Some(tb_engine_api::EngineOverride { effort: Some(tb_engine_api::Effort::High), ..Default::default() });
            }
            let next = send(&adapter, id, input);
            until(|| harness.killed(701)).await;
            settle().await;
            assert!(adapter.session_restart_pending(id).is_some());
            assert_eq!(harness.servers.borrow().len(), 1);
            harness.server(0).fake.exit(Some(0), None);
            until(|| harness.prompts(1) == 1).await;
            harness.server(1).respond_prompt();
            next.await.unwrap();
            assert!(adapter.session_restart_pending(id).is_none());
            adapter.destroy().await.unwrap();
        }
    });
}

#[test]
fn reconfiguration_rechecks_the_foreground_claim_after_relay_drain() {
    run(async {
        let (root, harness) = (Directory::new(), Harness::new());
        let gate = Deferred::new();
        let waiting = Rc::new(Cell::new(false));
        let adapter = harness.adapter(|options| {
            options.engine_home_path = Some(root.text());
            options.hook_relay_enabled = Some(true);
        });
        let id = "durable-session";
        let first = send(&adapter, id, message("prepare"));
        until(|| harness.prompts(0) == 1).await;
        harness.server(0).respond_prompt();
        first.await.unwrap();
        let worker = adapter.worker();
        assert!(worker.hook_relay_active);
        let (observed, ready) = (waiting.clone(), gate.promise());
        adapter.0.hook_relay_runtime.set(Some(Rc::new(Relay {
            env: Vec::new(),
            drain: Box::new(move || {
                observed.set(true);
                ready.clone()
            }),
            on_close: Box::new(|| Promise::resolved(())),
        })));
        let next = send(&adapter, id, UserMessageInput { workspace_override: Some(root.text()), ..message("move") });
        until(|| waiting.get()).await;
        worker.turn_reservations.set(1);
        gate.resolve(());
        until(|| next.is_settled() || harness.killed(701)).await;
        assert!(!harness.killed(701));
        assert!(next.await.is_err());
        worker.turn_reservations.set(0);
        adapter.destroy().await.unwrap();
    });
}
