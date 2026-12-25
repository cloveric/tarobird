//! `src/codex/claude-app-mcp.ts`
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use indexmap::IndexMap;
use tb_engine_api::{AppPlatformTools, ToolCall, ToolCallResult, ToolDefinition};
use tb_engine_kit::app_artifact_args::{BackgroundArtifactCall, artifact_args, parse_background_artifact_call};
use tb_js::json::{ValueExt, stringify};
use tb_js::promise::LocalFuture;
use tb_js::string::locale_compare;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, hash, json, obj, re};

pub const CLAUDE_APP_MCP_SERVER: &str = "tarocub_app";
const PREFIX: &str = "mcp__tarocub_app__";
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const INITIALIZE_TIMEOUT_MS: u64 = 60_000;

/// `reason` is `rejected` or `timeout`.
pub const INITIALIZATION_ERROR: &str = "ClaudeAppMcpInitializationError";

fn initialization_error(message: &str, reason: &str) -> JsError {
    JsError::class(&[INITIALIZATION_ERROR], message).with("reason", reason)
}

pub fn claude_app_instructions(text: &str) -> String {
    re!(r"\b(app_send_file|app_send_batch|app_capability|app_show_widget|app_canvas_agent|app_plugin_agent)\b", "g")
        .replace_all_with(text, |name| format!("{PREFIX}{}", name.at(1)))
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|a, b| locale_compare(a.0, b.0));
            Value::Object(entries.into_iter().map(|(key, value)| (key.clone(), sorted(value))).collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// JSON with the keys of every object in order.
fn canonical(value: &Value) -> String {
    stringify(&sorted(value))
}

fn definition_key(definitions: &[ToolDefinition]) -> String {
    canonical(&json!(definitions))
}

fn arguments_or_empty(args: Option<&Value>) -> Value {
    args.filter(|args| !args.is_null()).cloned().unwrap_or_else(|| obj! {})
}

type Run = Rc<dyn Fn(AbortSignal) -> LocalFuture<'static, Res<ToolCallResult>>>;
/// Files queued by a review, in the order their tool uses streamed. A slot is
/// empty until the matching SDK call arrives.
pub type ArtifactSlots = Rc<RefCell<IndexMap<String, Option<BackgroundArtifactCall>>>>;
type Execution = Promise<(ToolCallResult,)>;

#[derive(Clone)]
struct Binding {
    name: String,
    arguments: String,
    signal: AbortSignal,
    is_current: Option<Rc<dyn Fn() -> bool>>,
    run: Run,
    execution: Rc<RefCell<Option<Execution>>>,
}

struct Inner {
    definitions: Rc<Vec<ToolDefinition>>,
    definition_key: String,
    write: Box<dyn Fn(Value)>,
    on_activity: Option<Rc<dyn Fn()>>,
    ready: Deferred<()>,
    initialize_id: String,
    bindings: RefCell<IndexMap<String, Binding>>,
    /// The turns whose end drops their bindings, by a number of their own.
    turn_signals: RefCell<IndexMap<u64, AbortSignal>>,
    next_turn: Cell<u64>,
    calls: RefCell<IndexMap<String, AbortController>>,
    rpc_calls: RefCell<HashMap<String, Vec<AbortController>>>,
    timer: RefCell<Option<Timer>>,
    acknowledged: Cell<bool>,
    listed: Cell<bool>,
    closed: Cell<bool>,
}

/// SDK MCP over Claude's existing private stdio control channel. No listener,
/// global MCP edits or model-controlled recipient. Native actions require a
/// matching foreground tool_use. Teamwork review bindings only queue file intents.
#[derive(Clone)]
pub struct ClaudeAppMcp(Rc<Inner>);

struct Rpc<'a> {
    id: Option<&'a Value>,
    method: &'a str,
    params: Option<&'a Value>,
}

