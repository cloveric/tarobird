//! `src/codex/omp-rpc-client.ts`: one `omp --mode rpc-ui` process and the
//! commands it answers.
//!
//! Dropping a future of this module never takes a command back: it was written
//! when the method was called.
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::{Rc, Weak};

use indexmap::IndexMap;
use tb_engine_kit::omp_executable::resolve_omp_launch_command;
use tb_engine_kit::{ChildProcess, Env, Exit, KillOptions, Platform, Signal, SpawnFn, SpawnOptions, Stdio, TextTail, kill_process_tree, spawn_engine_fn};
use tb_js::json::ValueExt;
use tb_js::string::tail16;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortSignal, Deferred, JsError, Map, Promise, Res, Value, obj};

use crate::omp_rpc_protocol::{OMP_PROTOCOL_VERSION_ERROR, OmpFrameDecoder, encode_omp_record, omp_extension_ui_needs_response, select_omp_protocol_version};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OmpLaunchSpec {
    pub command: String,
    pub args: Vec<String>,
}

/// Ends a process with everything it started.
pub type KillProcessTreeFn = Rc<dyn Fn(Option<u32>) -> Promise<()>>;

pub type OnOmpEvent = Rc<dyn Fn(&Value, &OmpRpcClient)>;

/// The original can also take the other listeners here; nobody does, they are
/// added to the started client.
#[derive(Clone, Default)]
pub struct OmpRpcClientOptions {
    pub launch: OmpLaunchSpec,
    pub cwd: String,
    pub env: Env,
    /// RPC mode flag: "rpc-ui" (default for live sessions) or "rpc" (headless catalog).
    pub mode: Option<&'static str>,
    pub args: Vec<String>,
    pub startup_timeout_ms: Option<u64>,
    pub signal: Option<AbortSignal>,
    /// Attached before the first frame is read.
    pub on_event: Option<OnOmpEvent>,
    pub spawn_fn: Option<SpawnFn>,
    pub kill_process_tree_fn: Option<KillProcessTreeFn>,
}

#[derive(Clone, Debug)]
pub struct OmpExit {
    pub code: Option<i64>,
    pub signal: Option<Signal>,
    pub expected: bool,
    pub stderr_tail: String,
    pub fatal_error: Option<JsError>,
}

pub const OMP_STARTUP_ERROR: &str = "OmpStartupError";
pub const OMP_RPC_COMMAND_ERROR: &str = "OmpRpcCommandError";

/// `reason` is `spawn`, `exit`, `timeout` or `protocol`.
pub fn omp_startup_error(message: impl Into<String>, reason: &'static str, exit: Option<OmpExit>) -> JsError {
    let error = JsError::class(&[OMP_STARTUP_ERROR], message).with("reason", reason);
    match exit {
        Some(exit) => error.with_data(exit),
        None => error,
    }
}

#[derive(Clone, Debug, Default)]
pub struct OmpRpcErrorDetails {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub http_status: Option<f64>,
    pub retryable: Option<bool>,
}

impl OmpRpcErrorDetails {
    /// The details inside the `error` of a `prompt_result`.
    pub fn read(error: Option<&Value>) -> Self {
        let text = |key: &str| error.and_then(|error| error.str_prop(key)).map(str::to_owned);
        Self {
            provider: text("provider"),
            model: text("model"),
            http_status: error.and_then(|error| error.f64_prop("httpStatus")),
            retryable: error.and_then(|error| error.bool_prop("retryable")),
        }
    }
}

/// The command is readable with `error.get_str("command")`.
pub fn omp_rpc_command_error(command: &str, message: impl Into<String>, code: Option<&str>, details: OmpRpcErrorDetails) -> JsError {
    let mut error = JsError::class(&[OMP_RPC_COMMAND_ERROR], message).with("command", command);
    if let Some(code) = code {
        error = error.with_code(code);
    }
    if let Some(status) = details.http_status {
        error.set("httpStatus", status);
    }
    if let Some(provider) = details.provider {
        error.set("provider", provider);
    }
    if let Some(model) = details.model {
        error.set("model", model);
    }
    if let Some(retryable) = details.retryable {
        error.set("retryable", retryable);
    }
    error
}

