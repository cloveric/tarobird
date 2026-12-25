//! Host side of the TaroBird bridge to a Pi process.
//!
//! `open_pi_bridge_endpoint` listens on a private local socket (a Unix domain
//! socket in a fresh 0700 directory; a random named pipe on Windows) and hands
//! the child `endpoint.env()`. The bridge extension connects once and proves it
//! holds the one-time token in its first frame. Only the first connection is
//! accepted: the listener closes on accept, so a later connection cannot exist.
//! A wrong token, a malformed first frame, an extra connection during the
//! handshake or the timeout rejects `endpoint.connection()` and tears it all down.
//!
//! After the handshake both directions use `NativeAppPipe` frames:
//!   extension -> Host (`PiBridgeHandler`): trust, instructions, approve, tool
//!     and lifecycle events. A handler that fails is answered with the safe
//!     default (undecided / no instructions / deny / error text), never a hang.
//!   Host -> extension (`PiBridgeConnection`): approval gate, App tool install,
//!     tool list and activation, labels, settings read, per-process MCP servers,
//!     and `control()`.
//!
//! `control()` covers operations Pi offers only to a command handler (tree
//! navigation, reload, fork at an entry). The Host stores the request under a
//! one-time id and the caller's `trigger` sends `/tarobird-bridge <id>` as an RPC
//! prompt; the extension command claims the request over the socket, runs it
//! and reports the result. `trigger` must fail, or return the prompt
//! disposition, when Pi did not handle the text as a command: a disposition
//! other than "handled" means it went to the model as prose.
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::{Rc, Weak};

use async_trait::async_trait;
use tb_engine_kit::env::{Platform, var};
use tb_engine_kit::native_app_pipe::NativeAppPipe;
use tb_engine_kit::{Listener, Pipe};
use tb_js::abort::ListenerGuard;
use tb_js::fs::{is_own_directory, mkdir_private_sync, mkdtemp_sync};
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::promise::LocalFuture;
use tb_js::string::{head16, trim};
use tb_js::timer::{Timer, set_timeout};
use tb_js::z::{self, Schema};
use tb_js::{AbortSignal, Deferred, JsError, Map, Promise, Res, Value, bail, hash, json, obj, path, re, spawn};

use crate::pi_bridge_extension::{PI_BRIDGE_COMMAND, PI_BRIDGE_ENDPOINT_ENV, PI_BRIDGE_PROTOCOL, PI_BRIDGE_TOKEN_ENV};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiBridgeEvent {
    SessionStart { reason: String, trusted: Option<bool> },
    SessionShutdown { reason: String },
    ModelSelect { provider: String, model_id: String, source: String },
    UserBash { command: String },
}

/// Who implements a tool: `builtin` for Pi itself, `bridge` for an App tool
/// this bridge installed, `other` for anything else.
pub type PiBridgeToolOrigin = String;

#[derive(Clone, Debug, PartialEq)]
pub struct PiApprovalRequest {
    pub tool_name: String,
    pub tool_call_id: String,
    pub origin: PiBridgeToolOrigin,
    pub input: Value,
    pub input_truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PiApprovalAnswer {
    pub allow: bool,
    pub reason: Option<String>,
}

impl PiApprovalAnswer {
    pub fn allow() -> Self {
        Self { allow: true, reason: None }
    }