/// `rpcSchema`
fn read_rpc(message: Option<&Value>) -> Option<Rpc<'_>> {
    let message = message?;
    let id = message.prop("id");
    let params = message.prop("params");
    let valid = message.str_prop("jsonrpc") == Some("2.0") && id.is_none_or(|id| id.is_string() || id.is_number()) && params.is_none_or(Value::is_object);
    Some(Rpc { id, method: message.str_prop("method").filter(|_| valid)?, params })
}

fn same_controller(a: &AbortController, b: &AbortController) -> bool {
    a.signal().same(&b.signal())
}

impl ClaudeAppMcp {
    pub fn new(definitions: Rc<Vec<ToolDefinition>>, write: impl Fn(Value) + 'static, on_activity: Option<Rc<dyn Fn()>>) -> Self {
        Self(Rc::new(Inner {
            definition_key: definition_key(&definitions),
            definitions,
            write: Box::new(write),
            on_activity,
            ready: Deferred::new(),
            initialize_id: format!("tarocub-app-{}", hash::uuid()),
            bindings: RefCell::default(),
            turn_signals: RefCell::default(),
            next_turn: Cell::new(0),
            calls: RefCell::default(),
            rpc_calls: RefCell::default(),
            timer: RefCell::default(),
            acknowledged: Cell::new(false),
            listed: Cell::new(false),
            closed: Cell::new(false),
        }))
    }

    pub fn ready(&self) -> Promise<()> {
        self.0.ready.promise()
    }

    pub fn same(&self, other: &ClaudeAppMcp) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub fn matches(&self, tools: &AppPlatformTools) -> bool {
        Rc::ptr_eq(&self.0.definitions, &tools.definitions) || self.0.definition_key == definition_key(&tools.definitions)
    }

    pub fn owns(&self, name: &str) -> bool {
        !self.0.closed.get() && name.strip_prefix(PREFIX).is_some_and(|name| self.0.definitions.iter().any(|tool| tool.name == name))
    }

    pub fn start(&self) {
        let inner = Rc::downgrade(&self.0);
        *self.0.timer.borrow_mut() = Some(set_timeout(INITIALIZE_TIMEOUT_MS, move || {
            if let Some(inner) = inner.upgrade() {
                Self(inner).close(Some(initialization_error("Claude App tools initialization timed out", "timeout")));
            }
        }));
        (self.0.write)(json!({ "type": "control_request", "request_id": self.0.initialize_id, "request": { "subtype": "initialize" } }));
    }

    fn check_ready(&self) {
        if self.0.acknowledged.get() && self.0.listed.get() {
            self.0.timer.borrow_mut().take();
            self.0.ready.resolve(());
        }
    }

    pub fn observe(&self, id: &str, name: &str, args: Option<&Value>, tools: &AppPlatformTools, session_id: &str, signal: &AbortSignal) {
        if !self.owns(name) || !self.matches(tools) {
            return;
        }
        let tool = name[PREFIX.len()..].to_owned();
        let arguments = arguments_or_empty(args);
        let key = canonical(&arguments);
        let (this, call, call_id, session_id) = (Rc::downgrade(&self.0), tools.call.clone(), id.to_owned(), session_id.to_owned());
        let run_name = tool.clone();
        let run: Run = Rc::new(move |signal| {
            let (this, active) = (this.clone(), signal.clone());
            call(ToolCall {
                name: run_name.clone(),
                arguments: arguments.clone(),
                call_id: call_id.clone(),
                session_id: session_id.clone(),
                abort_signal: signal,
                on_activity: Some(Rc::new(move || {
                    let Some(this) = this.upgrade().filter(|this| !this.closed.get() && !active.is_aborted()) else { return };
                    if let Some(on_activity) = &this.on_activity {
                        on_activity();
                    }
                })),
            })
        });
        self.bind(id, Binding { name: tool, arguments: key, signal: signal.clone(), is_current: None, run, execution: Rc::default() });
    }