fn command_error(command: &str, message: impl Into<String>, code: Option<&str>) -> JsError {
    omp_rpc_command_error(command, message, code, OmpRpcErrorDetails::default())
}

/// What a command was answered with. The data may be a whole history, so it is
/// shared and not copied.
#[derive(Clone, Debug)]
pub struct OmpAnswer {
    pub id: String,
    pub data: Option<Rc<Value>>,
}

struct Pending {
    command: String,
    done: Deferred<OmpAnswer>,
    timer: Option<Timer>,
}

const DEFAULT_STARTUP_TIMEOUT_MS: u64 = 30_000;
pub const QUICK_COMMAND_TIMEOUT_MS: u64 = 30_000;
const STDERR_TAIL_CHARS: usize = 8 * 1024;

type FrameListener = Rc<dyn Fn(&Value)>;

/// A JavaScript `Set` of listeners.
#[derive(Default)]
struct Listeners {
    entries: RefCell<Vec<(u64, FrameListener)>>,
    last: Cell<u64>,
}

impl Listeners {
    fn add(self: &Rc<Self>, listener: impl Fn(&Value) + 'static) -> OmpListener {
        let id = self.last.get() + 1;
        self.last.set(id);
        self.entries.borrow_mut().push((id, Rc::new(listener)));
        OmpListener { set: Rc::downgrade(self), id }
    }

    fn is_empty(&self) -> bool {
        self.entries.borrow().is_empty()
    }

    /// Like iterating a `Set`: one removed meanwhile is not called any more,
    /// one added meanwhile is.
    fn emit(&self, frame: &Value) {
        let mut called = 0;
        loop {
            let next = self.entries.borrow().iter().find(|(id, _)| *id > called).cloned();
            let Some((id, listener)) = next else { return };
            called = id;
            listener(frame);
        }
    }

    fn clear(&self) {
        let removed = std::mem::take(&mut *self.entries.borrow_mut());
        drop(removed);
    }
}

/// A registered listener. Dropping this value changes nothing.
#[derive(Clone)]
pub struct OmpListener {
    set: Weak<Listeners>,
    id: u64,
}

impl OmpListener {
    pub fn off(&self) {
        let Some(set) = self.set.upgrade() else { return };
        let removed = {
            let mut entries = set.entries.borrow_mut();
            entries.iter().position(|(id, _)| *id == self.id).map(|index| entries.remove(index))
        };
        drop(removed);
    }
}

#[derive(Default)]
struct AllListeners {
    event: Rc<Listeners>,
    prompt_result: Rc<Listeners>,
    settled: Rc<Listeners>,
    queue: Rc<Listeners>,
    subagent_lifecycle: Rc<Listeners>,
    subagent_progress: Rc<Listeners>,
    subagent_event: Rc<Listeners>,
    btw_record: Rc<Listeners>,
    btw_delta: Rc<Listeners>,
    ui: Rc<Listeners>,
    commands: Rc<Listeners>,
    host_tool_call: Rc<Listeners>,
    host_tool_cancel: Rc<Listeners>,
    goal_updated: Rc<Listeners>,
}

struct Inner {
    child: ChildProcess,
    kill_tree: KillProcessTreeFn,
    /// In the order the commands were sent.
    pending: RefCell<IndexMap<String, Pending>>,
    decoder: RefCell<OmpFrameDecoder>,
    listeners: AllListeners,
    ready: Deferred<Rc<Value>>,
    stderr_tail: RefCell<TextTail>,
    sequence: Cell<u64>,
    closing: Cell<bool>,
    exit: RefCell<Option<OmpExit>>,
    fatal_error: RefCell<Option<JsError>>,
    protocol_version: Cell<u8>,
    exited: Deferred<OmpExit>,
}

/// Cheap to clone; dropping it does not end the process.
#[derive(Clone)]
pub struct OmpRpcClient(Rc<Inner>);

