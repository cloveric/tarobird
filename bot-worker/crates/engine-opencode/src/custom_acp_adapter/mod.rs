//! `src/codex/custom-acp-adapter.ts`: the host-local generic ACP stdio adapter
//! (#339).
//!
//! Speaks JSON-RPC 2.0 NDJSON over stdio (`initialize`, `session/new`,
//! `session/load`, `session/prompt`, `session/update`, `session/cancel`,
//! `session/request_permission`) without requiring a built-in engine adapter.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use async_trait::async_trait;
use indexmap::IndexMap;
use tb_config::instance_config::{ReadOptions, read_validated_config_file};
use tb_engine_api::errors::{last_error_line, start_failed, turn_cancelled, with_failed_turn_usage};
use tb_engine_api::*;
use tb_engine_kit::adapter_usage::read_acp_usage;
use tb_engine_kit::custom_acp_agents::{
    SUPPORTED_ACP_PROTOCOL_VERSION, StoredCustomAgent, Utf8LineDecoder, is_valid_acp_json_rpc_response, parse_acp_initialize_capabilities,
};
use tb_engine_kit::engine_children::EngineChildren;
use tb_engine_kit::engine_timeouts::{ENGINE_DEFAULT_TURN_TIMEOUT_MS, format_timeout_minutes};
use tb_engine_kit::turn_instructions::prepend_private_turn_instructions;
use tb_engine_kit::{
    ChildProcess, Env, Exit, KillOptions, Platform, Signal, SpawnOptions, TextTail, child, kill_process_tree, paths, resolve_engine_executable,
};
use tb_js::json::{Map, ValueExt, parse, stringify};
use tb_js::string::{tail16, trim, trim_end};
use tb_js::timer::{Timer, set_timeout};
use tb_js::{Deferred, JsError, Promise, Res, Value, bail, json, obj, re, spawn};
use tb_locale::host_t;
use tb_protocol::approval_mode::{ApprovalMode, resolve_approval_mode_for_engine};

use crate::js_values::{first, non_empty_string};
use crate::opencode_acp_adapter::{parse::extract_text_from_content, parse::tool_changes, types::ToolState};

#[cfg(all(test, unix))]
mod tests;

const INITIALIZE_TIMEOUT_MS: u64 = 15_000;
const REQUEST_TIMEOUT_MS: u64 = 15_000;
const STDERR_TAIL_CHARS: usize = 2048;
const KILL_GRACE_MS: u64 = 150;

pub const ACP_RPC_ERROR: &str = "AcpRpcError";

/// `new AcpRpcError(message, { code, data, isTimeout })`
fn acp_rpc_error(message: impl Into<String>) -> JsError {
    JsError::class(&[ACP_RPC_ERROR], message)
}

#[derive(Clone, Default)]
pub struct CustomAcpAdapterOptions {
    pub child_env: Option<Env>,
    pub config_path: Option<String>,
    pub workspace_path: Option<String>,
    pub turn_timeout_ms: Option<u64>,
}

struct PendingRpc {
    done: Deferred<Value>,
    /// Cleared when the entry is dropped.
    _timer: Option<Timer>,
}

struct ActiveTurn {
    text: RefCell<String>,
    on_progress: Option<Rc<dyn Fn(&str)>>,
    on_engine_event: Option<EventSink>,
    on_approval_request: Option<ApprovalHandler>,
    approval_mode: ApprovalMode,
    abort_signal: Option<tb_js::AbortSignal>,
    locale: Option<Locale>,
    /// The owner has declined an action.
    declined: Cell<bool>,
    /// Running tool calls; their parts come with different updates.
    tools: RefCell<HashMap<String, ToolCall>>,
    finished_tools: RefCell<HashSet<String>>,
    /// The session's cost before this turn; unknown for a session that this process did not start.
    cost_before: Cell<Option<f64>>,
    latest_cost: Cell<Option<f64>>,
}

#[derive(Default)]
struct ToolCall {
    state: ToolState,
    kind: Option<String>,
    /// The input it was last shown with, as JSON.
    announced: Option<String>,
}

impl ActiveTurn {
    /// Handed over at once and not waited for.
    fn emit(&self, event: EngineStreamEvent) {
        if let Some(receive) = &self.on_engine_event {
            drop(receive(event));
        }
    }
}

struct Inner {
    agent: StoredCustomAgent,
    options: CustomAcpAdapterOptions,
    child: RefCell<Option<ChildProcess>>,
    children: RefCell<Option<EngineChildren>>,
    stdout_decoder: RefCell<Utf8LineDecoder>,
    stderr_tail: RefCell<TextTail>,
    next_rpc_id: Cell<i64>,
    pending_rpcs: RefCell<IndexMap<i64, PendingRpc>>,
    /// `CustomAgentCapabilities` once the agent has answered `initialize`.
    initialized: RefCell<Option<Promise<Value>>>,
    live_sessions: RefCell<HashMap<String, String>>,
    /// The latest cumulative USD cost per ACP session, as the running agent process reported it.
    session_costs: RefCell<HashMap<String, f64>>,
    applied_session_models: RefCell<HashMap<String, String>>,
    active_turns: RefCell<HashMap<String, Rc<ActiveTurn>>>,
    destroyed: Cell<bool>,
}

#[derive(Clone)]
pub struct CustomAcpAdapter(Rc<Inner>);