    /// The owned Teamwork review can queue a file, without any App recipient or upload capability.
    pub fn observe_review_file(
        &self,
        id: &str,
        name: Option<&str>,
        args: Option<&Value>,
        signal: &AbortSignal,
        is_current: Rc<dyn Fn() -> bool>,
        enqueue: Rc<dyn Fn(&str, String)>,
    ) {
        if name.and_then(|name| name.strip_prefix(PREFIX)) != Some("app_send_file") || !name.is_some_and(|name| self.owns(name)) {
            return;
        }
        let given = args.cloned();
        let current = is_current.clone();
        let run: Run = Rc::new(move |signal| {
            let parsed = given.as_ref().and_then(|args| artifact_args().ok(args)).filter(|_| !signal.is_aborted() && current());
            let result = match &parsed {
                None => ToolCallResult {
                    text: "File was not queued. Provide an absolute local path and a supported artifact kind during the active review.".to_owned(),
                    is_error: true,
                },
                Some(args) => {
                    let path = args.str_prop("path").unwrap_or_default();
                    let name = format!("send.{}", args.str_prop("kind").unwrap_or_default());
                    let payload = obj! { "path": path, "caption" ?: args.str_prop("caption") };
                    enqueue(path, format!("[tool:{}]", stringify(&obj! { "name": name, "payload": payload })));
                    ToolCallResult {
                        text: "Queued for this Teamwork result after the review finishes. Continue your review without resending the file. The file has not been delivered yet.".to_owned(),
                        is_error: false,
                    }
                }
            };
            Box::pin(std::future::ready(Ok(result)))
        });
        let arguments = canonical(&arguments_or_empty(args));
        self.bind(
            id,
            Binding { name: "app_send_file".to_owned(), arguments, signal: signal.clone(), is_current: Some(is_current), run, execution: Rc::default() },
        );
    }

    pub fn observe_review_artifact(
        &self,
        id: &str,
        name: Option<&str>,
        args: Option<&Value>,
        signal: &AbortSignal,
        is_current: Rc<dyn Fn() -> bool>,
        slots: &ArtifactSlots,
    ) {
        let Some(name) = name.filter(|name| self.owns(name) && is_current()) else { return };
        let tool = &name[PREFIX.len()..];
        if self.0.bindings.borrow().contains_key(id) || slots.borrow().len() >= 50 {
            return;
        }
        let Some(args) = args else { return };
        let Some(call) = parse_background_artifact_call(tool, args, id) else { return };
        // Reserve stream order. Only a matching SDK tools/call can populate a slot.
        slots.borrow_mut().insert(id.to_owned(), None);
        let (current, slots, slot) = (is_current.clone(), slots.clone(), id.to_owned());
        let run: Run = Rc::new(move |signal| {
            let result = if signal.is_aborted() || !current() {
                ToolCallResult { text: "Review ended. Nothing was queued.".to_owned(), is_error: true }
            } else {
                slots.borrow_mut().insert(slot.clone(), Some(call.clone()));
                ToolCallResult {
                    text: "Queued for the originating conversation after this review completes. No publication receipt yet. Do not resend with another tool or text marker.".to_owned(),
                    is_error: false,
                }
            };
            Box::pin(std::future::ready(Ok(result)))
        });
        self.bind(
            id,
            Binding { name: tool.to_owned(), arguments: canonical(args), signal: signal.clone(), is_current: Some(is_current), run, execution: Rc::default() },
        );
    }

    fn bind(&self, id: &str, binding: Binding) {
        let signal = binding.signal.clone();
        if self.0.closed.get() || signal.is_aborted() || self.0.bindings.borrow().contains_key(id) {
            return;
        }
        self.0.bindings.borrow_mut().insert(id.to_owned(), binding);
        if self.0.turn_signals.borrow().values().any(|known| known.same(&signal)) {
            return;
        }
        let turn = self.0.next_turn.get();
        self.0.next_turn.set(turn + 1);
        self.0.turn_signals.borrow_mut().insert(turn, signal.clone());
        // The listener must not hold the signal itself: that would keep both forever.
        let inner = Rc::downgrade(&self.0);
        signal
            .on_abort(move |_| {
                let Some(inner) = Weak::upgrade(&inner) else { return };
                let Some(ended) = inner.turn_signals.borrow_mut().shift_remove(&turn) else { return };
                let mut dropped = Vec::new();
                inner.bindings.borrow_mut().retain(|_, binding| {
                    let keep = !binding.signal.same(&ended);
                    if !keep {
                        dropped.push(binding.clone());
                    }
                    keep
                });
            })
            .forget();
    }

