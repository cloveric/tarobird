//! An adapter over fake Pi processes and a fake bridge extension on the real
//! bridge socket.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::{AdapterResponse, ApprovalDecision, ApprovalRequest, EngineAdapter, EngineStreamEvent, Locale, SteerInput, UserMessageInput};
use tb_engine_kit::Env;
use tb_engine_kit::child::Pipe;
use tb_engine_kit::native_app_pipe::NativeAppPipe;
use tb_engine_pi::pi_bridge_host::{
    PiApprovalAnswer, PiApprovalRequest, PiBridgeEndpoint, PiBridgeEndpointOptions, PiBridgeEvent, PiBridgeHandler, open_pi_bridge_endpoint,
};
use tb_engine_pi::pi_native_types::{PiNativeControls, PiNativeEvent};
use tb_engine_pi::pi_rpc_adapter::{PiRpcAdapter, PiRpcAdapterOptions};
use tb_engine_pi::pi_rpc_client::{PiCatalogCurrent, PiCatalogSnapshot, PiLaunchSpec};
use tb_engine_pi::pi_rpc_protocol::PiModelRef;
use tb_js::json::{ValueExt, stringify};
use tb_js::promise::LocalFuture;
use tb_js::{AbortController, JsError, Promise, Res, Value, json, spawn};

pub use crate::fake_pi::*;

/// Runs a test on one thread, like the worker.
pub fn run<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async { tokio::time::timeout(Duration::from_secs(40), work).await.expect("the test hangs") })
}

pub async fn pause(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

pub async fn wait_for(what: impl Fn() -> bool) {
    for _ in 0..1_500 {
        if what() {
            return;
        }
        pause(2).await;
    }
    panic!("Condition was not met in time");
}

/// Runs beside the test, from now on.
pub fn go<T: Clone + 'static>(work: impl Future<Output = Res<T>> + 'static) -> Promise<T> {
    Promise::start(work)
}

pub struct TempDir(pub String);