fn is_object_like(value: &&Value) -> bool {
    value.is_object() || value.is_array()
}

/// Whether the agent said that the session itself is gone, so that a new one
/// may take its place.
fn is_unrecoverable_missing_session_error(error: &JsError, session_id: &str) -> bool {
    if !error.is(ACP_RPC_ERROR) || error.get("isTimeout").is_some() {
        return false;
    }
    let code = error.get("code").and_then(|code| code.as_i64());
    // Standard JSON-RPC errors (-32700..-32603) and ACP auth (-32000) / request-cancelled (-32800)
    // MUST preserve the bound session rather than silently rebinding to a fresh session.
    if matches!(code, Some(-32700 | -32600 | -32601 | -32602 | -32603 | -32000 | -32800)) {
        return false;
    }
    let message = error.message();
    if re!(
        r"\b(cancel(?:led|ed)?|abort(?:ed)?|unauthori[sz]ed|unauthenticated|forbidden|auth|token|timeout|timed\s+out|unavailable|storage|database|busy|temporary|transient|rate\s*limit|internal\s+error|method\s+not\s+found|file\s+not\s+found|path\s+not\s+found|directory\s+not\s+found|enoent)\b",
        "i"
    )
    .test(message)
    {
        return false;
    }
    let data = error.get("data");
    if let Some(data) = data.as_ref().filter(|data| data.is_object()) {
        let text = |key: &str| data.str_prop(key);
        // If error.data identifies a DIFFERENT session/resource ID, never rebind the requested session!
        let ids = ["sessionId", "session_id", "resourceId"];
        let mut named = ids.iter().filter_map(|key| non_empty_string(data.prop(key))).peekable();
        let names_one = named.peek().is_some();
        if named.any(|id| id != session_id) {
            return false;
        }
        let session_uri = format!("session://{session_id}");
        let uri = text("uri");
        if uri.is_some_and(|uri| uri.starts_with("session://") && uri != session_uri) {
            return false;
        }
        // If error.data points to a missing filesystem path/file/cwd rather than a session, preserve the bound session!
        if ["path", "file", "filePath", "cwd", "dir", "directory"].iter().any(|key| non_empty_string(data.prop(key)).is_some()) {
            return false;
        }
        if uri.is_some_and(|uri| uri.starts_with("file://") || uri.starts_with('/')) {
            return false;
        }
        if text("resourceType").is_some_and(|kind| kind.to_lowercase() != "session") {
            return false;
        }
        if text("resource").is_some_and(|resource| resource.to_lowercase() != "session" && resource != session_id) {
            return false;
        }
        // Only treat -32002 (Resource not found) with matching session identity/type as missing session.
        let is_this_session = ids.iter().any(|key| text(key) == Some(session_id))
            || uri.is_some_and(|uri| uri == session_id || uri == session_uri)
            || (!names_one && (text("resourceType") == Some("session") || text("resource") == Some("session")));
        if code == Some(-32002) && is_this_session {
            return true;
        }
    }
    // Never match bare "not found" (which conflates file/method/resource errors); require explicit session wording.
    re!(r"\b(session\s+not\s+found|unknown\s+session|no\s+such\s+session|session\s+does\s+not\s+exist|session\s+expired|missing\s+session)\b", "i")
        .test(message)
}

fn extract_text(update: &Value) -> String {
    if let Some(text) = update.str_prop("text") {
        return text.to_owned();
    }
    match update.prop("content") {
        Some(Value::Array(blocks)) => blocks.iter().filter_map(|block| block.str_prop("text")).collect(),
        Some(content) => content.str_prop("text").unwrap_or_default().to_owned(),
        None => String::new(),
    }
}

/// What the agent may be told about a permission request.
struct PermissionOptions<'a> {
    options: Vec<&'a Value>,
}

impl<'a> PermissionOptions<'a> {
    fn of(params: &'a Value) -> Self {
        Self { options: params.arr_prop("options").into_iter().flatten().filter(is_object_like).collect() }
    }

    /// Strict exact-kind lookup: never widen an owner's one-time approval to
    /// allow_always and never fall back to unknown option kinds.
    fn of_kind(&self, kind: &str) -> Vec<(&'a Value, &'a str)> {
        let options = self.options.iter().filter(|option| option.str_prop("kind") == Some(kind));
        options.filter_map(|option| Some((*option, option.str_prop("optionId").filter(|id| !id.is_empty())?))).collect()
    }

    fn first(&self, kind: &str) -> Option<&'a str> {
        self.of_kind(kind).first().map(|(_, id)| *id)
    }

    /// `(optionId, name)`. Only expose persistent `allow_always` when the
    /// Agent offers ONE unambiguous persistent option with a non-empty
    /// descriptive name so the approval card can show the exact option name
    /// and scope. If multiple persistent options exist or no name is provided,
    /// omit the persistent option instead of silently picking the first one
    /// (#339).
    fn unique_allow_always(&self) -> Option<(&'a str, &'a str)> {
        match self.of_kind("allow_always")[..] {
            [(option, id)] => Some((id, non_empty_string(option.prop("name"))?)),
            _ => None,
        }
    }

    fn deny(&self) -> Value {
        select(self.first("reject_once").or_else(|| self.first("reject_always")))
    }
}