macro_rules! listeners {
    ($($method:ident => $set:ident),* $(,)?) => {
        $(pub fn $method(&self, listener: impl Fn(&Value) + 'static) -> OmpListener {
            self.0.listeners.$set.add(listener)
        })*
    };
}

impl OmpRpcClient {
    fn new(child: ChildProcess, kill_tree: KillProcessTreeFn) -> Self {
        let inner = Rc::new(Inner {
            child: child.clone(),
            kill_tree,
            pending: RefCell::default(),
            decoder: RefCell::default(),
            listeners: AllListeners::default(),
            ready: Deferred::new(),
            stderr_tail: RefCell::new(TextTail::new(STDERR_TAIL_CHARS)),
            sequence: Cell::new(0),
            closing: Cell::new(false),
            exit: RefCell::new(None),
            fatal_error: RefCell::new(None),
            protocol_version: Cell::new(1),
            exited: Deferred::new(),
        });
        let client = inner.clone();
        child.on_close(move |exit| client.finish(exit));
        let client = inner.clone();
        child.on_exit(move |exit| {
            let client = client.clone();
            set_timeout(50, move || client.finish(exit)).forget();
        });
        let client = inner.clone();
        child.on_error(move |_| client.finish(Exit { code: None, signal: None }));
        let client = inner.clone();
        child.stdout().on_data(move |chunk| client.receive(chunk));
        let client = inner.clone();
        child.stderr().on_data(move |chunk| client.stderr_tail.borrow_mut().push(chunk));
        Self(inner)
    }

    /// The `ready` frame of the process.
    pub fn ready(&self) -> Option<Rc<Value>> {
        self.0.ready.promise().peek()?.ok()
    }

    pub fn alive(&self) -> bool {
        self.0.alive()
    }

    pub fn pid(&self) -> Option<u32> {
        self.0.child.pid()
    }

    pub fn exited(&self) -> Promise<OmpExit> {
        self.0.exited.promise()
    }

    /// `this.client === other`
    pub fn same(&self, other: &OmpRpcClient) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub async fn start(options: OmpRpcClientOptions) -> Res<OmpRpcClient> {
        tb_js::abort::check(options.signal.as_ref())?;
        let command = match options.spawn_fn {
            Some(_) => Some(options.launch.command.clone()),
            None => resolve_omp_launch_command(&options.launch.command, &options.env, Platform::current()),
        };
        let Some(command) = command else {
            return Err(omp_startup_error("omp executable was not found", "spawn", None));
        };
        let mut args = options.launch.args.clone();
        args.extend(["--mode".to_owned(), options.mode.unwrap_or("rpc-ui").to_owned()]);
        args.extend(options.args);
        let spawn = options.spawn_fn.unwrap_or_else(spawn_engine_fn);
        let launch =
            SpawnOptions { cwd: Some(options.cwd), env: Some(options.env), stdio: vec![Stdio::Pipe; 3], windows_hide: true, ..SpawnOptions::default() };
        let child =
            spawn(&command, &args, launch).map_err(|error| omp_startup_error(format!("omp could not be started: {}", error.message()), "spawn", None))?;
        let kill_tree = options.kill_process_tree_fn.unwrap_or_else(|| Rc::new(|pid| kill_process_tree(pid, KillOptions::default())));
        let client = Self::new(child, kill_tree);
        if let Some(on_event) = options.on_event {
            let peer = Rc::downgrade(&client.0);
            client.on_event(move |event| {
                if let Some(peer) = peer.upgrade() {
                    on_event(event, &OmpRpcClient(peer));
                }
            });
        }
        let startup_timeout_ms = options.startup_timeout_ms.unwrap_or(DEFAULT_STARTUP_TIMEOUT_MS);
        match client.begin(startup_timeout_ms, options.signal.as_ref()).await {
            Ok(()) => Ok(client),
            Err(error) => {
                let _ = client.close().await;
                if error.is(OMP_PROTOCOL_VERSION_ERROR) || error.is(OMP_STARTUP_ERROR) {
                    return Err(error);
                }
                Err(omp_startup_error(error.message(), "protocol", None))
            }
        }
    }