impl TempDir {
    pub fn new(name: &str) -> Self {
        let root = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("{name}-{}", tb_js::hash::random_hex(4)));
        std::fs::create_dir_all(&root).unwrap();
        Self(root.to_string_lossy().into_owned())
    }

    pub fn path(&self, name: &str) -> String {
        format!("{}/{name}", self.0)
    }

    pub fn dir(&self, name: &str) -> String {
        std::fs::create_dir_all(self.path(name)).unwrap();
        self.path(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn write(path: &str, text: &str) {
    std::fs::create_dir_all(std::path::Path::new(path).parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

pub fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// The extension's end of the bridge.
pub struct FakeBridge {
    pub handler: Rc<dyn PiBridgeHandler>,
    pub gates: RefCell<Vec<bool>>,
    pub installed: RefCell<Vec<Value>>,
    pub controls: RefCell<Vec<Value>>,
    pub labels: RefCell<Vec<Value>>,
    pub mcp_servers: RefCell<Vec<Value>>,
    pub cancel_control: Cell<bool>,
    pub skip_install: Cell<bool>,
    pub settings: RefCell<Value>,
    pub search_registration: Option<Rc<dyn Fn() -> LocalFuture<'static, ()>>>,
    pipe: RefCell<Option<NativeAppPipe>>,
}

impl FakeBridge {
    fn answer(self: &Rc<Self>, method: &str, payload: Option<Value>) -> Promise<Option<Value>> {
        let payload = payload.unwrap_or_default();
        let answer = match method {
            "policy" => {
                self.gates.borrow_mut().push(payload["gate"] == true);
                json!({ "gate": payload["gate"] })
            }
            "install-tools" => {
                self.installed.borrow_mut().push(payload["definitions"].clone());
                let names: Vec<Value> = payload["definitions"].as_array().unwrap().iter().map(|tool| tool["name"].clone()).collect();
                if self.skip_install.get() { json!({ "installed": [], "skipped": names }) } else { json!({ "installed": names, "skipped": [] }) }
            }
            "tools" => json!({ "tools": [{ "name": "read", "active": true, "exposure": "direct", "origin": "builtin" }] }),
            "set-active-tools" => {
                let tools = payload["names"].as_array().unwrap().iter().map(|name| json!({ "name": name, "active": true, "origin": "other" }));
                json!({ "tools": tools.collect::<Vec<_>>() })
            }
            "mcp-servers" => {
                self.mcp_servers.borrow_mut().push(payload["servers"].clone());
                let names: Vec<Value> = payload["servers"].as_array().unwrap().iter().map(|server| server["name"].clone()).collect();
                let wait = self.search_registration.clone();
                return Promise::start(async move {
                    if let Some(wait) = wait {
                        wait().await;
                    }
                    Ok(Some(json!({ "registered": names })))
                });
            }
            "label" => {
                self.labels.borrow_mut().push(payload);
                json!({ "ok": true })
            }
            "settings" => json!({ "settings": *self.settings.borrow() }),
            other => return Promise::rejected(JsError::new(format!("unexpected {other}"))),
        };
        Promise::resolved(Some(answer))
    }

    async fn connect(self: Rc<Self>, address: String, token: String) {
        let socket = tokio::net::UnixStream::connect(address).await.unwrap();
        let socket = Pipe::from_socket(socket);
        let bridge = Rc::downgrade(&self);
        let serve = move |method: String, payload, _| bridge.upgrade().unwrap().answer(&method, payload);
        let pipe = NativeAppPipe::new(socket.clone(), socket, Rc::new(serve), None);
        *self.pipe.borrow_mut() = Some(pipe.clone());
        pipe.request("hello", Some(json!({ "token": token, "protocol": 1 })), None, None).await.unwrap();
    }

    /// `/tarobird-bridge <id>` reached the extension.
    fn run_control(self: &Rc<Self>, id: &str) {
        let (bridge, id) = (self.clone(), id.to_owned());
        spawn(async move {
            let pipe = bridge.pipe.borrow().clone().unwrap();
            let claimed = pipe.request("control-claim", Some(json!({ "id": id })), None, None).await.unwrap().unwrap_or_default();
            bridge.controls.borrow_mut().push(claimed["request"].clone());
            let result = if bridge.cancel_control.get() { json!({ "cancelled": true }) } else { json!({}) };
            let _ = pipe.request("control-result", Some(json!({ "id": id, "result": result })), None, None).await;
        });
    }

    pub async fn approve(&self, request: PiApprovalRequest) -> PiApprovalAnswer {
        self.handler.approve(request, AbortController::new().signal()).await.unwrap()
    }
}

pub fn wants(origin: &str, tool: &str) -> PiApprovalRequest {
    PiApprovalRequest {
        tool_name: tool.to_owned(),
        tool_call_id: format!("call-{tool}"),
        origin: origin.to_owned(),
        input: json!({ "command": "ls" }),
        input_truncated: false,
    }
}

/// The bridges of a rig, for scripts that are written before it exists.
#[derive(Clone, Default)]
pub struct Bridges(Rc<RefCell<Vec<Rc<FakeBridge>>>>);

impl Bridges {
    pub fn last(&self) -> Rc<FakeBridge> {
        self.0.borrow().last().unwrap().clone()
    }
}

/// What a test sets up; everything has a default.
pub struct Setup {
    pub bridges: Bridges,
    pub pi: Rc<dyn Fn(usize, &[String]) -> Script>,
    pub bridge: bool,
    pub bridge_connects: bool,
    /// `None` runs without a configuration file.
    pub config: Option<Value>,
    pub options: Box<dyn FnOnce(&mut PiRpcAdapterOptions)>,
    /// provider, model id, thinking level
    pub native_default: Option<(String, String, String)>,
    /// Bridge events that arrive while Pi is still starting, before the adapter has a worker for the process.
    pub startup_events: Vec<PiBridgeEvent>,
    /// Holds the answer to the search server registration, the last wait before a started process is handed out.
    pub search_registration: Option<Rc<dyn Fn() -> LocalFuture<'static, ()>>>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            bridges: Bridges::default(),
            pi: Rc::new(|_, _| Script::default()),
            bridge: true,
            bridge_connects: true,
            config: Some(json!({ "approvalMode": "bypass" })),
            options: Box::new(|_| {}),
            native_default: Some(("fakeprov".into(), "dup-model".into(), "medium".into())),
            startup_events: Vec::new(),
            search_registration: None,
        }
    }
}

impl Setup {
    pub fn pi(script: Script) -> Self {
        Self { pi: Rc::new(move |_, _| script.clone()), ..Self::default() }
    }

    pub fn each(script: impl Fn(usize, &[String]) -> Script + 'static) -> Self {
        Self { pi: Rc::new(script), ..Self::default() }
    }

    /// A script that talks to the bridge.
    pub fn with_bridge(script: impl FnOnce(Bridges) -> Script) -> Self {
        let bridges = Bridges::default();
        Self { bridges: bridges.clone(), ..Self::pi(script(bridges)) }
    }

    pub fn config(mut self, config: Value) -> Self {
        self.config = Some(config);
        self
    }

    pub fn options(mut self, options: impl FnOnce(&mut PiRpcAdapterOptions) + 'static) -> Self {
        self.options = Box::new(options);
        self
    }

    pub fn native_default(mut self, native: Option<(&str, &str, &str)>) -> Self {
        self.native_default = native.map(|(provider, model, level)| (provider.into(), model.into(), level.into()));
        self
    }

    pub async fn rig(self) -> Rig {
        rig(self).await
    }
}

pub struct Rig {
    pub adapter: PiRpcAdapter,
    pub spawner: Spawner,
    pub bridges: Bridges,
    pub root: TempDir,
    pub state_dir: String,
    pub workspace: String,
    pub config_path: String,
    pub catalog_calls: Rc<Cell<usize>>,
    pub startup_approvals: Rc<RefCell<Vec<PiApprovalAnswer>>>,
}

pub async fn rig(input: Setup) -> Rig {
    let root = TempDir::new("pi-adapter");
    let (state_dir, workspace) = (root.dir("state"), root.dir("ws"));
    let config_path = format!("{state_dir}/config.json");
    let bridges = input.bridges.clone();
    let startup_approvals: Rc<RefCell<Vec<PiApprovalAnswer>>> = Rc::default();
    let (script, controlled) = (input.pi.clone(), bridges.clone());
    let spawner = Spawner::new(move |index, args| {
        let mut script = script(index, args);
        let (own, bridges) = (script.command.take(), controlled.clone());
        script.command = Some(Rc::new(move |command, pi| {
            if command["type"] == "prompt"
                && let Some(id) = command.str_prop("message").and_then(|text| text.strip_prefix("/tarobird-bridge "))
            {
                let bridge = bridges.last();
                pi.respond(command, json!({ "disposition": "handled" }));
                bridge.run_control(id);
                return true;
            }
            own.as_ref().is_some_and(|own| own(command, pi))
        }));
        script
    });
    let mut env = Env::new();
    env.set("PI_CODING_AGENT_DIR", root.path("agent"));
    let mut options = PiRpcAdapterOptions::new(PiLaunchSpec { command: "pi".into(), args: vec![] }, workspace.clone(), state_dir.clone(), env);
    if let Some(config) = &input.config {
        write(&config_path, &stringify(&with(json!({ "engine": "pi" }), config.clone())));
        options.config_path = Some(config_path.clone());
    }
    options.bridge_extension_path = Some(input.bridge.then(|| "/synthetic/dist/pi-bridge-extension.js".to_owned()));
    options.spawn_fn = Some(spawner.spawn_fn());
    let killer = spawner.clone();
    options.kill_process_tree_fn = Some(Rc::new(move |pid| {
        killer.kill_tree(pid);
        Promise::resolved(())
    }));
    let (kept, approvals) = (bridges.clone(), startup_approvals.clone());
    let (events, connects, registration) = (Rc::new(input.startup_events), input.bridge_connects, input.search_registration);
    options.open_bridge_fn = Some(Rc::new(move |input: PiBridgeEndpointOptions| {
        let (kept, approvals, events, registration) = (kept.clone(), approvals.clone(), events.clone(), registration.clone());
        Box::pin(async move {
            let handler = input.handler.clone();
            let endpoint: PiBridgeEndpoint = open_pi_bridge_endpoint(input).await?;
            let bridge = Rc::new(FakeBridge {
                handler: handler.clone(),
                gates: RefCell::default(),
                installed: RefCell::default(),
                controls: RefCell::default(),
                labels: RefCell::default(),
                mcp_servers: RefCell::default(),
                cancel_control: Cell::new(false),
                skip_install: Cell::new(false),
                settings: RefCell::new(json!({})),
                search_registration: registration,
                pipe: RefCell::default(),
            });
            kept.0.borrow_mut().push(bridge.clone());
            for event in events.iter() {
                handler.on_event(event.clone());
            }
            let early = PiApprovalRequest { tool_call_id: "early".into(), input: json!({}), ..wants("builtin", "bash") };
            let early = bridge.approve(early).await;
            approvals.borrow_mut().push(early);
            if connects {
                let [(_, address), (_, token)] = endpoint.env();
                spawn(bridge.connect(address.to_owned(), token.to_owned()));
            } else {
                endpoint.dispose();
            }
            Ok(endpoint)
        })
    }));
    let catalog_calls = Rc::new(Cell::new(0));
    let (calls, native) = (catalog_calls.clone(), input.native_default);
    options.query_catalog_fn = Some(Rc::new(move |_| {
        calls.set(calls.get() + 1);
        let current = native.clone().map(|(provider, model_id, thinking_level)| PiCatalogCurrent { provider, model_id, thinking_level });
        Box::pin(async move { Ok(PiCatalogSnapshot { models: vec![], current }) })
    }));
    options.idle_sweep_interval_ms = Some(0);
    options.cancel_grace_ms = Some(80);
    options.startup_timeout_ms = Some(500);
    options.turn_timeout_ms = Some(None);
    options.inactivity_timeout_ms = Some(None);
    (input.options)(&mut options);
    Rig { adapter: PiRpcAdapter::new(options), spawner, bridges, root, state_dir, workspace, config_path, catalog_calls, startup_approvals }
}

impl Rig {
    pub async fn session(&self) -> String {
        self.adapter.create_session(1).await.unwrap()
    }

    pub fn pi(&self) -> Pi {
        self.spawner.last()
    }

    /// Until the first process is running something, and the adapter has read that it is.
    pub async fn running(&self) {
        wait_for(|| self.spawner.count() > 0 && self.spawner.at(0).running()).await;
        pause(10).await;
    }

    pub fn bridge(&self) -> Rc<FakeBridge> {
        self.bridges.last()
    }

    pub fn native(&self) -> Rc<dyn PiNativeControls> {
        self.adapter.native()
    }

    pub fn write_config(&self, config: Value) {
        write(&self.config_path, &stringify(&with(json!({ "engine": "pi" }), config)));
    }

    /// Sends a message now, beside the test.
    pub fn send(&self, session_id: &str, message: &Message) -> Promise<AdapterResponse> {
        let (adapter, session_id, input) = (self.adapter.clone(), session_id.to_owned(), message.input.clone());
        go(async move { adapter.send_user_message(&session_id, input).await })
    }

    pub async fn say(&self, session_id: &str, text: &str) -> AdapterResponse {
        self.send(session_id, &message(text)).await.unwrap()
    }

    pub async fn fails(&self, session_id: &str, message: &Message) -> JsError {
        self.send(session_id, message).await.expect_err("Expected a rejection")
    }

    pub fn steer(&self, session_id: &str, text: &str) -> Promise<bool> {
        self.steer_with(session_id, text, false)
    }

    /// `throw`: `throwOnError`
    pub fn steer_with(&self, session_id: &str, text: &str, throw: bool) -> Promise<bool> {
        let (adapter, session_id) = (self.adapter.clone(), session_id.to_owned());
        let input = SteerInput { media: Vec::new(), text: text.to_owned(), throw_on_error: throw, on_outcome: None, native_input: None };
        go(async move { adapter.steer_active_turn(&session_id, input).await })
    }

    pub async fn sweep(&self) {
        let _ = self.adapter.sweep_idle_workers().await;
    }

    pub fn sessions_dir(&self) -> String {
        self.root.dir("state/pi/sessions")
    }

    /// The bookkeeping of a session.
    pub fn record(&self, session_id: &str) -> Value {
        let state: Value = serde_json::from_str(&read(&format!("{}/pi/state.json", self.state_dir))).unwrap();
        state["sessions"][session_id].clone()
    }

    /// Who chose the model, `provider/model` and the thinking level.
    pub async fn chosen(&self, session_id: &str) -> (&'static str, String, String) {
        let state = self.native().get_state(session_id).await.unwrap();
        let model = state.model.map_or_else(String::new, |model| format!("{}/{}", model.provider, model.model_id));
        (state.model_source.as_str(), model, state.thinking_level)
    }

    /// The warnings and notices shown for this session from now on.
    pub fn notices(&self, session_id: &str) -> Rc<RefCell<Vec<(String, String)>>> {
        let seen: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
        let sink = seen.clone();
        std::mem::forget(self.native().subscribe(
            session_id,
            Rc::new(move |event| {
                if let PiNativeEvent::Notify { level, text } = event {
                    sink.borrow_mut().push((level.clone(), text.clone()));
                }
            }),
        ));
        seen
    }

    pub fn watch(&self, session_id: &str) -> Rc<RefCell<Vec<PiNativeEvent>>> {
        let seen: Rc<RefCell<Vec<PiNativeEvent>>> = Rc::default();
        let sink = seen.clone();
        std::mem::forget(self.native().subscribe(session_id, Rc::new(move |event| sink.borrow_mut().push(event.clone()))));
        seen
    }
}

pub type Events = Rc<RefCell<Vec<Value>>>;

pub struct Message {
    pub input: UserMessageInput,
    pub events: Events,
}

/// The owner's own message, typed as given. Tests of other sources change `input.authored_text`.
pub fn message(text: &str) -> Message {
    let events = Events::default();
    let sink = events.clone();
    let input = UserMessageInput {
        text: text.to_owned(),
        authored_text: Some(text.to_owned()),
        locale: Some(Locale::En),
        on_engine_event: Some(Rc::new(move |event: EngineStreamEvent| {
            // Numbers as JSON text has them: `5`, not `5.0`.
            sink.borrow_mut().push(serde_json::from_str(&stringify(&serde_json::to_value(&event).unwrap())).unwrap());
            Promise::resolved(())
        })),
        ..UserMessageInput::default()
    };
    Message { input, events }
}

impl Message {
    pub fn set(mut self, change: impl FnOnce(&mut UserMessageInput)) -> Self {
        change(&mut self.input);
        self
    }

    pub fn stopped_by(self, stop: &AbortController) -> Self {
        let signal = stop.signal();
        self.set(|input| input.abort_signal = Some(signal))
    }

    /// Answers every question with what `decide` says; returns the questions.
    pub fn asks(mut self, decide: impl Fn(&ApprovalRequest) -> ApprovalDecision + 'static) -> (Self, Asked) {
        let asked = Asked::default();
        let sink = asked.clone();
        self.input.on_approval_request = Some(Rc::new(move |request| {
            let decision = decide(&request);
            sink.0.borrow_mut().push(request);
            Box::pin(async move { Ok(decision) })
        }));
        (self, asked)
    }

    /// Asks something that is answered later, or never.
    pub fn asks_later(mut self, decide: impl Fn(ApprovalRequest) -> LocalFuture<'static, Res<ApprovalDecision>> + 'static) -> Self {
        self.input.on_approval_request = Some(Rc::new(decide));
        self
    }

    pub fn kinds(&self) -> Vec<String> {
        self.events.borrow().iter().map(|event| event["type"].as_str().unwrap().to_owned()).collect()
    }

    pub fn of(&self, kind: &str) -> Vec<Value> {
        self.events.borrow().iter().filter(|event| event["type"] == kind).cloned().collect()
    }

    /// The texts of `assistant_text`.
    pub fn texts(&self) -> Vec<String> {
        self.of("assistant_text").iter().map(|event| event["text"].as_str().unwrap().to_owned()).collect()
    }

    pub fn text(&self) -> String {
        self.texts().join("\n")
    }

    pub fn json(&self) -> String {
        stringify(&Value::Array(self.events.borrow().clone()))
    }
}

#[derive(Clone, Default)]
pub struct Asked(pub Rc<RefCell<Vec<ApprovalRequest>>>);

impl Asked {
    pub fn count(&self) -> usize {
        self.0.borrow().len()
    }

    pub fn last(&self) -> ApprovalRequest {
        self.0.borrow().last().unwrap().clone()
    }

    /// The first question of the last form.
    pub fn question(&self) -> Value {
        self.last().tool_input["questions"][0].clone()
    }

    pub fn tools(&self) -> Vec<String> {
        self.0.borrow().iter().map(|request| request.tool_name.clone()).collect()
    }
}

pub fn allow() -> ApprovalDecision {
    ApprovalDecision::Allow { session: false, updated_input: None, on_answer_progress: None }
}

pub fn allow_session() -> ApprovalDecision {
    ApprovalDecision::Allow { session: true, updated_input: None, on_answer_progress: None }
}

/// Allowed with the form as the card returned it.
pub fn answer(updated_input: Value) -> ApprovalDecision {
    ApprovalDecision::Allow { session: false, updated_input: Some(updated_input), on_answer_progress: None }
}

/// The answer under the question's own text, as the shared form gives it.
pub fn answer_label(request: &ApprovalRequest, label: &str) -> ApprovalDecision {
    let question = request.tool_input["questions"][0]["question"].as_str().unwrap().to_owned();
    answer(json!({ "answers": { question: label } }))
}

/// The first question of a form.
pub fn question(request: &ApprovalRequest) -> Value {
    request.tool_input["questions"][0].clone()
}

pub fn contains(text: &str, part: &str) {
    assert!(text.contains(part), "{part:?} is missing in {text:?}");
}

pub fn lacks(text: &str, part: &str) {
    assert!(!text.contains(part), "{part:?} is in {text:?}");
}

/// The commands of a stop, in the order they were sent.
pub fn stops(pi: &Pi) -> Vec<String> {
    pi.kinds().into_iter().filter(|kind| kind == "clear_queue" || kind == "abort").collect()
}

/// A stop signal ended this work.
pub fn is_abort<T>(result: Res<T>) {
    match result {
        Ok(_) => panic!("Expected an abort"),
        Err(error) => assert_eq!(error.name(), "AbortError", "{error}"),
    }
}

pub fn refused<T>(result: Res<T>) -> JsError {
    match result {
        Ok(_) => panic!("Expected a rejection"),
        Err(error) => error,
    }
}

/// `provider/model` of every `set_model`.
pub fn models(pi: &Pi) -> Vec<String> {
    pi.sent("set_model").iter().map(|command| format!("{}/{}", command["provider"].as_str().unwrap(), command["modelId"].as_str().unwrap())).collect()
}

pub fn levels(pi: &Pi) -> Vec<Value> {
    pi.sent("set_thinking_level").iter().map(|command| command["level"].clone()).collect()
}

/// This field of every command of this type.
pub fn field(pi: &Pi, kind: &str, name: &str) -> Vec<Value> {
    pi.sent(kind).iter().map(|command| command[name].clone()).collect()
}

/// Bypass mode with this model and effort; empty leaves one out.
pub fn config(model: &str, effort: &str) -> Value {
    let mut config = json!({ "approvalMode": "bypass" });
    if !model.is_empty() {
        config["model"] = model.into();
    }
    if !effort.is_empty() {
        config["effort"] = effort.into();
    }
    config
}

pub fn normal() -> Value {
    json!({ "approvalMode": "normal" })
}

pub fn choice(provider: &str, model: &str) -> Option<PiModelRef> {
    Some(PiModelRef::new(provider, model))
}

/// The first line of a session file.
pub fn session_header(id: &str, cwd: &str) -> String {
    format!("{}\n", stringify(&json!({ "type": "session", "version": 3, "id": id, "timestamp": "2026-01-01T00:00:00.000Z", "cwd": cwd })))
}