fn select(option_id: Option<&str>) -> Value {
    match option_id {
        Some(id) => json!({ "outcome": "selected", "optionId": id }),
        None => json!({ "outcome": "cancelled" }),
    }
}

impl CustomAcpAdapter {
    pub fn new(agent: StoredCustomAgent, options: CustomAcpAdapterOptions) -> Self {
        Self(Rc::new(Inner {
            agent,
            options,
            child: RefCell::default(),
            children: RefCell::default(),
            stdout_decoder: RefCell::default(),
            stderr_tail: RefCell::new(TextTail::new(STDERR_TAIL_CHARS)),
            next_rpc_id: Cell::new(1),
            pending_rpcs: RefCell::default(),
            initialized: RefCell::default(),
            live_sessions: RefCell::default(),
            session_costs: RefCell::default(),
            applied_session_models: RefCell::default(),
            active_turns: RefCell::default(),
            destroyed: Cell::new(false),
        }))
    }

    /// The approval mode and the model of the Bot as they are now.
    async fn load_turn_config(&self) -> (ApprovalMode, Option<String>) {
        let Some(config_path) = &self.0.options.config_path else { return (ApprovalMode::Normal, None) };
        match read_validated_config_file(config_path, ReadOptions::execution()).await {
            Ok(config) => {
                let approval_mode = resolve_approval_mode_for_engine("custom-acp", config.get("approvalMode"), false);
                (approval_mode, config.get("model").and_then(Value::as_str).map(str::to_owned))
            }
            Err(_) => (ApprovalMode::Normal, None),
        }
    }

    fn send_raw(&self, payload: &Value) -> Res {
        let child = self.0.child.borrow().clone().filter(|child| child.stdio(0).is_some() && !child.killed());
        let Some(child) = child else { bail!("Custom ACP agent \"{}\" is not running.", self.0.agent.name) };
        drop(child.stdin().write(format!("{}\n", stringify(payload))));
        Ok(())
    }