    fn permitted(&self, id: Option<&str>, name: &str, args: &Value) -> Option<Binding> {
        let binding = self.0.bindings.borrow().get(id.filter(|id| !id.is_empty())?).cloned()?;
        let current = !self.0.closed.get() && !binding.signal.is_aborted() && binding.is_current.as_ref().is_none_or(|current| current());
        (current && name == binding.name && binding.arguments == canonical(args)).then_some(binding)
    }

    /// `name` is the full tool name; missing `args` are an empty object.
    pub fn permits(&self, id: Option<&str>, name: &str, args: Option<&Value>) -> bool {
        name.strip_prefix(PREFIX).is_some_and(|name| self.permitted(id, name, &arguments_or_empty(args)).is_some())
    }

    pub fn handle(&self, frame: &Value) -> bool {
        match frame.str_prop("type") {
            Some("control_response") => {
                let response = frame.prop("response");
                if response.and_then(|response| response.str_prop("request_id")) != Some(&self.0.initialize_id) {
                    return false;
                }
                if response.and_then(|response| response.str_prop("subtype")) != Some("success") {
                    self.close(Some(initialization_error("Claude rejected native App tools initialization", "rejected")));
                } else {
                    self.0.acknowledged.set(true);
                    self.check_ready();
                }
                true
            }
            Some("control_cancel_request") => {
                let active = frame.str_prop("request_id").and_then(|id| self.0.calls.borrow().get(id).cloned());
                let Some(active) = active else { return false };
                active.abort();
                true
            }
            Some("control_request") => match frame.prop("request") {
                Some(request) if request.str_prop("subtype") == Some("mcp_message") => {
                    self.accept(frame.str_prop("request_id"), request);
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    fn accept(&self, request_id: Option<&str>, request: &Value) {
        let Some(request_id) = request_id.filter(|id| !id.is_empty() && !self.0.closed.get()) else { return };
        if self.0.calls.borrow().contains_key(request_id) {
            return;
        }
        let controller = AbortController::new();
        self.0.calls.borrow_mut().insert(request_id.to_owned(), controller.clone());
        let ours = request.str_prop("server_name") == Some(CLAUDE_APP_MCP_SERVER);
        let rpc_id = read_rpc(request.prop("message")).and_then(|rpc| rpc.id).filter(|_| ours).map(stringify);
        if let Some(id) = &rpc_id {
            self.0.rpc_calls.borrow_mut().entry(id.clone()).or_default().push(controller.clone());
        }
        let (this, request_id, request) = (self.clone(), request_id.to_owned(), request.clone());
        tb_js::spawn(async move {
            let result = this.dispatch(&request, &controller.signal()).await;
            let inner = &this.0;
            if !inner.closed.get() && !controller.signal().is_aborted() {
                match result {
                    Ok(response) => {
                        (inner.write)(
                            json!({ "type": "control_response", "response": { "subtype": "success", "request_id": request_id, "response": { "mcp_response": response } } }),
                        );
                        this.check_ready();
                    }
                    Err(_) => (inner.write)(
                        json!({ "type": "control_response", "response": { "subtype": "error", "request_id": request_id, "error": "App tool failed; check the conversation receipt before retrying." } }),
                    ),
                }
            }
            let mut calls = inner.calls.borrow_mut();
            if calls.get(&request_id).is_some_and(|current| same_controller(current, &controller)) {
                calls.shift_remove(&request_id);
            }
            if let Some(id) = rpc_id {
                let mut rpc_calls = inner.rpc_calls.borrow_mut();
                if let Some(calls) = rpc_calls.get_mut(&id) {
                    calls.retain(|call| !same_controller(call, &controller));
                    if calls.is_empty() {
                        rpc_calls.remove(&id);
                    }
                }
            }
        });
    }

    async fn dispatch(&self, request: &Value, signal: &AbortSignal) -> Res<Value> {
        let Some(rpc) = read_rpc(request.prop("message")) else {
            return Ok(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32600, "message": "Invalid MCP request" } }));
        };
        let response = |result: Value| Ok(obj! { "jsonrpc": "2.0", "id" ?: rpc.id, "result": result });
        let error = |code: i64, message: &str| Ok(json!({ "jsonrpc": "2.0", "id": rpc.id, "error": { "code": code, "message": message } }));
        if request.str_prop("server_name") != Some(CLAUDE_APP_MCP_SERVER) {
            return error(-32601, "Unknown SDK MCP server");
        }
        let param = |key: &str| rpc.params.and_then(|params| params.prop(key));
        // Notifications cannot execute tools, even if they carry tool-like params.
        if rpc.id.is_none() {
            if rpc.method == "notifications/cancelled"
                && let Some(id) = param("requestId").filter(|id| id.is_string() || id.is_number())
            {
                let calls = self.0.rpc_calls.borrow().get(&stringify(id)).cloned().unwrap_or_default();
                calls.iter().for_each(AbortController::abort);
            }
            return response(obj! {});
        }
        match rpc.method {
            "initialize" => {
                let wanted = param("protocolVersion").and_then(Value::as_str);
                let version = VERSIONS.into_iter().find(|version| Some(*version) == wanted).unwrap_or(VERSIONS[0]);
                return response(
                    json!({ "protocolVersion": version, "capabilities": { "tools": {} }, "serverInfo": { "name": CLAUDE_APP_MCP_SERVER, "version": "1.0.0" } }),
                );
            }
            "ping" => return response(obj! {}),
            "tools/list" => {
                self.0.listed.set(true);
                return response(obj! { "tools": &*self.0.definitions });
            }
            "tools/call" => {}
            _ => return error(-32601, "Unsupported App MCP method"),
        }
        let tool_use_id = param("_meta").and_then(|meta| meta.str_prop("claudecode/toolUseId"));
        let name = param("name").and_then(Value::as_str);
        let args = arguments_or_empty(param("arguments"));
        let Some((name, binding)) = name.and_then(|name| Some((name, self.permitted(tool_use_id, name, &args)?))) else {
            return response(
                json!({ "isError": true, "content": [{ "type": "text", "text": "No matching active App tool call; nothing was sent. Follow this turn's channel instructions. Subagents must return artifact paths to their parent. If the originating task supports final-result file markers, use them only for files never queued or published. Do not claim native delivery." }] }),
            );
        };
        let running = binding.execution.borrow().clone();
        let execution = running.unwrap_or_else(|| {
            let execution = binding.execution.clone();
            let (run, signal) = (binding.run.clone(), AbortSignal::any([signal.clone(), binding.signal.clone()]));
            let started = Promise::start(async move {
                // Recorded before it runs: a second delivery of the same call must find it.
                tb_js::next_turn().await;
                run(signal).await.map(|result| (result,))
            });
            *execution.borrow_mut() = Some(started.clone());
            started
        });
        let (result,) = execution.await?;
        let text = if name == "app_capability" { claude_app_instructions(&result.text) } else { result.text };
        response(obj! { "content": json!([{ "type": "text", "text": text }]), "isError" ?: result.is_error.then_some(true) })
    }

    /// `None` stands for "Claude worker ended".
    pub fn close(&self, error: Option<JsError>) {
        let inner = &self.0;
        if inner.closed.replace(true) {
            return;
        }
        inner.timer.borrow_mut().take();
        inner.ready.reject(error.unwrap_or_else(|| JsError::new("Claude worker ended")));
        let calls = std::mem::take(&mut *inner.calls.borrow_mut());
        calls.values().for_each(AbortController::abort);
        inner.rpc_calls.borrow_mut().clear();
        let bindings = std::mem::take(&mut *inner.bindings.borrow_mut());
        drop(bindings);
    }
}