    async fn begin(&self, startup_timeout_ms: u64, signal: Option<&AbortSignal>) -> Res {
        let startup_aborted = || omp_startup_error("omp startup aborted", "exit", None);
        let cancelled = async || match signal {
            Some(signal) => drop(signal.cancelled().await),
            None => std::future::pending().await,
        };
        let ready = tokio::select! {
            biased;
            ready = self.0.ready.promise() => ready?,
            () = cancelled() => return Err(startup_aborted()),
            () = tb_js::time::sleep(startup_timeout_ms) => {
                return Err(omp_startup_error(format!("omp did not emit ready frame within {startup_timeout_ms} ms"), "timeout", None));
            }
        };
        if signal.is_some_and(AbortSignal::is_aborted) {
            return Err(startup_aborted());
        }
        // Strict protocol version check — fails with OmpProtocolVersionError on unsupported versions!
        let negotiated = select_omp_protocol_version(&ready)?;
        self.0.decoder.borrow_mut().set_max_reassembled_bytes(negotiated.max_reassembled_frame_bytes);
        if negotiated.needs_negotiation {
            let answer = self.command(obj! { "type": "negotiate_protocol", "protocolVersion": 2 }, Some(startup_timeout_ms));
            tokio::select! {
                biased;
                answer = answer => drop(answer?),
                () = cancelled() => return Err(startup_aborted()),
            }
        }
        if signal.is_some_and(AbortSignal::is_aborted) {
            return Err(startup_aborted());
        }
        self.0.protocol_version.set(negotiated.target_version);
        Ok(())
    }

    listeners! {
        on_event => event,
        on_prompt_result => prompt_result,
        on_session_settled => settled,
        on_queue_update => queue,
        on_subagent_lifecycle => subagent_lifecycle,
        on_subagent_progress => subagent_progress,
        on_subagent_event => subagent_event,
        on_btw_record => btw_record,
        on_btw_delta => btw_delta,
        on_extension_ui => ui,
        on_commands_update => commands,
        on_host_tool_call => host_tool_call,
        on_host_tool_cancel => host_tool_cancel,
        on_goal_updated => goal_updated,
    }

    pub fn next_id(&self, prefix: &str) -> String {
        self.0.sequence.set(self.0.sequence.get() + 1);
        format!("{prefix}_{}", self.0.sequence.get())
    }

    fn stdin_closed(&self) -> bool {
        self.0.exit.borrow().is_some() || self.0.child.stdin().is_destroyed()
    }

    /// Writes a command now. `None` waits for its answer without a limit.
    pub fn command(&self, command: Value, timeout_ms: Option<u64>) -> Promise<OmpAnswer> {
        self.command_with_id(command, timeout_ms, None)
    }

    pub fn command_with_id(&self, command: Value, timeout_ms: Option<u64>, explicit_id: Option<String>) -> Promise<OmpAnswer> {
        let kind = command.str_prop("type").unwrap_or_default().to_owned();
        if self.stdin_closed() {
            return Promise::rejected(command_error(&kind, format!("omp process is closed ({kind})"), None));
        }
        let id = explicit_id.unwrap_or_else(|| self.next_id("omp"));
        let mut record = Map::new();
        record.insert("id".to_owned(), Value::from(id.as_str()));
        if let Value::Object(fields) = command {
            record.extend(fields);
        }
        let done = Deferred::new();
        let timer = timeout_ms.map(|ms| {
            let (inner, id) = (Rc::downgrade(&self.0), id.clone());
            set_timeout(ms, move || {
                let request = inner.upgrade().and_then(|inner| inner.pending.borrow_mut().shift_remove(&id));
                if let Some(request) = request {
                    let message = format!("omp did not answer {} within {ms} ms", request.command);
                    request.done.reject(command_error(&request.command, message, Some("timeout")));
                }
            })
        });
        let answer = done.promise();
        self.0.pending.borrow_mut().insert(id, Pending { command: kind, done, timer });
        self.write(&Value::Object(record));
        answer
    }