    /// `None` or zero: waits without a limit.
    fn send_rpc(&self, method: &'static str, params: Value, timeout_ms: Option<u64>) -> Promise<Value> {
        let id = self.0.next_rpc_id.replace(self.0.next_rpc_id.get() + 1);
        let done = Deferred::new();
        let timer = timeout_ms.filter(|ms| *ms > 0).map(|ms| {
            let (owner, expired) = (Rc::downgrade(&self.0), done.clone());
            set_timeout(ms, move || {
                let Some(inner) = owner.upgrade() else { return };
                let pending = inner.pending_rpcs.borrow_mut().shift_remove(&id);
                expired.reject(acp_rpc_error(format!("Custom ACP agent \"{}\" timed out on {method}.", inner.agent.name)).with("isTimeout", true));
                drop(pending);
            })
        });
        self.0.pending_rpcs.borrow_mut().insert(id, PendingRpc { done: done.clone(), _timer: timer });
        if let Err(error) = self.send_raw(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })) {
            self.0.pending_rpcs.borrow_mut().shift_remove(&id);
            done.reject(error);
        }
        done.promise()
    }

    fn fail_all_pending(&self, error: &JsError) {
        let pending = std::mem::take(&mut *self.0.pending_rpcs.borrow_mut());
        for (_, request) in pending {
            request.done.reject(error.clone());
        }
    }

    fn is_current(&self, child: &ChildProcess) -> bool {
        self.0.child.borrow().as_ref().is_some_and(|current| current.same(child))
    }

    fn reset_process(&self) {
        let inner = &self.0;
        inner.child.borrow_mut().take();
        inner.initialized.borrow_mut().take();
        *inner.stdout_decoder.borrow_mut() = Utf8LineDecoder::new();
        inner.live_sessions.borrow_mut().clear();
        inner.session_costs.borrow_mut().clear();
        inner.applied_session_models.borrow_mut().clear();
        let turns = std::mem::take(&mut *inner.active_turns.borrow_mut());
        drop(turns);
    }

    /// The agent's process, started and greeted. Resolves with what it can do.
    fn ensure_ready(&self, cwd: &str) -> Res<Promise<Value>> {
        let agent = &self.0.agent;
        if self.0.destroyed.get() {
            bail!("Custom ACP adapter has been closed.");
        }
        let alive = self.0.child.borrow().as_ref().is_some_and(|child| !child.killed() && child.exit_code().is_none());
        if let Some(initialized) = self.0.initialized.borrow().clone().filter(|_| alive) {
            return Ok(initialized);
        }

        let env = self.0.options.child_env.clone().unwrap_or_else(Env::current);
        let Some(executable) = resolve_engine_executable(&agent.executable, &env, Platform::current()) else {
            let message = format!("Custom ACP agent \"{}\" executable not found: {}", agent.name, agent.executable);
            return Err(start_failed(message, &agent.name, "missing", &agent.executable));
        };
        let folder = chosen(agent.cwd.as_deref()).or(chosen(Some(cwd))).or(chosen(self.0.options.workspace_path.as_deref()));
        let options = SpawnOptions { cwd: Some(folder.map_or_else(paths::cwd, str::to_owned)), env: Some(env), windows_hide: true, ..SpawnOptions::default() };
        let child = child::spawn(&executable, &agent.args, options)?;
        *self.0.child.borrow_mut() = Some(child.clone());
        *self.0.children.borrow_mut() = Some(EngineChildren::new(child.pid()));
        *self.0.stdout_decoder.borrow_mut() = Utf8LineDecoder::new();
        *self.0.stderr_tail.borrow_mut() = TextTail::new(STDERR_TAIL_CHARS);
        let ready = Rc::new(Cell::new(false));
        self.listen(&child, ready.clone());

        let greeting = self.send_rpc(
            "initialize",
            json!({
                "protocolVersion": SUPPORTED_ACP_PROTOCOL_VERSION,
                "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
                "clientInfo": { "name": "tarobird", "version": "1.7.0" },
            }),
            Some(INITIALIZE_TIMEOUT_MS),
        );
        let adapter = self.clone();
        let initialized = Promise::start(async move {
            let name = &adapter.0.agent.name;
            let capabilities = greeting.await.and_then(|result| {
                if !result.is_object() {
                    bail!("Custom ACP agent \"{name}\" returned an invalid initialize response.");
                }
                parse_acp_initialize_capabilities(&result)?.ok_or_else(|| {
                    JsError::new(format!(
                        "Custom ACP agent \"{name}\" returned an unsupported ACP protocolVersion (only ACP v{SUPPORTED_ACP_PROTOCOL_VERSION} is supported)."
                    ))
                })
            });
            let error = match capabilities {
                Ok(capabilities) => {
                    ready.set(true);
                    return Ok(capabilities);
                }
                Err(error) => error,
            };
            if adapter.is_current(&child) {
                adapter.reset_process();
            }
            drop(kill_process_tree(child.pid(), KillOptions { grace_ms: Some(KILL_GRACE_MS), ..KillOptions::default() }));
            if !error.is(ACP_RPC_ERROR) {
                return Err(error);
            }
            Err(if error.get("isTimeout").is_some() {
                start_failed(error.message(), name, "silent", (INITIALIZE_TIMEOUT_MS / 1000).to_string())
            } else {
                start_failed(error.message(), name, "failed", error.message())
            })
        });
        if !initialized.is_settled() {
            *self.0.initialized.borrow_mut() = Some(initialized.clone());
        }
        Ok(initialized)
    }

    /// `ready`: the agent has answered `initialize`.
    fn listen(&self, child: &ChildProcess, ready: Rc<Cell<bool>>) {
        let adapter = self.clone();
        child.stderr().on_data(move |chunk| adapter.0.stderr_tail.borrow_mut().push(chunk));
        let adapter = self.clone();
        child.stdout().on_data(move |chunk| {
            let lines = adapter.0.stdout_decoder.borrow_mut().push(chunk);
            adapter.handle_stdout_lines(lines);
        });
        let adapter = self.clone();
        child.stdout().on_end(move || {
            let lines = adapter.0.stdout_decoder.borrow_mut().flush();
            adapter.handle_stdout_lines(lines);
        });
        let (adapter, own) = (self.clone(), child.clone());
        child.on_error(move |error| {
            let name = &adapter.0.agent.name;
            let message = format!("Custom ACP agent \"{name}\" failed to start: {}", error.message());
            adapter.process_lost(&own, start_failed(message, name, "failed", error.message()));
        });
        // Whoever ends the agent on purpose has let go of it before.
        let (adapter, own, children) = (self.clone(), child.clone(), self.0.children.borrow().clone());
        child.on_exit(move |exit| {
            if let Some(children) = &children {
                drop(children.end(adapter.is_current(&own) && exit.code != Some(0)));
            }
        });
        let (adapter, own) = (self.clone(), child.clone());
        child.on_close(move |exit| {
            let error = adapter.exit_error(exit, ready.get());
            adapter.process_lost(&own, error);
        });
    }

    fn exit_error(&self, exit: Exit, ready: bool) -> JsError {
        let code = exit.code.map_or_else(|| "null".to_owned(), |code| code.to_string());
        let signal = exit.signal.map_or("null", Signal::name);
        let (stderr, name) = (self.0.stderr_tail.borrow(), &self.0.agent.name);
        let stderr = trim(stderr.text());
        let tail = if stderr.is_empty() { String::new() } else { format!(" ({})", tail16(stderr, 240)) };
        let message = format!("Custom ACP agent \"{name}\" exited (code={code}, signal={signal}){tail}");
        if ready { JsError::new(message) } else { start_failed(message, name, "failed", last_error_line(stderr)) }
    }

    fn process_lost(&self, child: &ChildProcess, error: JsError) {
        self.fail_all_pending(&error);
        if self.is_current(child) {
            self.reset_process();
        }
    }

    fn handle_stdout_lines(&self, lines: Vec<String>) {
        for line in lines {
            let Ok(message) = parse(&line) else { continue };
            if !message.is_object() {
                continue;
            }
            // Response to one of our outgoing RPC calls
            if let Some(id) = message.f64_prop("id").filter(|_| message.get("method").is_none()) {
                let known = (id.fract() == 0.0).then(|| self.0.pending_rpcs.borrow_mut().shift_remove(&(id as i64))).flatten();
                if let Some(request) = known {
                    request.done.settle(self.read_response(&message));
                }
                continue;
            }
            if message.str_prop("jsonrpc") != Some("2.0") {
                continue;
            }
            let Some(method) = message.str_prop("method") else { continue };
            let params = first([message.get("params")]).cloned().unwrap_or_else(|| json!({}));
            match message.get("id") {
                // Inbound server-initiated request (e.g. session/request_permission)
                Some(id) => spawn(self.clone().handle_inbound_request(id.clone(), method.to_owned(), params)),
                // Notification (e.g. session/update)
                None if method == "session/update" => self.handle_update(&params),
                None => {}
            }
        }
    }

    fn read_response(&self, message: &Value) -> Res<Value> {
        if !is_valid_acp_json_rpc_response(message) {
            return Err(acp_rpc_error(format!(
                "Custom ACP agent \"{}\" returned an invalid JSON-RPC 2.0 response envelope (must contain either result or a valid error).",
                self.0.agent.name
            )));
        }
        let Some(error) = message.get("error") else { return Ok(message.get("result").cloned().unwrap_or(Value::Null)) };
        let failure = acp_rpc_error(error.str_prop("message").unwrap_or_default()).with("code", error.f64_prop("code").unwrap_or_default() as i64);
        Err(match error.get("data") {
            Some(data) => failure.with("data", data.clone()),
            None => failure,
        })
    }

    fn handle_update(&self, params: &Value) {
        let session_id = params.str_prop("sessionId").unwrap_or_default();
        let nothing = Value::Null;
        let update = params.prop("update").unwrap_or(&nothing);
        if update.str_prop("sessionUpdate") == Some("usage_update") {
            let cost = update.prop("cost").filter(|cost| cost.str_prop("currency") == Some("USD"));
            if let Some(amount) = cost.and_then(|cost| cost.f64_prop("amount")).filter(|amount| *amount >= 0.0) {
                let mut costs = self.0.session_costs.borrow_mut();
                let high = costs.entry(session_id.to_owned()).or_insert(amount);
                *high = high.max(amount);
                if let Some(turn) = self.0.active_turns.borrow().get(session_id) {
                    if turn.cost_before.get().is_none() {
                        turn.cost_before.set(Some(*high));
                    }
                    turn.latest_cost.set(Some(*high));
                }
            }
            return;
        }
        let Some(turn) = self.0.active_turns.borrow().get(session_id).cloned() else { return };
        let session = Some(session_id.to_owned());
        let tool_call_id = update.str_prop("toolCallId").map(str::to_owned);
        let kind = update.str_prop("sessionUpdate").unwrap_or_default();
        let tool_key = tool_call_id.clone().unwrap_or_default();
        let status = update.str_prop("status").unwrap_or_default();
        let ended = status == "completed" || status == "failed";
        if kind == "tool_call" || kind == "tool_call_update" {
            // Some agents send the result on the initial call and repeat it as an update.
            // Without an id, independent calls cannot be distinguished from repeats.
            if !tool_key.is_empty() {
                let mut finished = turn.finished_tools.borrow_mut();
                if finished.contains(&tool_key) {
                    return;
                }
                if ended {
                    finished.insert(tool_key.clone());
                }
            }
            let mut tools = turn.tools.borrow_mut();
            let before = tools.get(&tool_key).map_or_else(|| "pending".to_owned(), |tool| tool.state.status.clone());
            let tool = tools.entry(tool_key.clone()).or_insert_with(|| ToolCall { state: ToolState::first_seen(update), ..ToolCall::default() });
            tool.state.merge(update);
            tool.state.merge_content(update);
            if let Some(kind) = non_empty_string(update.prop("kind")) {
                tool.kind = Some(kind.to_owned());
            }
            let moved = tool.state.status != before;
            if ended {
                self.command_finished(session_id, &tool_key);
            } else if kind == "tool_call" || moved {
                self.command_started(session_id, &tool_key, tool.kind.as_deref(), tool.state.raw_input.as_ref());
            }
            // An agent may begin with a stub and send the input later: the call is shown again with it.
            let input = first([tool.state.raw_input.as_ref(), update.prop("locations")]).cloned();
            let again = tool.announced.as_deref().filter(|announced| moved || *announced == "{}");
            let new = input.as_ref().is_some_and(|input| again.is_some_and(|announced| stringify(input) != announced));
            if kind == "tool_call" || new {
                let input = input.unwrap_or_else(|| json!({}));
                tool.announced = Some(stringify(&input));
                let tool_name = tool.state.name.clone();
                drop(tools);
                turn.emit(EngineStreamEvent::ToolUse(ToolUse {
                    tool_name,
                    tool_input: Some(input),
                    tool_use_id: tool_call_id.clone(),
                    session_id: session.clone(),
                }));
            }
        }
        match kind {
            "agent_message_chunk" => {
                let text = extract_text(update);
                if text.is_empty() {
                    return;
                }
                turn.text.borrow_mut().push_str(&text);
                if let Some(on_progress) = &turn.on_progress {
                    // Shared, not copied: only the line above ever changes the text, and
                    // it never runs from inside a callback.
                    on_progress(&turn.text.borrow());
                }
                turn.emit(EngineStreamEvent::AssistantText(TextEvent { text, delta: true, session_id: session }));
            }
            "agent_thought_chunk" => {
                let text = extract_text(update);
                if !text.is_empty() {
                    turn.emit(EngineStreamEvent::Thinking(TextEvent { text, delta: true, session_id: session }));
                }
            }
            "tool_call" | "tool_call_update" if ended => {
                let Some(ToolCall { state: tool, .. }) = turn.tools.borrow_mut().remove(&tool_key) else { return };
                let raw = first([update.prop("rawOutput")]);
                // `content` is what an agent shows of a result, `rawOutput` is its own record of it.
                let shown = Some(extract_text_from_content(update.prop("content"))).filter(|text| !text.is_empty()).unwrap_or_else(|| extract_text(update));
                let output = if shown.is_empty() {
                    let text = raw.and_then(|raw| raw.as_str().or_else(|| raw.str_prop("output"))).map(str::to_owned);
                    text.or_else(|| tool.last_output.clone()).or_else(|| raw.map(stringify)).unwrap_or_default()
                } else {
                    shown
                };
                let changes = Some(tool_changes(&tool, tool.last_output.as_deref())).filter(|changes| status == "completed" && !changes.is_empty());
                turn.emit(EngineStreamEvent::ToolResult(ToolResult {
                    tool_name: Some(tool.name),
                    tool_use_id: tool_call_id,
                    output: Some(if output.is_empty() { status.to_owned() } else { output }),
                    is_error: Some(status == "failed"),
                    changes,
                    session_id: session,
                    ..ToolResult::default()
                }));
            }
            _ => {}
        }
    }

    /// The agent runs a tool, or may run it now. Only a shell command leaves a
    /// process behind.
    fn command_started(&self, session_id: &str, tool_id: &str, kind: Option<&str>, input: Option<&Value>) {
        if kind != Some("execute") && input.and_then(|input| input.str_prop("command")).is_none() {
            return;
        }
        let background = input.is_some_and(|input| ["background", "run_in_background"].iter().any(|key| input.bool_prop(key) == Some(true)));
        if let Some(children) = &*self.0.children.borrow() {
            children.started(&format!("{session_id}/{tool_id}"), background);
        }
    }

    fn command_finished(&self, session_id: &str, tool_id: &str) {
        if let Some(children) = &*self.0.children.borrow() {
            children.finished(&format!("{session_id}/{tool_id}"));
        }
    }

    fn note_allowed_command(&self, params: &Value, outcome: &Value) {
        let session_id = params.str_prop("sessionId").unwrap_or_default();
        let Some(turn) = self.0.active_turns.borrow().get(session_id).cloned() else { return };
        let options = PermissionOptions::of(params);
        let allowed = ["allow_once", "allow_always"].iter().flat_map(|kind| options.of_kind(kind)).any(|(_, id)| outcome.str_prop("optionId") == Some(id));
        if !allowed {
            return;
        }
        let nothing = Value::Null;
        let tool_call = params.prop("toolCall").unwrap_or(&nothing);
        let tool_id = tool_call.str_prop("toolCallId").unwrap_or_default();
        let tools = turn.tools.borrow();
        let known = tools.get(tool_id);
        let kind = tool_call.str_prop("kind").or_else(|| known?.kind.as_deref());
        self.command_started(session_id, tool_id, kind, tool_call.prop("rawInput").or_else(|| known?.state.raw_input.as_ref()));
    }

    async fn handle_inbound_request(self, id: Value, method: String, params: Value) {
        let answer = if method == "session/request_permission" {
            let outcome = self.decide_permission(&params).await;
            self.note_allowed_command(&params, &outcome);
            json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": outcome } })
        } else {
            let error = json!({ "code": -32601, "message": format!("Unsupported client method: {method}") });
            json!({ "jsonrpc": "2.0", "id": id, "error": error })
        };
        let _ = self.send_raw(&answer);
    }

    async fn decide_permission(&self, params: &Value) -> Value {
        let session_id = params.str_prop("sessionId").unwrap_or_default();
        let turn = self.0.active_turns.borrow().get(session_id).cloned();
        let options = PermissionOptions::of(params);
        let allow_once = options.first("allow_once");
        let persistent = options.unique_allow_always();
        let allow_always = persistent.map(|(id, _)| id);
        let Some(turn) = turn else { return options.deny() };
        if turn.approval_mode == ApprovalMode::Bypass {
            return select(allow_once.or_else(|| options.first("allow_always")));
        }
        // Fail closed when normal mode has no interactive owner approval handler.
        let Some(ask) = turn.on_approval_request.clone() else { return options.deny() };
        if allow_once.is_none() && allow_always.is_none() {
            // No unambiguous positive ACP option kind was offered: fail closed without presenting a misleading approval card.
            return options.deny();
        }
        let tool_call = params.prop("toolCall").filter(is_object_like).cloned().unwrap_or_else(|| json!({}));
        let tool_name = non_empty_string(tool_call.prop("title")).or_else(|| tool_call.str_prop("kind")).unwrap_or(&self.0.agent.name).to_owned();
        let base_input = first([tool_call.prop("rawInput")]).unwrap_or(&tool_call);
        // Surface the exact Agent-provided persistent option name & scope inside
        // toolInput (rendered verbatim on the approval card) so the owner always
        // sees what ACP `allow_always` actually grants before approving.
        let tool_input = match persistent {
            Some((option_id, name)) => {
                let fields = match base_input {
                    Value::Object(fields) => fields.clone(),
                    other => Map::from_iter([("input".to_owned(), other.clone())]),
                };
                obj! { ..fields, "acpPersistentPermission": json!({ "optionId": option_id, "name": name, "kind": "allow_always" }) }
            }
            None => base_input.clone(),
        };
        let decision = ask(ApprovalRequest {
            engine: Engine::CustomAcp,
            tool_name,
            tool_input,
            worker_name: None,
            cwd: None,
            session_id: Some(session_id.to_owned()),
            abort_signal: turn.abort_signal.clone(),
            permission_suggestions: Some(options.options.iter().map(|option| (*option).clone()).collect()),
            approval_scopes: Some(ApprovalScopes { once: allow_once.map(|_| "once"), session: allow_always.map(|_| "always") }),
            supports_answer_progress: false,
        });
        match decision.await {
            // Owner "session" scope maps ONLY to the unique named ACP allow_always;
            // owner "once" scope MUST ONLY pick allow_once (never escalate to allow_always).
            Ok(ApprovalDecision::Allow { session, .. }) => {
                let selected = if session { allow_always.or(allow_once) } else { allow_once };
                selected.map_or_else(|| options.deny(), |id| select(Some(id)))
            }
            Ok(ApprovalDecision::Deny | ApprovalDecision::DenyWith(_)) => {
                turn.declined.set(true);
                options.deny()
            }
            Err(_) => select(None),
        }
    }

    async fn resolve_acp_session(&self, session_id: &str, cwd: &str, capabilities: &Value) -> Res<String> {
        let existing = self.0.live_sessions.borrow().get(session_id).cloned();
        if let Some(existing) = existing.filter(|id| !id.is_empty()) {
            return Ok(existing);
        }
        let remember = |key: &str, id: &str| drop(self.0.live_sessions.borrow_mut().insert(key.to_owned(), id.to_owned()));

        let is_placeholder = session_id.is_empty() || session_id.starts_with("tarobot-") || session_id.starts_with("telegram-");
        if !is_placeholder && capabilities.bool_prop("loadSession") == Some(true) {
            let params = json!({ "sessionId": session_id, "cwd": cwd, "mcpServers": [] });
            match self.send_rpc("session/load", params, Some(REQUEST_TIMEOUT_MS)).await {
                Ok(_) => {
                    remember(session_id, session_id);
                    return Ok(session_id.to_owned());
                }
                // Only fall back to session/new when the agent explicitly reports that the
                // session itself does not exist; preserve the bound session on -32601,
                // non-session -32002 (e.g. missing path), -32603, storage/auth/timeout errors.
                Err(error) if is_unrecoverable_missing_session_error(&error, session_id) => {}
                Err(error) => return Err(error),
            }
        }

        let created = self.send_rpc("session/new", json!({ "cwd": cwd, "mcpServers": [] }), Some(REQUEST_TIMEOUT_MS)).await?;
        let Some(acp_session_id) = non_empty_string(created.prop("sessionId")) else {
            bail!("Custom ACP agent \"{}\" did not return a sessionId from session/new.", self.0.agent.name);
        };
        remember(session_id, acp_session_id);
        remember(acp_session_id, acp_session_id);
        self.0.session_costs.borrow_mut().insert(acp_session_id.to_owned(), 0.0);
        Ok(acp_session_id.to_owned())
    }

    /// What the agent reported for this turn. Its provider is unknown, so a
    /// missing amount is never estimated.
    fn turn_usage(turn: &ActiveTurn, response: Option<&Value>) -> Option<AdapterUsage> {
        let usage = response.and_then(|response| read_acp_usage(response.prop("usage"))).map(|read| read.usage);
        // The reported cost is that of the whole session.
        match turn.latest_cost.get().zip(turn.cost_before.get()).filter(|(cost, before)| cost > before) {
            Some((cost, before)) => Some(AdapterUsage { cost_usd: Some(cost - before), ..usage.unwrap_or_default() }),
            None => usage,
        }
    }

    async fn run_user_message(self, session_id: String, input: UserMessageInput) -> Res<AdapterResponse> {
        let folders = [input.workspace_override.as_deref(), self.0.options.workspace_path.as_deref(), self.0.agent.cwd.as_deref()];
        let cwd = folders.into_iter().find_map(chosen).map_or_else(paths::cwd, str::to_owned);
        let capabilities = self.ensure_ready(&cwd)?.await?;
        let (approval_mode, model) = self.load_turn_config().await;
        let acp_session_id = self.resolve_acp_session(&session_id, &cwd, &capabilities).await?;
        let committed = input.committed_config.as_ref().and_then(|(model, _)| model.clone());
        let desired_model = committed.or(model).unwrap_or_default();
        let desired_model = trim(&desired_model);
        let applied = self.0.applied_session_models.borrow().get(&acp_session_id).is_some_and(|model| model == desired_model);
        if !desired_model.is_empty() && capabilities.bool_prop("modelSelection") == Some(true) && !applied {
            let params = json!({ "sessionId": acp_session_id, "modelId": desired_model });
            self.send_rpc("session/set_model", params, Some(REQUEST_TIMEOUT_MS)).await?;
            self.0.applied_session_models.borrow_mut().insert(acp_session_id.clone(), desired_model.to_owned());
        }
        if let Some(on_event) = &input.on_engine_event {
            on_event(EngineStreamEvent::Session { session_id: Some(acp_session_id.clone()) }).await?;
        }

        let mut parts = Vec::new();
        if let Some(instructions) = chosen(input.instructions.as_deref()) {
            parts.push(format!("[System Instructions]\n{instructions}\n[End Instructions]"));
        }
        parts.push(prepend_private_turn_instructions(&input.text, input.turn_instructions.as_deref()));
        parts.extend(input.files.iter().map(|file| format!("Attachment: {file}")));
        let prompt = parts.join("\n");

        if input.abort_signal.as_ref().is_some_and(tb_js::AbortSignal::is_aborted) {
            return Err(turn_cancelled("Turn cancelled before prompt dispatch."));
        }
        let turn = Rc::new(ActiveTurn {
            text: RefCell::default(),
            on_progress: input.on_progress.clone(),
            on_engine_event: input.on_engine_event.clone(),
            on_approval_request: input.on_approval_request.clone(),
            approval_mode,
            abort_signal: input.abort_signal.clone(),
            locale: input.locale,
            declined: Cell::new(false),
            tools: RefCell::default(),
            finished_tools: RefCell::default(),
            cost_before: Cell::new(self.0.session_costs.borrow().get(&acp_session_id).copied()),
            latest_cost: Cell::new(None),
        });
        self.0.active_turns.borrow_mut().insert(acp_session_id.clone(), turn.clone());

        let aborted = Rc::new(Cell::new(false));
        let cancel = {
            let (adapter, session_id) = (self.clone(), acp_session_id.clone());
            move || drop(adapter.send_raw(&json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": session_id } })))
        };
        let listener = input.abort_signal.as_ref().map(|signal| {
            let (aborted, cancel) = (aborted.clone(), cancel.clone());
            signal.on_abort(move |_| {
                aborted.set(true);
                cancel();
            })
        });
        let timeout_ms = if input.disable_runtime_timeout { None } else { Some(self.0.options.turn_timeout_ms.unwrap_or(ENGINE_DEFAULT_TURN_TIMEOUT_MS)) };
        let params = json!({ "sessionId": acp_session_id, "prompt": [{ "type": "text", "text": prompt }] });
        let response = self.send_rpc("session/prompt", params, timeout_ms).await.map_err(|error| match timeout_ms {
            Some(limit) if error.get("isTimeout").is_some() => {
                cancel();
                JsError::new(format!("Custom ACP turn timed out after {}", format_timeout_minutes(limit)))
            }
            _ => error,
        });
        let usage = Self::turn_usage(&turn, response.as_ref().ok());
        drop(listener);
        for tool_id in turn.tools.borrow().keys() {
            self.command_finished(&acp_session_id, tool_id);
        }
        {
            let mut turns = self.0.active_turns.borrow_mut();
            if turns.get(&acp_session_id).is_some_and(|current| Rc::ptr_eq(current, &turn)) {
                turns.remove(&acp_session_id);
            }
        }
        let response = response.map_err(|error| with_failed_turn_usage(error, usage.as_ref()))?;
        let cancelled = response.str_prop("stopReason") == Some("cancelled");
        let text = turn.text.borrow().clone();
        if !aborted.get() && cancelled && turn.declined.get() {
            // An agent may end the turn when an action is declined. That is the owner's choice, not a stop.
            let note = host_t!(turn.locale.unwrap_or(Locale::En), "已拒绝执行该操作，{0} 已停止本轮。", &self.0.agent.name);
            return Ok(AdapterResponse {
                text: if trim(&text).is_empty() { note } else { format!("{}\n\n{note}", trim_end(&text)) },
                session_id: Some(acp_session_id).filter(|id| *id != session_id),
                usage,
                ..AdapterResponse::default()
            });
        }
        if aborted.get() || cancelled {
            return Err(with_failed_turn_usage(turn_cancelled("Custom ACP turn cancelled."), usage.as_ref()));
        }
        let text = chosen(Some(&text)).or_else(|| response.str_prop("text")).map(trim).unwrap_or_default();
        Ok(AdapterResponse {
            text: if text.is_empty() {
                host_t!(turn.locale.unwrap_or(Locale::En), "{0} 已完成这次请求，没有文字回复。", &self.0.agent.name)
            } else {
                text.to_owned()
            },
            session_id: Some(acp_session_id).filter(|id| *id != session_id),
            usage,
            ..AdapterResponse::default()
        })
    }
}

/// `text || …`
fn chosen(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !text.is_empty())
}

#[async_trait(?Send)]
impl EngineAdapter for CustomAcpAdapter {
    /// The original does not declare `supportsTurnScopedEnv`, and only a
    /// declared `false` counts as unsupported.
    fn supports_turn_scoped_env(&self) -> bool {
        true
    }

    async fn create_session(&self, chat_id: i64) -> Res<String> {
        Ok(format!("tarobot-{chat_id}"))
    }

    async fn send_user_message(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        Promise::start(self.clone().run_user_message(session_id.to_owned(), input)).await
    }

    async fn destroy(&self) -> Res {
        self.0.destroyed.set(true);
        let child = self.0.child.borrow().clone();
        self.fail_all_pending(&JsError::new("Custom ACP adapter destroyed."));
        self.reset_process();
        let Some(child) = child else { return Ok(()) };
        match child.pid() {
            Some(pid) => {
                let _ = kill_process_tree(Some(pid), KillOptions { grace_ms: Some(KILL_GRACE_MS), ..KillOptions::default() }).await;
            }
            None => {
                child.kill(Signal::SIGTERM);
            }
        }
        Ok(())
    }
}