    pub fn deny(reason: impl Into<String>) -> Self {
        Self { allow: false, reason: Some(reason.into()) }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiAppToolCall {
    pub name: String,
    pub call_id: String,
    pub arguments: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiAppToolResult {
    pub text: String,
    pub is_error: bool,
}

#[async_trait(?Send)]
pub trait PiBridgeHandler {
    /// Answer from stored decisions (yes, no or undecided); Pi's startup waits on this (the extension gives up after 10 s).
    async fn trust(&self, cwd: String) -> Res<String>;
    /// Text appended to the system prompt of the run that is starting.
    async fn instructions(&self) -> Res<Option<String>>;
    /// `origin` says who implements the tool that would run, read from Pi's registry at call time:
    /// `builtin` only for Pi's own tool under that name, `other` for anything else, including an
    /// extension that registered `read` or `grep`. Never auto-allow on the name alone. `bridge` is
    /// this bridge's own App tools, which the extension does not send here.
    /// `input_truncated` marks an input shortened to fit the frame limit. `signal` aborts when Pi cancels the run.
    async fn approve(&self, request: PiApprovalRequest, signal: AbortSignal) -> Res<PiApprovalAnswer>;
    async fn call_tool(&self, call: PiAppToolCall, signal: AbortSignal) -> Res<PiAppToolResult>;
    fn on_event(&self, event: PiBridgeEvent);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiBridgeControl {
    Navigate {
        target_id: String,
        summarize: Option<bool>,
        custom_instructions: Option<String>,
        label: Option<String>,
    },
    Reload,
    /// `position`: before or at.
    ForkAt {
        entry_id: String,
        position: &'static str,
    },
}

impl PiBridgeControl {
    fn to_value(&self) -> Value {
        match self {
            Self::Navigate { target_id, summarize, custom_instructions, label } => obj! {
                "op": "navigate",
                "targetId": target_id.as_str(),
                "summarize" ?: *summarize,
                "customInstructions" ?: custom_instructions.as_deref(),
                "label" ?: label.as_deref(),
            },
            Self::Reload => obj! { "op": "reload" },
            Self::ForkAt { entry_id, position } => obj! { "op": "fork-at", "entryId": entry_id.as_str(), "position": *position },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PiBridgeControlResult {
    pub cancelled: bool,
}

pub const PI_BRIDGE_CONTROL: &str = "PiBridgeControlError";
pub const PI_BRIDGE_HANDSHAKE: &str = "PiBridgeHandshakeError";

/// `reason`: closed, timeout, not-handled, no-result, failed or aborted.
/// timeout / no-result: the outcome is unknown. failed: Pi rejected the operation (message is native text).
pub fn pi_bridge_control_error(reason: &'static str, message: Option<&str>) -> JsError {
    let message = message.map_or_else(|| format!("Pi bridge control {reason}"), str::to_owned);
    JsError::class(&[PI_BRIDGE_CONTROL], message).with("reason", reason)
}

/// `reason`: timeout, token, malformed, extra-connection, closed or disposed.
fn pi_bridge_handshake_error(reason: &'static str) -> JsError {
    JsError::class(&[PI_BRIDGE_HANDSHAKE], format!("Pi bridge handshake failed: {reason}")).with("reason", reason)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiBridgeTool {
    pub name: String,
    pub active: bool,
    pub origin: PiBridgeToolOrigin,
    /// direct, model-only, codemode, deferred or hidden.
    pub exposure: Option<String>,
    pub description: Option<String>,
}

/// Pi resolves `env` and `headers` values of an MCP server as templates (core/resolve-config-value.ts
/// in Pi 1.5.2): `$NAME` and `${NAME}` read the Pi process environment, and a value starting with `!`
/// runs as a shell command. This returns the template for a literal value: `$` becomes `$$` and a
/// leading `!` becomes `$!`.
pub fn escape_pi_config_literal(value: &str) -> String {
    let escaped = value.replace('$', "$$");
    if escaped.starts_with('!') { format!("${escaped}") } else { escaped }
}

/// The packaged extension. The original looks next to its own file; the Host
/// tells this worker where the program (`dist/src/index.js`) is. The
/// TypeScript source is used when the program runs from source.
pub fn resolve_pi_bridge_extension_path() -> String {
    extension_path(&var("TAROBOT_CLI_ENTRYPOINT").unwrap_or_default())
}

fn extension_path(entrypoint: &str) -> String {
    let file = |name: &str| path::join(&[&path::dirname(entrypoint), "codex", name]);
    let (compiled, source) = (file("pi-bridge-extension.js"), file("pi-bridge-extension.ts"));
    if !Path::new(&compiled).exists() && Path::new(&source).exists() { source } else { compiled }
}

/// sun_path holds 104 bytes on macOS and 108 on Linux, including the terminator.
pub const PI_BRIDGE_UNIX_PATH_LIMIT: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiBridgeEndpointPlan {
    Pipe { endpoint: String },
    Unix { directory: String, endpoint: String, fits: bool },
}

/// Where the listener would live. `id` is 16 random bytes in hex.
pub fn plan_pi_bridge_endpoint(state_dir: &str, platform: Platform, id: &str) -> Res<PiBridgeEndpointPlan> {
    if !re!(r"^[0-9a-f]{32}$").test(id) {
        bail!("Pi bridge endpoint id must be 32 hex characters");
    }
    if platform.is_windows() {
        return Ok(PiBridgeEndpointPlan::Pipe { endpoint: format!(r"\\.\pipe\tarobird-pi-{id}") });
    }
    let directory = path::join(&[state_dir, "pi", "bridge", &id[..8]]);
    let endpoint = path::join(&[&directory, "s"]);
    let fits = endpoint.len() <= PI_BRIDGE_UNIX_PATH_LIMIT;
    Ok(PiBridgeEndpointPlan::Unix { directory, endpoint, fits })
}

fn origin() -> Schema {
    z::choice(["builtin", "bridge", "other"])
}

tb_js::schema! {
    fn hello_schema() = z::strict([
        ("v", z::literal(1)), ("type", z::literal("request")), ("id", z::uuid()), ("method", z::literal("hello")),
        ("payload", z::strict([("token", z::string().min(1).max(256)), ("protocol", z::literal(PI_BRIDGE_PROTOCOL))])),
    ]);
    fn trust_schema() = z::strict([("cwd", z::string().max(4096))]);
    fn approve_schema() = z::strict([
        ("toolName", z::string().max(256)), ("toolCallId", z::string().max(512)), ("origin", origin()),
        ("input", z::unknown()), ("inputTruncated", z::literal(true).optional()),
    ]);
    fn tool_schema() = z::strict([("name", z::string().min(1).max(64)), ("callId", z::string().min(1).max(512)), ("arguments", z::unknown())]);
    fn event_schema() = z::tagged("type", [
        z::strict([("type", z::literal("session_start")), ("reason", z::string().max(64)), ("trusted", z::boolean().optional())]),
        z::strict([("type", z::literal("session_shutdown")), ("reason", z::string().max(64))]),
        z::strict([
            ("type", z::literal("model_select")), ("provider", z::string().min(1).max(256)),
            ("modelId", z::string().min(1).max(512)), ("source", z::string().max(64)),
        ]),
        z::strict([("type", z::literal("user_bash")), ("command", z::string().max(4000))]),
    ]);
    fn claim_schema() = z::strict([("id", z::uuid())]);
    fn control_result_schema() = z::strict([
        ("id", z::uuid()), ("result", z::strict([("cancelled", z::boolean().optional())]).optional()),
        ("error", z::string().max(2000).optional()),
    ]);
    fn tool_list_schema() = z::strict([("tools", z::array(z::strict([
        ("name", z::string().min(1)), ("active", z::boolean()), ("origin", origin()),
        ("exposure", z::string().optional()), ("description", z::string().optional()),
    ])))]);
    fn install_schema() = z::strict([("installed", z::array(z::string())), ("skipped", z::array(z::string()))]);
    fn ok_schema() = z::strict([("ok", z::literal(true))]);
    fn settings_schema() = z::strict([("settings", z::record(z::string(), z::unknown()))]);
    fn registered_schema() = z::strict([("registered", z::array(z::string()))]);
}

const HELLO_MAX_BYTES: usize = 8 * 1024;
const REQUEST_TIMEOUT_MS: u64 = 30_000;
const CONTROL_TIMEOUT_MS: u64 = 300_000;
/// The control result and the prompt response travel on different channels.
const CONTROL_RESULT_GRACE_MS: u64 = 5_000;

struct PendingControl {
    id: String,
    request: Value,
    claimed: bool,
    done: Deferred<PiBridgeControlResult>,
    _timer: Timer,
    grace: Option<Timer>,
    _abort: Option<ListenerGuard>,
}

#[derive(Default)]
struct Controls(RefCell<Vec<PendingControl>>);

impl Controls {
    fn has(&self, id: &str) -> bool {
        self.0.borrow().iter().any(|control| control.id == id)
    }

    fn take(&self, id: &str) -> Option<PendingControl> {
        let mut controls = self.0.borrow_mut();
        let index = controls.iter().position(|control| control.id == id)?;
        Some(controls.remove(index))
    }

    fn fail(&self, id: &str, error: JsError) {
        if let Some(control) = self.take(id) {
            control.done.reject(error);
        }
    }

    fn claim(&self, payload: Option<&Value>) -> Value {
        let mut controls = self.0.borrow_mut();
        let id = payload.and_then(|payload| claim_schema().ok(payload));
        let control = id.as_ref().and_then(|claim| claim.str_prop("id")).and_then(|id| controls.iter_mut().find(|control| control.id == id));
        match control {
            Some(control) if !control.claimed => {
                control.claimed = true;
                obj! { "request": control.request.clone() }
            }
            _ => Value::Null,
        }
    }

    fn report(&self, payload: Option<&Value>) {
        let Some(report) = payload.and_then(|payload| control_result_schema().ok(payload)) else { return };
        let id = report.str_prop("id").unwrap_or_default();
        if !self.0.borrow().iter().any(|control| control.id == id && control.claimed) {
            return;
        }
        let Some(control) = self.take(id) else { return };
        match report.str_prop("error") {
            Some(error) => control.done.reject(pi_bridge_control_error("failed", Some(if error.is_empty() { "Pi rejected the operation" } else { error }))),
            None => {
                control.done.resolve(PiBridgeControlResult { cancelled: report.prop("result").and_then(|result| result.bool_prop("cancelled")) == Some(true) })
            }
        };
    }
}

fn denied(reason: &str) -> Value {
    json!({ "allow": false, "reason": reason })
}

fn tool_error(text: &str) -> Value {
    json!({ "text": text, "isError": true })
}

/// Answers one request of the extension.
async fn serve(handler: Rc<dyn PiBridgeHandler>, controls: Rc<Controls>, method: String, payload: Option<Value>, signal: AbortSignal) -> Res<Value> {
    let owned = |value: &Value, key: &str| value.str_prop(key).unwrap_or_default().to_owned();
    Ok(match method.as_str() {
        "trust" => {
            let cwd = payload.and_then(|payload| trust_schema().ok(&payload));
            let decision = match cwd {
                Some(cwd) => handler.trust(owned(&cwd, "cwd")).await.ok(),
                None => None,
            };
            json!({ "trusted": decision.filter(|decision| decision == "yes" || decision == "no").as_deref().unwrap_or("undecided") })
        }
        "instructions" => {
            let append = handler.instructions().await.ok().flatten().filter(|text| !trim(text).is_empty());
            obj! { "append" ?: append }
        }
        "approve" => {
            let Some(request) = payload.and_then(|payload| approve_schema().ok(&payload)) else {
                return Ok(denied("The approval request was malformed, so the tool was not run."));
            };
            let request = PiApprovalRequest {
                tool_name: owned(&request, "toolName"),
                tool_call_id: owned(&request, "toolCallId"),
                origin: owned(&request, "origin"),
                input: request.prop("input").cloned().unwrap_or_default(),
                input_truncated: request.prop("inputTruncated").is_some(),
            };
            match handler.approve(request, signal).await {
                Ok(PiApprovalAnswer { allow: true, .. }) => json!({ "allow": true }),
                Ok(PiApprovalAnswer { reason, .. }) => {
                    let reason = reason.as_deref().filter(|reason| !reason.is_empty()).map(|reason| head16(reason, 2000));
                    obj! { "allow": false, "reason" ?: reason }
                }
                Err(_) => denied("TaroBird could not decide this approval, so the tool was not run."),
            }
        }
        "tool" => {
            let Some(call) = payload.and_then(|payload| tool_schema().ok(&payload)) else {
                return Ok(tool_error("The App tool request was malformed; nothing was sent."));
            };
            let call =
                PiAppToolCall { name: owned(&call, "name"), call_id: owned(&call, "callId"), arguments: call.prop("arguments").cloned().unwrap_or_default() };
            match handler.call_tool(call, signal.clone()).await {
                Ok(PiAppToolResult { text, is_error: false }) => json!({ "text": text }),
                Ok(PiAppToolResult { text, .. }) => tool_error(&text),
                Err(error) if signal.is_aborted() => return Err(error),
                Err(_) => tool_error("App tool result unavailable; delivery may have occurred. Check receipts before retrying."),
            }
        }
        "event" => {
            if let Some(event) = payload.and_then(|payload| event_schema().ok(&payload)).and_then(|event| bridge_event(&event)) {
                handler.on_event(event);
            }
            Value::Null
        }
        "control-claim" => controls.claim(payload.as_ref()),
        "control-result" => {
            controls.report(payload.as_ref());
            Value::Null
        }
        _ => Value::Null,
    })
}

fn bridge_event(event: &Value) -> Option<PiBridgeEvent> {
    let text = |key: &str| event.str_prop(key).map(str::to_owned);
    Some(match event.str_prop("type")? {
        "session_start" => PiBridgeEvent::SessionStart { reason: text("reason")?, trusted: event.bool_prop("trusted") },
        "session_shutdown" => PiBridgeEvent::SessionShutdown { reason: text("reason")? },
        "model_select" => PiBridgeEvent::ModelSelect { provider: text("provider")?, model_id: text("modelId")?, source: text("source")? },
        "user_bash" => PiBridgeEvent::UserBash { command: text("command")? },
        _ => return None,
    })
}

/// Sends the text as an RPC prompt and returns Pi's disposition when it reported one.
pub type PiControlTrigger = Box<dyn FnOnce(String) -> LocalFuture<'static, Res<Option<String>>>>;

struct Connection {
    pipe: NativeAppPipe,
    controls: Rc<Controls>,
    closed: Promise<()>,
}

#[derive(Clone)]
pub struct PiBridgeConnection(Rc<Connection>);

impl PiBridgeConnection {
    fn new(input: Pipe, output: Pipe, handler: Rc<dyn PiBridgeHandler>) -> Self {
        let controls = Rc::new(Controls::default());
        let closed = Deferred::new();
        let ended = closed.promise();
        let served = controls.clone();
        let on_close = {
            let controls = controls.clone();
            move || {
                for control in controls.0.take() {
                    control.done.reject(pi_bridge_control_error("closed", None));
                }
                closed.resolve(());
            }
        };
        let serve = move |method, payload, signal| {
            let answer = serve(handler.clone(), served.clone(), method, payload, signal);
            Promise::start(async move { answer.await.map(Some) })
        };
        let pipe = NativeAppPipe::new(input, output, Rc::new(serve), Some(Box::new(on_close)));
        Self(Rc::new(Connection { pipe, controls, closed: ended }))
    }

    async fn request(&self, method: &str, payload: Value, schema: Schema) -> Res<Value> {
        let answer = self.0.pipe.request(method, Some(payload), None, Some(REQUEST_TIMEOUT_MS)).await?;
        Ok(schema.parse_opt(answer.as_ref())?.unwrap_or_default())
    }

    pub fn same(&self, other: &PiBridgeConnection) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// Resolves when the connection is gone.
    pub fn closed(&self) -> Promise<()> {
        self.0.closed.clone()
    }

    pub fn is_open(&self) -> bool {
        self.0.pipe.available()
    }

    pub fn close(&self) {
        self.0.pipe.close();
    }

    /// true: every tool call that is not an App tool asks `approve`; false: Pi runs tools without asking.
    pub async fn set_gate(&self, gate: bool) -> Res {
        self.request("policy", json!({ "gate": gate }), z::strict([("gate", z::literal(gate))])).await.map(drop)
    }

    /// Replaces the installed set (`{ name, description, inputSchema }`). Returns the installed names and the
    /// skipped ones, which are invalid or collide with a tool the bridge does not own.
    pub async fn install_tools(&self, definitions: Vec<Value>) -> Res<(Vec<String>, Vec<String>)> {
        let answer = self.request("install-tools", json!({ "definitions": definitions }), install_schema()).await?;
        Ok((names(&answer, "installed"), names(&answer, "skipped")))
    }

    pub async fn list_tools(&self) -> Res<Vec<PiBridgeTool>> {
        self.request("tools", json!({}), tool_list_schema()).await.map(|answer| tools(&answer))
    }

    pub async fn set_active_tools(&self, names: &[String]) -> Res<Vec<PiBridgeTool>> {
        self.request("set-active-tools", json!({ "names": names }), tool_list_schema()).await.map(|answer| tools(&answer))
    }

    pub async fn set_label(&self, entry_id: &str, label: Option<&str>) -> Res {
        self.request("label", json!({ "entryId": entry_id, "label": label }), ok_schema()).await.map(drop)
    }

    /// Pi's effective settings as an opaque object.
    pub async fn read_settings(&self) -> Res<Map<String, Value>> {
        let mut answer = self.request("settings", json!({}), settings_schema()).await?;
        match answer["settings"].take() {
            Value::Object(settings) => Ok(settings),
            _ => Ok(Map::new()),
        }
    }

    /// Replace the MCP servers this bridge registers in the Pi process (`pi.registerMcpServer`); nothing
    /// is written to `mcp.json`. Each `config` is an `mcpServers` entry: stdio `{ command, args?, env?,
    /// cwd?, exposure?, description?, toolExposure?, timeout?, enabled? }` or HTTP `{ url, headers? }`.
    /// Returns the names Pi accepted; a config Pi rejects or a name another extension owns is left out.
    /// A server of the same name in the owner's `mcp.json` still wins and Pi does not report that here,
    /// so use a name the owner would not pick. `env` and `headers` values are templates: see
    /// `escape_pi_config_literal`. The extension re-registers the list after a reload or session replacement.
    pub async fn set_mcp_servers(&self, servers: &[(String, Value)]) -> Res<Vec<String>> {
        let servers: Vec<Value> = servers.iter().map(|(name, config)| json!({ "name": name, "config": config })).collect();
        self.request("mcp-servers", json!({ "servers": servers }), registered_schema()).await.map(|answer| names(&answer, "registered"))
    }

    /// The default timeout is 300 seconds.
    pub fn control(
        &self,
        request: &PiBridgeControl,
        trigger: PiControlTrigger,
        timeout_ms: Option<u64>,
        signal: Option<&AbortSignal>,
    ) -> Promise<PiBridgeControlResult> {
        if !self.is_open() {
            return Promise::rejected(pi_bridge_control_error("closed", None));
        }
        if signal.is_some_and(AbortSignal::is_aborted) {
            return Promise::rejected(pi_bridge_control_error("aborted", None));
        }
        let (id, done) = (hash::uuid(), Deferred::new());
        let fail = |reason: &'static str| {
            let (controls, id) = (self.0.controls.clone(), id.clone());
            move || controls.fail(&id, pi_bridge_control_error(reason, None))
        };
        let abort = signal.map(|signal| {
            let fail = fail("aborted");
            signal.on_abort(move |_| fail())
        });
        self.0.controls.0.borrow_mut().push(PendingControl {
            id: id.clone(),
            request: request.to_value(),
            claimed: false,
            done: done.clone(),
            _timer: set_timeout(timeout_ms.unwrap_or(CONTROL_TIMEOUT_MS), fail("timeout")),
            grace: None,
            _abort: abort,
        });
        let (controls, no_result) = (self.0.controls.clone(), fail("no-result"));
        spawn(async move {
            match trigger(format!("/{PI_BRIDGE_COMMAND} {id}")).await {
                Ok(Some(disposition)) if disposition != "handled" => controls.fail(&id, pi_bridge_control_error("not-handled", None)),
                Ok(_) if !controls.has(&id) => {}
                Ok(_) => {
                    let grace = set_timeout(CONTROL_RESULT_GRACE_MS, no_result);
                    if let Some(control) = controls.0.borrow_mut().iter_mut().find(|control| control.id == id) {
                        control.grace = Some(grace);
                    }
                }
                Err(error) => controls.fail(&id, error),
            }
        });
        done.promise()
    }
}

fn names(answer: &Value, key: &str) -> Vec<String> {
    answer.arr_prop(key).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn tools(answer: &Value) -> Vec<PiBridgeTool> {
    let text = |tool: &Value, key: &str| tool.str_prop(key).map(str::to_owned);
    let tool = |tool: &Value| PiBridgeTool {
        name: text(tool, "name").unwrap_or_default(),
        active: tool.bool_prop("active") == Some(true),
        origin: text(tool, "origin").unwrap_or_default(),
        exposure: text(tool, "exposure"),
        description: text(tool, "description"),
    };
    answer.arr_prop("tools").into_iter().flatten().map(tool).collect()
}

/// Create one path component as a real directory this user owns; an existing one must already be that.
fn ensure_owned_directory(directory: &str) -> Res {
    match mkdir_private_sync(directory) {
        Err(error) if !error.has_code("EEXIST") => return Err(error),
        _ => {}
    }
    if !is_own_directory(directory) {
        bail!("Pi bridge directory is not a private directory");
    }
    Ok(())
}

/// The directory and the socket inside it.
fn create_unix_endpoint(state_dir: &str, tmp_dir: &str) -> Res<(String, String)> {
    for _ in 0..4 {
        let PiBridgeEndpointPlan::Unix { directory, endpoint, fits: true } = plan_pi_bridge_endpoint(state_dir, Platform::Linux, &hash::random_hex(16))? else {
            break;
        };
        let info = std::fs::metadata(state_dir).map_err(|error| tb_js::fs::io_error(&error, "stat", Some(Path::new(state_dir))))?;
        if !info.is_dir() {
            bail!("Pi bridge state directory is missing");
        }
        ensure_owned_directory(&path::join(&[state_dir, "pi"]))?;
        ensure_owned_directory(&path::join(&[state_dir, "pi", "bridge"]))?;
        match mkdir_private_sync(&directory) {
            Err(error) if error.has_code("EEXIST") => continue,
            created => created?,
        }
        if !is_own_directory(&directory) {
            bail!("Pi bridge directory is not a private directory");
        }
        return Ok((directory, endpoint));
    }
    // The state path is too long for sun_path: use a private temporary directory instead.
    let directory = mkdtemp_sync(&path::join(&[tmp_dir, "tb-pi-"]))?;
    let endpoint = path::join(&[&directory, "s"]);
    if !is_own_directory(&directory) || endpoint.len() > PI_BRIDGE_UNIX_PATH_LIMIT {
        // Nothing else was created.
        let _ = std::fs::remove_dir(&directory);
        bail!("No directory short enough for the Pi bridge socket");
    }
    Ok((directory, endpoint))
}

pub struct PiBridgeEndpointOptions {
    pub state_dir: String,
    pub handler: Rc<dyn PiBridgeHandler>,
    /// 20 seconds by default.
    pub handshake_timeout_ms: Option<u64>,
    /// Sent in the hello answer with the tools, so both hold before Pi finishes starting.
    pub gate: bool,
    pub tools: Vec<Value>,
    /// Fallback parent for the socket directory; the system's by default.
    pub tmp_dir: Option<String>,
}

impl PiBridgeEndpointOptions {
    pub fn new(state_dir: impl Into<String>, handler: Rc<dyn PiBridgeHandler>) -> Self {
        Self { state_dir: state_dir.into(), handler, handshake_timeout_ms: None, gate: true, tools: Vec::new(), tmp_dir: None }
    }
}

struct Endpoint {
    directory: Option<String>,
    endpoint: String,
    token: String,
    handler: Rc<dyn PiBridgeHandler>,
    gate: bool,
    tools: RefCell<Vec<Value>>,
    /// The task that waits for the connection; it owns the listener.
    listener: RefCell<Option<tokio::task::JoinHandle<()>>>,
    accepted: RefCell<Option<Pipe>>,
    connection: RefCell<Option<PiBridgeConnection>>,
    result: Deferred<PiBridgeConnection>,
    settled: Cell<bool>,
    disposed: Cell<bool>,
    timer: RefCell<Option<Timer>>,
}

#[derive(Clone)]
pub struct PiBridgeEndpoint(Rc<Endpoint>);

pub async fn open_pi_bridge_endpoint(input: PiBridgeEndpointOptions) -> Res<PiBridgeEndpoint> {
    let (directory, address) = if cfg!(windows) {
        match plan_pi_bridge_endpoint(&input.state_dir, Platform::Win32, &hash::random_hex(16))? {
            PiBridgeEndpointPlan::Pipe { endpoint } | PiBridgeEndpointPlan::Unix { endpoint, .. } => (None, endpoint),
        }
    } else {
        let (directory, endpoint) = create_unix_endpoint(&input.state_dir, &input.tmp_dir.unwrap_or_else(path::tmp))?;
        (Some(directory), endpoint)
    };
    let endpoint = PiBridgeEndpoint(Rc::new(Endpoint {
        directory,
        endpoint: address,
        token: hash::random_hex(32),
        handler: input.handler,
        gate: input.gate,
        tools: RefCell::new(input.tools),
        listener: RefCell::default(),
        accepted: RefCell::default(),
        connection: RefCell::default(),
        result: Deferred::new(),
        settled: Cell::new(false),
        disposed: Cell::new(false),
        timer: RefCell::default(),
    }));
    let inner = Rc::downgrade(&endpoint.0);
    *endpoint.0.timer.borrow_mut() = Some(set_timeout(input.handshake_timeout_ms.unwrap_or(20_000), move || {
        if let Some(inner) = inner.upgrade() {
            inner.fail("timeout");
        }
    }));
    if let Err(error) = endpoint.0.listen() {
        endpoint.0.fail("closed");
        return Err(error);
    }
    Ok(endpoint)
}

impl PiBridgeEndpoint {
    /// Merge into the child environment. The extension deletes both variables as soon as it loads.
    pub fn env(&self) -> [(&'static str, &str); 2] {
        [(PI_BRIDGE_ENDPOINT_ENV, &self.0.endpoint), (PI_BRIDGE_TOKEN_ENV, &self.0.token)]
    }

    pub fn connection(&self) -> Promise<PiBridgeConnection> {
        self.0.result.promise()
    }

    /// Idempotent. Closes the listener and the connection and removes what this endpoint created.
    pub fn dispose(&self) {
        let inner = &self.0;
        if inner.disposed.replace(true) {
            return;
        }
        inner.fail("disposed");
        inner.close_listener();
        let connection = inner.connection.take();
        if let Some(connection) = connection {
            connection.close();
        }
        inner.destroy_accepted();
    }
}

impl Endpoint {
    #[cfg(unix)]
    fn listen(self: &Rc<Self>) -> Res {
        let listener =
            tokio::net::UnixListener::bind(&self.endpoint).map_err(|error| tb_js::fs::io_error(&error, "listen", Some(Path::new(&self.endpoint))))?;
        let inner = Rc::downgrade(self);
        self.wait(async move {
            let accepted = listener.accept().await;
            drop(listener);
            Self::on_connection(&inner, accepted.map(|(socket, _)| Pipe::from_socket(socket)));
        });
        Ok(())
    }

    #[cfg(windows)]
    fn listen(self: &Rc<Self>) -> Res {
        let listener = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .create(&self.endpoint)
            .map_err(|error| tb_js::fs::io_error(&error, "listen", Some(Path::new(&self.endpoint))))?;
        let inner = Rc::downgrade(self);
        self.wait(async move {
            let accepted = listener.connect().await;
            Self::on_connection(&inner, accepted.map(|()| Pipe::from_named_pipe(listener)));
        });
        Ok(())
    }

    fn wait(&self, accept: impl Future<Output = ()> + 'static) {
        *self.listener.borrow_mut() = Some(tokio::task::spawn_local(accept));
    }

    fn on_connection(inner: &Weak<Self>, accepted: std::io::Result<Pipe>) {
        let Some(inner) = inner.upgrade() else { return };
        // The task that calls this is the listener and ends here.
        inner.listener.borrow_mut().take();
        match accepted {
            Ok(socket) => {
                inner.remove_files();
                *inner.accepted.borrow_mut() = Some(socket.clone());
                if inner.settled.get() { inner.destroy_accepted() } else { inner.handshake(&socket) }
            }
            Err(_) => inner.fail("closed"),
        }
    }

    fn remove_files(&self) {
        let Some(directory) = &self.directory else { return };
        // Already gone, or not empty.
        #[cfg(unix)]
        if std::fs::symlink_metadata(&self.endpoint).is_ok_and(|info| std::os::unix::fs::FileTypeExt::is_socket(&info.file_type())) {
            let _ = std::fs::remove_file(&self.endpoint);
        }
        if is_own_directory(directory) {
            let _ = std::fs::remove_dir(directory);
        }
    }

    fn close_listener(&self) {
        if let Some(listener) = self.listener.take() {
            listener.abort();
        }
        self.remove_files();
    }

    fn destroy_accepted(&self) {
        let accepted = self.accepted.borrow().clone();
        if let Some(accepted) = accepted {
            accepted.destroy();
        }
    }

    fn fail(&self, reason: &'static str) {
        if self.settled.replace(true) {
            return;
        }
        self.timer.take();
        self.close_listener();
        self.destroy_accepted();
        self.result.reject(pi_bridge_handshake_error(reason));
    }

    fn handshake(self: &Rc<Self>, socket: &Pipe) {
        let closed = Rc::downgrade(self);
        let on_close = socket.on_close(move |_| {
            if let Some(inner) = closed.upgrade() {
                inner.fail("closed");
            }
        });
        let (inner, peer) = (self.clone(), socket.clone());
        let received = RefCell::new(Vec::new());
        let own: Rc<RefCell<Option<Listener>>> = Rc::default();
        let listener = own.clone();
        let on_data = socket.on_data(move |chunk| {
            let mut received = received.borrow_mut();
            received.extend_from_slice(chunk);
            let Some(end) = received.iter().position(|byte| *byte == b'\n') else {
                if received.len() > HELLO_MAX_BYTES {
                    inner.fail("malformed");
                }
                return;
            };
            if let Some(listener) = listener.take() {
                listener.off();
            }
            let hello = parse(&String::from_utf8_lossy(&received[..end])).ok().and_then(|hello| hello_schema().ok(&hello));
            let Some(hello) = hello else {
                inner.fail("malformed");
                return;
            };
            let given = hello["payload"].str_prop("token").unwrap_or_default();
            if given.len() != inner.token.len() || !hash::timing_safe_equal(given.as_bytes(), inner.token.as_bytes()) {
                inner.fail("token");
                return;
            }
            if inner.settled.replace(true) {
                return;
            }
            inner.timer.take();
            on_close.off();
            let answer = json!({ "v": 1, "type": "response", "id": hello["id"], "result": {
                "protocol": PI_BRIDGE_PROTOCOL, "gate": inner.gate, "tools": inner.tools.take(),
            } });
            peer.write(format!("{}\n", stringify(&answer)));
            let connection = PiBridgeConnection::new(with_rest(&peer, &received[end + 1..]), peer.clone(), inner.handler.clone());
            *inner.connection.borrow_mut() = Some(connection.clone());
            inner.result.resolve(connection);
        });
        *own.borrow_mut() = Some(on_data);
    }
}

/// `socket.unshift(rest)`: the socket's data with `rest` before it.
fn with_rest(socket: &Pipe, rest: &[u8]) -> Pipe {
    if rest.is_empty() {
        return socket.clone();
    }
    let (input, relay) = Pipe::pair();
    relay.write(rest.to_vec());
    let data = relay.clone();
    socket.on_data(move |chunk| drop(data.write(chunk.clone())));
    let end = relay.clone();
    socket.on_end(move || drop(end.end()));
    socket.on_close(move |_| relay.destroy());
    input
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_packaged_extension() {
        let root = std::env::temp_dir().join(format!("pi-ext-{}", hash::uuid()));
        std::fs::create_dir_all(root.join("codex")).unwrap();
        let entry = root.join("index.js").to_string_lossy().into_owned();
        let file = |name: &str| root.join("codex").join(name).to_string_lossy().into_owned();
        assert_eq!(extension_path(&entry), file("pi-bridge-extension.js"));
        std::fs::write(file("pi-bridge-extension.ts"), "").unwrap();
        assert_eq!(extension_path(&entry), file("pi-bridge-extension.ts"));
        std::fs::write(file("pi-bridge-extension.js"), "").unwrap();
        assert_eq!(extension_path(&entry), file("pi-bridge-extension.js"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