    /// A failed write ends the process; whoever waits learns it from that.
    fn write(&self, record: &Value) {
        drop(self.0.child.stdin().write(encode_omp_record(record)));
    }

    pub fn send_extension_ui_response(&self, response: &Value) {
        self.0.send(response);
    }

    pub fn send_host_tool_result(&self, result: &Value) {
        self.0.send(result);
    }

    /// The data of an answer, for commands that always have some.
    fn data(&self, command: Value, timeout_ms: Option<u64>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        let answer = self.command(command, timeout_ms);
        async move { Ok(answer.await?.data.unwrap_or_default()) }
    }

    fn done(&self, command: Value, timeout_ms: Option<u64>) -> impl Future<Output = Res> + 'static {
        let answer = self.command(command, timeout_ms);
        async move { answer.await.map(drop) }
    }

    /// `OmpSessionState`. An answer without a state fails here, where the
    /// original fails when it looks at it.
    pub fn get_state(&self, timeout_ms: Option<u64>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        let answer = self.command(obj! { "type": "get_state" }, Some(timeout_ms.unwrap_or(QUICK_COMMAND_TIMEOUT_MS)));
        async move {
            let state = answer.await?.data.filter(|state| !state.is_null());
            state.ok_or_else(|| JsError::type_error("Cannot read properties of undefined (reading 'sessionId')"))
        }
    }

    /// `{ models }`
    pub fn get_available_models(&self) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        self.data(obj! { "type": "get_available_models" }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    /// `{ commands }`
    pub fn get_available_commands(&self, timeout_ms: Option<u64>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        self.data(obj! { "type": "get_available_commands" }, Some(timeout_ms.unwrap_or(QUICK_COMMAND_TIMEOUT_MS)))
    }

    /// `{ cancelled, resumed, sessionId?, sessionFile? }`
    pub fn open_session(&self, session_dir: &str) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        self.data(obj! { "type": "open_session", "sessionDir": session_dir }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    /// `OmpModel`
    pub fn set_model(&self, provider: &str, model_id: &str, thinking_level: Option<&str>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        let level = thinking_level.filter(|level| !level.is_empty());
        self.data(obj! { "type": "set_model", "provider": provider, "modelId": model_id, "thinkingLevel" ?: level }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    pub fn set_thinking_level(&self, level: &str) -> impl Future<Output = Res> + 'static {
        self.done(obj! { "type": "set_thinking_level", "level": level }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    /// `{ enabled?, active? }`
    pub fn set_fast_mode(&self, enabled: bool, timeout_ms: Option<u64>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        self.data(obj! { "type": "set_fast_mode", "enabled": enabled }, Some(timeout_ms.unwrap_or(QUICK_COMMAND_TIMEOUT_MS)))
    }

    /// `{ enabled? }`
    pub fn set_slow_mode(&self, enabled: bool, timeout_ms: Option<u64>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        self.data(obj! { "type": "set_slow_mode", "enabled": enabled }, Some(timeout_ms.unwrap_or(QUICK_COMMAND_TIMEOUT_MS)))
    }

    /// The answer's data is `{ agentInvoked? }`. `streaming_behavior` is `steer` or `followUp`.
    pub fn prompt(&self, message: &str, images: Vec<Value>, streaming_behavior: Option<&str>, explicit_id: Option<String>) -> Promise<OmpAnswer> {
        let mut command = with_images("prompt", message, images);
        if let Some(behavior) = streaming_behavior {
            command.insert("streamingBehavior".to_owned(), Value::from(behavior));
        }
        self.command_with_id(Value::Object(command), None, explicit_id)
    }

    pub fn steer(&self, message: &str, images: Vec<Value>, timeout_ms: Option<u64>) -> impl Future<Output = Res> + 'static {
        self.done(Value::Object(with_images("steer", message, images)), Some(timeout_ms.unwrap_or(QUICK_COMMAND_TIMEOUT_MS)))
    }

    pub fn follow_up(&self, message: &str, images: Vec<Value>, timeout_ms: Option<u64>) -> impl Future<Output = Res> + 'static {
        self.done(Value::Object(with_images("follow_up", message, images)), Some(timeout_ms.unwrap_or(QUICK_COMMAND_TIMEOUT_MS)))
    }

    /// `{ record }`
    pub fn btw(&self, question: &str, record_id: Option<&str>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        let record_id = record_id.filter(|id| !id.is_empty());
        self.data(obj! { "type": "btw", "question": question, "recordId" ?: record_id }, None)
    }

    /// `{ cancelled }`
    pub fn btw_cancel(&self, record_id: Option<&str>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        let record_id = record_id.filter(|id| !id.is_empty());
        self.data(obj! { "type": "btw_cancel", "recordId" ?: record_id }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    pub fn abort(&self) -> impl Future<Output = Res> + 'static {
        self.done(obj! { "type": "abort" }, Some(10_000))
    }

    /// `{ steering?, followUp? }`
    pub fn abort_and_restore_queue(&self) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        self.data(obj! { "type": "abort_and_restore_queue" }, Some(10_000))
    }

    /// The answer's data is `{ agentInvoked? }`.
    pub fn abort_and_prompt(&self, message: &str, images: Vec<Value>) -> Promise<OmpAnswer> {
        self.command(Value::Object(with_images("abort_and_prompt", message, images)), None)
    }

    /// `level` is `off`, `progress` or `events`.
    pub fn set_subagent_subscription(&self, level: &str) -> impl Future<Output = Res> + 'static {
        self.done(obj! { "type": "set_subagent_subscription", "level": level }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    /// `{ cancelled }`
    pub fn cancel_subagent(&self, subagent_id: &str) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        self.data(obj! { "type": "cancel_subagent", "subagentId": subagent_id }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    pub fn steer_subagent(&self, subagent_id: &str, message: &str) -> impl Future<Output = Res> + 'static {
        self.done(obj! { "type": "steer_subagent", "subagentId": subagent_id, "message": message }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    /// `{ subagents? }`
    pub fn get_subagents(&self) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        self.data(obj! { "type": "get_subagents" }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    pub fn set_ask_dialog(&self, enabled: bool) -> impl Future<Output = Res> + 'static {
        self.done(obj! { "type": "set_ask_dialog", "enabled": enabled }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    /// `{ toolNames }`; `tools` are `OmpHostToolDefinition[]`.
    pub fn set_host_tools(&self, tools: Vec<Value>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        self.data(obj! { "type": "set_host_tools", "tools": tools }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    /// `{ entries, leafId }`
    pub fn get_entries(&self, since: Option<&str>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        let since = since.filter(|since| !since.is_empty());
        self.data(obj! { "type": "get_entries", "since" ?: since }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    /// `{ cancelled }`
    pub fn fork(&self, entry_id: Option<&str>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        let entry_id = entry_id.filter(|id| !id.is_empty());
        self.data(obj! { "type": "fork", "entryId" ?: entry_id }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    /// `{ cancelled, aborted?, editorText? }`
    pub fn navigate_tree(&self, entry_id: &str, summarize: Option<bool>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        self.data(obj! { "type": "navigate_tree", "entryId": entry_id, "summarize" ?: summarize }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    /// `{ cancelled }`
    pub fn switch_session(&self, session_path: &str) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        self.data(obj! { "type": "switch_session", "sessionPath": session_path }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    pub fn compact(&self, custom_instructions: Option<&str>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        let instructions = custom_instructions.filter(|text| !text.is_empty());
        self.data(obj! { "type": "compact", "customInstructions" ?: instructions }, None)
    }

    /// `{ goal, state? }`. `op` is `get`, `create`, `resume`, `pause` or `drop`.
    pub fn goal(&self, op: &str, objective: Option<&str>, token_budget: Option<u64>) -> impl Future<Output = Res<Rc<Value>>> + 'static {
        self.data(obj! { "type": "goal", "op": op, "objective" ?: objective, "token_budget" ?: token_budget }, Some(QUICK_COMMAND_TIMEOUT_MS))
    }

    pub fn terminate(&self) {
        self.0.terminate();
    }

    /// Closes stdin and waits for the process to end; one that does not is
    /// killed. This goes on even if nobody awaits the result.
    pub fn close(&self) -> Promise<OmpExit> {
        if let Some(exit) = self.0.exit.borrow().clone() {
            return Promise::resolved(exit);
        }
        self.0.closing.set(true);
        self.0.child.stdin().end();
        let inner = self.0.clone();
        let timer = set_timeout(1500, move || drop((inner.kill_tree)(inner.child.pid())));
        let exited = self.exited();
        Promise::start(async move {
            let exit = exited.await;
            drop(timer);
            exit
        })
    }
}

fn with_images(kind: &str, message: &str, images: Vec<Value>) -> Map<String, Value> {
    let mut command = Map::new();
    command.insert("type".to_owned(), Value::from(kind));
    command.insert("message".to_owned(), Value::from(message));
    if !images.is_empty() {
        command.insert("images".to_owned(), Value::Array(images));
    }
    command
}

impl Inner {
    fn alive(&self) -> bool {
        self.exit.borrow().is_none() && !self.closing.get()
    }

    fn send(&self, record: &Value) {
        if self.exit.borrow().is_none() && !self.child.stdin().is_destroyed() {
            drop(self.child.stdin().write(encode_omp_record(record)));
        }
    }

    fn terminate(&self) {
        self.closing.set(true);
        self.child.stdin().end();
        drop((self.kill_tree)(self.child.pid()));
    }

    fn take_pending(&self) -> IndexMap<String, Pending> {
        std::mem::take(&mut *self.pending.borrow_mut())
    }

    fn receive(&self, chunk: &[u8]) {
        let frames = self.decoder.borrow_mut().push(chunk);
        match frames {
            Ok(frames) => frames.into_iter().for_each(|frame| self.dispatch_frame(frame)),
            Err(error) => {
                *self.fatal_error.borrow_mut() = Some(error.clone());
                self.ready.reject(error.clone());
                for (_, request) in self.take_pending() {
                    request.done.reject(error.clone());
                }
                self.terminate();
            }
        }
    }

    fn finish(&self, Exit { code, signal }: Exit) {
        if self.exit.borrow().is_some() {
            return;
        }
        if self.fatal_error.borrow().is_none() {
            let rest = self.decoder.borrow_mut().end();
            match rest {
                Ok(frames) => frames.into_iter().for_each(|frame| self.dispatch_frame(frame)),
                Err(error) if !self.closing.get() => *self.fatal_error.borrow_mut() = Some(error),
                Err(_) => {}
            }
        }
        let fatal_error = self.fatal_error.borrow().clone();
        let exit = OmpExit {
            code,
            signal,
            expected: self.closing.get() && fatal_error.is_none(),
            stderr_tail: tail16(self.stderr_tail.borrow().text(), 1200).to_owned(),
            fatal_error: fatal_error.clone(),
        };
        *self.exit.borrow_mut() = Some(exit.clone());
        self.ready.reject(fatal_error.clone().unwrap_or_else(|| {
            let code = code.map_or_else(|| "null".to_owned(), |code| code.to_string());
            omp_startup_error(format!("omp exited before ready (code={code})"), "exit", Some(exit.clone()))
        }));
        for (_, request) in self.take_pending() {
            let message = format!("omp exited before answering {}", request.command);
            request.done.reject(fatal_error.clone().unwrap_or_else(|| command_error(&request.command, message, None)));
        }
        self.exited.resolve(exit);
        // No frame is dispatched any more, and listeners own what they serve.
        let all = &self.listeners;
        for set in [
            &all.event,
            &all.prompt_result,
            &all.settled,
            &all.queue,
            &all.subagent_lifecycle,
            &all.subagent_progress,
            &all.subagent_event,
            &all.btw_record,
            &all.btw_delta,
            &all.ui,
            &all.commands,
            &all.host_tool_call,
            &all.host_tool_cancel,
            &all.goal_updated,
        ] {
            set.clear();
        }
    }

    fn answer(&self, frame: Value) {
        let Some(id) = frame.str_prop("id").filter(|id| !id.is_empty()) else { return };
        let Some(request) = self.pending.borrow_mut().shift_remove(id) else { return };
        drop(request.timer);
        if frame.prop("success").is_some_and(ValueExt::truthy) {
            let id = id.to_owned();
            let Value::Object(mut fields) = frame else { return };
            request.done.resolve(OmpAnswer { id, data: fields.swap_remove("data").map(Rc::new) });
        } else {
            let command = frame.str_prop("command").unwrap_or("undefined");
            let message = frame.str_prop("error").filter(|message| !message.is_empty());
            let message = message.map_or_else(|| format!("omp {command} failed"), str::to_owned);
            request.done.reject(command_error(command, message, frame.str_prop("code")));
        }
    }

    fn dispatch_frame(&self, frame: Value) {
        if !self.alive() {
            return;
        }
        let all = &self.listeners;
        match frame.str_prop("type").unwrap_or_default() {
            "ready" => {
                self.ready.resolve(Rc::new(frame));
            }
            "response" => self.answer(frame),
            "prompt_result" => all.prompt_result.emit(&frame),
            "session_settled" => all.settled.emit(&frame),
            "queue_update" => all.queue.emit(&frame),
            "subagent_lifecycle" => all.subagent_lifecycle.emit(&frame),
            "subagent_progress" => all.subagent_progress.emit(&frame),
            "subagent_event" => all.subagent_event.emit(&frame),
            "btw_record" => all.btw_record.emit(&frame),
            "btw_delta" => all.btw_delta.emit(&frame),
            "extension_ui_request" => {
                // State and session setup may wait for an answer before a turn can own
                // the dialog. Settle it explicitly so startup can finish on this pipe.
                if all.ui.is_empty()
                    && let Some(id) = frame.str_prop("id").filter(|id| !id.is_empty())
                    && frame.str_prop("method").is_some_and(omp_extension_ui_needs_response)
                {
                    self.send(&obj! { "type": "extension_ui_response", "id": id, "cancelled": true });
                }
                all.ui.emit(&frame);
            }
            "available_commands_update" => all.commands.emit(&frame),
            "host_tool_call" => all.host_tool_call.emit(&frame),
            "host_tool_cancel" => all.host_tool_cancel.emit(&frame),
            kind => {
                if kind == "goal_updated" {
                    all.goal_updated.emit(&frame);
                }
                all.event.emit(&frame);
            }
        }
    }
}

pub struct OmpCatalog {
    /// `OmpModel[]`
    pub models: Vec<Value>,
    /// Provider and model id.
    pub current: Option<(String, String)>,
    /// `OmpSessionState`
    pub state: Rc<Value>,
}

#[derive(Clone, Default)]
pub struct OmpCatalogQuery {
    pub launch: OmpLaunchSpec,
    pub cwd: String,
    pub env: Env,
    pub spawn_fn: Option<SpawnFn>,
    pub timeout_ms: Option<u64>,
}

pub async fn query_omp_catalog(options: OmpCatalogQuery) -> Res<OmpCatalog> {
    let client = OmpRpcClient::start(OmpRpcClientOptions {
        launch: options.launch,
        cwd: options.cwd,
        env: options.env,
        mode: Some("rpc"),
        args: vec!["--no-session".to_owned(), "--no-ui".to_owned()],
        startup_timeout_ms: Some(options.timeout_ms.unwrap_or(15_000)),
        spawn_fn: options.spawn_fn,
        ..OmpRpcClientOptions::default()
    })
    .await?;
    let read = tokio::try_join!(client.get_available_models(), client.get_state(None));
    let _ = client.close().await;
    let (models, state) = read?;
    let model = state.prop("model");
    let part = |key: &str| Some(model?.str_prop(key).filter(|text| !text.is_empty())?.to_owned());
    let current = part("provider").zip(part("id"));
    Ok(OmpCatalog { models: models.arr_prop("models").cloned().unwrap_or_default(), current, state })
}
