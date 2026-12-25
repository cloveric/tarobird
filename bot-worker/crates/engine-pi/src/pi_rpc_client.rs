//! One `pi --mode rpc` process and the commands sent to it.
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use tb_engine_kit::env::{Env, Platform};
use tb_engine_kit::pi_executable::resolve_pi_launch_command;
use tb_engine_kit::{BoundedJsonlDecoder, ChildProcess, KillOptions, Signal, SpawnFn, SpawnOptions, TextTail, kill_process_tree, spawn_engine_fn};
use tb_js::abort::ListenerGuard;
use tb_js::json::{ValueExt, assign, to_text};
use tb_js::promise::{Chain, spawn_quiet};
use tb_js::time::{now_ms, sleep};
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value, json, obj, spawn};

use crate::pi_rpc_protocol::{
    PI_ERROR_TEXT_LIMIT, PI_MAX_FRAME_BYTES, PiErrorKind, PiExtensionUiRequest, PiExtensionUiResponse, PiFrame, PiProviderFailure, PiResponseFrame,
    PiSessionEvent, PiUiMethod, classify_pi_error, encode_pi_record, is_pi_placeholder_model, parse_pi_frame, pi_jsonl_decoder, sanitize_pi_error_text,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiLaunchSpec {
    pub command: String,
    pub args: Vec<String>,
}

pub type KillProcessTreeFn = Rc<dyn Fn(Option<u32>) -> Promise<()>>;
pub type OnExtensionUi = Rc<dyn Fn(&PiExtensionUiRequest, &PiRpcClient)>;
pub type OnPiEvent = Rc<dyn Fn(&PiSessionEvent, &PiRpcClient)>;

pub struct PiRpcClientOptions {
    pub launch: PiLaunchSpec,
    pub cwd: String,
    /// Final child environment. The client adds nothing to it.
    pub env: Env,
    /// CLI arguments placed after `--mode rpc`.
    pub args: Vec<String>,
    /// Deadline for the first successful `get_state`.
    pub startup_timeout_ms: Option<u64>,
    /// Aborting ends startup and stops the process.
    pub signal: Option<AbortSignal>,
    /// Attached before the first command, so dialogs an extension opens while Pi starts are seen too.
    pub on_extension_ui: Option<OnExtensionUi>,
    pub on_event: Option<OnPiEvent>,
    /// Called as soon as the process exists, before it has answered anything. A
    /// caller that must wait for the process to be gone needs the handle even
    /// when startup then fails or is cancelled, in which case `start` fails.
    pub on_spawned: Option<Box<dyn FnOnce(&PiRpcClient)>>,
    pub spawn_fn: Option<SpawnFn>,
    pub kill_process_tree_fn: Option<KillProcessTreeFn>,
}

impl PiRpcClientOptions {
    pub fn new(launch: PiLaunchSpec, cwd: impl Into<String>, env: Env) -> Self {
        Self {
            launch,
            cwd: cwd.into(),
            env,
            args: Vec::new(),
            startup_timeout_ms: None,
            signal: None,
            on_extension_ui: None,
            on_event: None,
            on_spawned: None,
            spawn_fn: None,
            kill_process_tree_fn: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiExit {
    pub code: Option<i64>,
    pub signal: Option<Signal>,
    /// True when this client asked the process to stop.
    pub expected: bool,
    /// Sanitized tail of stderr; diagnostics only, never protocol data.
    pub stderr_tail: String,
}

pub const PI_STARTUP: &str = "PiStartupError";
pub const PI_RPC_COMMAND: &str = "PiRpcCommandError";
pub const PI_RPC_CLOSED: &str = "PiRpcClosedError";
pub const PI_RPC_TIMEOUT: &str = "PiRpcTimeoutError";

/// The process never became a usable RPC peer. `reason` is spawn, exit, timeout
/// or protocol; the exit is kept (see [`pi_exit_of`]) when it had already ended.
pub fn pi_startup_error(message: impl Into<String>, reason: &'static str, exit: Option<PiExit>) -> JsError {
    JsError::class(&[PI_STARTUP], message).with("reason", reason).with_data(exit)
}

/// Pi answered `success: false`. The message is sanitized; `kind` classifies the
/// native text. `provider` is set only for a model request that Pi reported as
/// failed (`stopReason: "error"`); the Host words its reply from it.
pub fn pi_rpc_command_error(command: &str, message: impl Into<String>, kind: PiErrorKind, provider: Option<&PiProviderFailure>) -> JsError {
    let error = JsError::class(&[PI_RPC_COMMAND], message).with("command", command).with("kind", kind);
    match provider {
        Some(provider) => error.with("provider", provider.to_value()),
        None => error,
    }
}

/// The process ended (or was never writable) before the command was answered.
pub fn pi_rpc_closed_error(command: &str, exit: Option<PiExit>) -> JsError {
    JsError::class(&[PI_RPC_CLOSED], format!("Pi exited before answering {command}")).with("command", command).with_data(exit)
}

/// No answer in time. The command may still take effect; the outcome is unknown.
pub fn pi_rpc_timeout_error(command: &str, timeout_ms: u64) -> JsError {
    JsError::class(&[PI_RPC_TIMEOUT], format!("Pi did not answer {command} within {timeout_ms} ms")).with("command", command).with("timeoutMs", timeout_ms)
}

/// The exit kept in a `PiStartupError` or `PiRpcClosedError`.
pub fn pi_exit_of(error: &JsError) -> Option<&PiExit> {
    error.data::<Option<PiExit>>()?.as_ref()
}

const STDERR_TAIL_CHARS: usize = 8 * 1024;
/// After Pi has exited: how long both output pipes must stay quiet before the client stops waiting for them to close.
const EXIT_STDIO_GRACE_MS: i64 = 1_000;
/// After Pi has exited: the longest the client keeps reading, however much another holder of the pipes still writes.
const EXIT_STDIO_LIMIT_MS: i64 = 3_000;
const DEFAULT_STARTUP_TIMEOUT_MS: u64 = 30_000;
const QUICK_COMMAND_TIMEOUT_MS: u64 = 30_000;
/// These run extension code, a shell command, a model call or a human dialog, so they have no default deadline.
const UNBOUNDED_COMMANDS: [&str; 11] =
    ["prompt", "steer", "follow_up", "abort", "compact", "bash", "new_session", "switch_session", "fork", "clone", "export_html"];

struct Pending {
    id: String,
    command: String,
    done: Deferred<Rc<Value>>,
    _abort: Option<ListenerGuard>,
    _timer: Option<Timer>,
}

type Listeners<F> = RefCell<Vec<(u64, Rc<F>)>>;

struct Inner {
    child: ChildProcess,
    kill_tree: KillProcessTreeFn,
    pending: RefCell<Vec<Pending>>,
    next_listener: Cell<u64>,
    event_listeners: Listeners<dyn Fn(&PiSessionEvent)>,
    ui_listeners: Listeners<dyn Fn(&PiExtensionUiRequest)>,
    response_listeners: Listeners<dyn Fn(&str, &Value)>,
    decoder: RefCell<BoundedJsonlDecoder>,
    stderr_tail: RefCell<TextTail>,
    sequence: Cell<u64>,
    closing: Cell<bool>,
    exit: OnceCell<PiExit>,
    exited: Deferred<PiExit>,
    write_chain: Chain,
    frames: Cell<u64>,
    close_promise: OnceCell<Promise<PiExit>>,
    spawn_error: OnceCell<JsError>,
    /// After the exit: ends the wait for quiet pipes.
    quiet: RefCell<Option<Timer>>,
}

#[derive(Clone)]
pub struct PiRpcClient(Rc<Inner>);

/// `signal` ends the wait for the answer; `timeout_ms` replaces the default of the command.
#[derive(Clone, Default)]
pub struct PiRequestOptions {
    pub signal: Option<AbortSignal>,
    pub timeout_ms: Option<u64>,
}

impl PiRequestOptions {
    pub fn timeout(timeout_ms: u64) -> Self {
        Self { timeout_ms: Some(timeout_ms), ..Self::default() }
    }

    pub fn signal(signal: Option<&AbortSignal>) -> Self {
        Self { signal: signal.cloned(), ..Self::default() }
    }
}

/// Removes the listener it was returned for.
pub struct Unsubscribe(Box<dyn FnOnce()>);

impl Unsubscribe {
    pub(crate) fn new(off: impl FnOnce() + 'static) -> Self {
        Self(Box::new(off))
    }

    pub fn off(self) {
        (self.0)();
    }
}

fn copies<F: ?Sized>(listeners: &Listeners<F>) -> Vec<Rc<F>> {
    listeners.borrow().iter().map(|(_, listener)| listener.clone()).collect()
}

impl PiRpcClient {
    fn new(child: ChildProcess, kill_tree: KillProcessTreeFn) -> Self {
        let client = Self(Rc::new(Inner {
            child: child.clone(),
            kill_tree,
            pending: RefCell::default(),
            next_listener: Cell::new(0),
            event_listeners: RefCell::default(),
            ui_listeners: RefCell::default(),
            response_listeners: RefCell::default(),
            decoder: RefCell::new(pi_jsonl_decoder(PI_MAX_FRAME_BYTES)),
            stderr_tail: RefCell::new(TextTail::new(STDERR_TAIL_CHARS)),
            sequence: Cell::new(0),
            closing: Cell::new(false),
            exit: OnceCell::new(),
            exited: Deferred::new(),
            write_chain: Chain::new(),
            frames: Cell::new(0),
            close_promise: OnceCell::new(),
            spawn_error: OnceCell::new(),
            quiet: RefCell::default(),
        }));
        // `close` fires after stdio drained; `error` covers a failed spawn, where `close` may never come.
        let peer = client.clone();
        child.on_close(move |exit| peer.finish(exit.code, exit.signal));
        let peer = client.clone();
        child.on_error(move |error| {
            let _ = peer.0.spawn_error.set(error.clone());
            peer.finish(None, None);
        });
        // `close` also waits for every other process that holds these pipes. A process that inherited Pi's
        // stdout or stderr and outlives it (an extension's own helper, a launcher chain) would leave this
        // client "alive" with no peer: requests never answered, the session unusable until that process
        // ends. So once Pi has exited, wait only until both pipes have fallen quiet (output still arriving
        // is still read), and never longer than a fixed limit however much such a process writes; then
        // close our ends. Closing stdin is also Pi's own signal to shut down, should a Pi somehow remain
        // behind them.
        let peer = client.clone();
        child.on_exit(move |exit| {
            let deadline = now_ms() + EXIT_STDIO_LIMIT_MS;
            for output in [peer.0.child.stdout(), peer.0.child.stderr()] {
                let peer = peer.clone();
                output.on_data(move |_| peer.wait_for_quiet(deadline, exit.code, exit.signal));
            }
            peer.wait_for_quiet(deadline, exit.code, exit.signal);
        });
        let peer = client.clone();
        child.stdout().on_data(move |chunk| {
            let lines = peer.0.decoder.borrow_mut().push(chunk);
            match lines {
                Ok(lines) => lines.iter().for_each(|line| peer.receive(line)),
                Err(_) => peer.terminate(),
            }
        });
        let peer = client.clone();
        child.stderr().on_data(move |chunk| peer.0.stderr_tail.borrow_mut().push(chunk));
        client
    }

    fn wait_for_quiet(&self, deadline: i64, code: Option<i64>, signal: Option<Signal>) {
        if self.0.exit.get().is_some() {
            return;
        }
        *self.0.quiet.borrow_mut() = None;
        let remaining = deadline - now_ms();
        if remaining <= 0 {
            self.end_after_exit(code, signal);
            return;
        }
        let peer = self.clone();
        let timer = set_timeout(EXIT_STDIO_GRACE_MS.min(remaining) as u64, move || {
            // A stalled event loop runs this timer before it delivers output that was already waiting
            // in the pipe. One more turn lets that output arrive, and re-arm, first.
            let last = peer.clone();
            let settle = set_timeout(1, move || last.end_after_exit(code, signal));
            *peer.0.quiet.borrow_mut() = Some(settle);
        });
        *self.0.quiet.borrow_mut() = Some(timer);
    }

    fn end_after_exit(&self, code: Option<i64>, signal: Option<Signal>) {
        if self.0.exit.get().is_some() {
            return;
        }
        self.0.child.stdin().destroy();
        self.finish(code, signal);
        self.0.child.stdout().destroy();
        self.0.child.stderr().destroy();
    }

    fn finish(&self, code: Option<i64>, signal: Option<Signal>) {
        let inner = &self.0;
        if inner.exit.get().is_some() {
            return;
        }
        *inner.quiet.borrow_mut() = None;
        // An oversized trailing record is dropped.
        let rest = inner.decoder.borrow_mut().end().unwrap_or_default();
        rest.iter().for_each(|line| self.receive(line));
        let exit = PiExit { code, signal, expected: inner.closing.get(), stderr_tail: self.stderr_text() };
        if inner.exit.set(exit.clone()).is_err() {
            return;
        }
        // No record follows, and the listeners hold on to their owner.
        let listeners = (inner.event_listeners.take(), inner.ui_listeners.take(), inner.response_listeners.take());
        let pending = inner.pending.take();
        for Pending { command, done, .. } in pending {
            done.reject(pi_rpc_closed_error(&command, Some(exit.clone())));
        }
        inner.exited.resolve(exit);
        drop(listeners);
    }

    fn stderr_text(&self) -> String {
        sanitize_pi_error_text(self.0.stderr_tail.borrow().text(), 1200)
    }

    /// Spawn Pi in RPC mode and wait until it answers `get_state`. Once begun,
    /// this must run to its end: a caller that stops waiting aborts `signal`.
    pub async fn start(options: PiRpcClientOptions) -> Res<PiRpcClient> {
        tb_js::abort::check(options.signal.as_ref())?;
        // An injected spawn function receives the command as given; the real launch runs only a resolved file.
        let command = match &options.spawn_fn {
            Some(_) => Some(options.launch.command.clone()),
            None => resolve_pi_launch_command(&options.launch.command, &options.env, Platform::current()),
        };
        let Some(command) = command else { return Err(pi_startup_error("Pi executable was not found", "spawn", None)) };
        let mut args = options.launch.args.clone();
        args.extend(["--mode", "rpc"].map(str::to_owned));
        args.extend(options.args);
        let spawn_fn = options.spawn_fn.unwrap_or_else(spawn_engine_fn);
        let spawn_options = SpawnOptions { cwd: Some(options.cwd), env: Some(options.env), windows_hide: true, ..SpawnOptions::default() };
        let child = spawn_fn(&command, &args, spawn_options)
            .map_err(|error| pi_startup_error(format!("Pi could not be started: {}", error.message()), "spawn", None))?;
        let kill_tree = options.kill_process_tree_fn.unwrap_or_else(|| Rc::new(|pid| kill_process_tree(pid, KillOptions::default())));
        let client = Self::new(child, kill_tree);
        if let Some(on_spawned) = options.on_spawned {
            on_spawned(&client);
        }
        if let Some(on_extension_ui) = options.on_extension_ui {
            let peer = Rc::downgrade(&client.0);
            client.on_extension_ui(move |request| {
                if let Some(peer) = peer.upgrade() {
                    on_extension_ui(request, &PiRpcClient(peer));
                }
            });
        }
        if let Some(on_event) = options.on_event {
            let peer = Rc::downgrade(&client.0);
            client.on_event(move |event| {
                if let Some(peer) = peer.upgrade() {
                    on_event(event, &PiRpcClient(peer));
                }
            });
        }
        let timeout_ms = options.startup_timeout_ms.unwrap_or(DEFAULT_STARTUP_TIMEOUT_MS);
        let ready = client.request(json!({ "type": "get_state" }), PiRequestOptions { signal: options.signal.clone(), timeout_ms: Some(timeout_ms) });
        let Err(error) = ready.await else { return Ok(client) };
        let exit = client.0.exit.get().cloned();
        client.terminate();
        tb_js::abort::check(options.signal.as_ref())?;
        if error.is(PI_RPC_TIMEOUT) {
            return Err(pi_startup_error(format!("Pi did not become ready within {timeout_ms} ms"), "timeout", None));
        }
        if let Some(failure) = client.0.spawn_error.get() {
            let message = match failure.code() {
                Some("ENOENT") => "Pi executable was not found".to_owned(),
                Some(code) if !code.is_empty() => format!("Pi could not be started ({code})"),
                _ => "Pi could not be started".to_owned(),
            };
            return Err(pi_startup_error(message, "spawn", None));
        }
        if error.is(PI_RPC_CLOSED) {
            // Exit 0 with no record happens when Pi asks a question on the terminal and reads our first command as the answer.
            let code = exit.as_ref().and_then(|exit| exit.code).map_or("none".to_owned(), |code| code.to_string());
            let signal = exit.as_ref().and_then(|exit| exit.signal).map(|signal| format!(", {}", signal.name())).unwrap_or_default();
            let detail =
                exit.as_ref().map(|exit| exit.stderr_tail.as_str()).filter(|tail| !tail.is_empty()).map(|tail| format!(": {tail}")).unwrap_or_default();
            return Err(pi_startup_error(format!("Pi exited during startup (code {code}{signal}){detail}"), "exit", exit));
        }
        Err(pi_startup_error(format!("Pi startup failed: {}", error.message()), "protocol", exit))
    }

    pub fn pid(&self) -> Option<u32> {
        self.0.child.pid()
    }

    pub fn is_alive(&self) -> bool {
        self.0.exit.get().is_none()
    }

    pub fn exited(&self) -> Promise<PiExit> {
        self.0.exited.promise()
    }

    /// Number of valid records received so far.
    pub fn received_frames(&self) -> u64 {
        self.0.frames.get()
    }

    pub fn same(&self, other: &PiRpcClient) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    fn take_pending(&self, id: &str) -> Option<Pending> {
        let mut pending = self.0.pending.borrow_mut();
        let index = pending.iter().position(|request| request.id == id)?;
        Some(pending.remove(index))
    }

    /// Sends `{ type, … }`; the promise settles with the reply's data (`Null`
    /// when there is none).
    pub fn request(&self, command: Value, options: PiRequestOptions) -> Promise<Rc<Value>> {
        let kind = command.str_prop("type").unwrap_or_default().to_owned();
        if self.0.exit.get().is_some() || self.0.closing.get() {
            return Promise::rejected(pi_rpc_closed_error(&kind, self.0.exit.get().cloned()));
        }
        if let Err(reason) = tb_js::abort::check(options.signal.as_ref()) {
            return Promise::rejected(reason);
        }
        let timeout_ms = options.timeout_ms.or((!UNBOUNDED_COMMANDS.contains(&kind.as_str())).then_some(QUICK_COMMAND_TIMEOUT_MS));
        self.0.sequence.set(self.0.sequence.get() + 1);
        let id = format!("tb-{}", self.0.sequence.get());
        let done = Deferred::new();
        let abort = options.signal.map(|signal| {
            let (peer, id) = (self.clone(), id.clone());
            signal.on_abort(move |reason| {
                if let Some(request) = peer.take_pending(&id) {
                    request.done.reject(reason.clone());
                }
            })
        });
        let timer = timeout_ms.map(|timeout_ms| {
            let (peer, id) = (self.clone(), id.clone());
            set_timeout(timeout_ms, move || {
                if let Some(request) = peer.take_pending(&id) {
                    request.done.reject(pi_rpc_timeout_error(&request.command, timeout_ms));
                }
            })
        });
        self.0.pending.borrow_mut().push(Pending { id: id.clone(), command: kind, done: done.clone(), _abort: abort, _timer: timer });
        let mut record = obj! { "id": id.as_str() };
        if let (Some(record), Some(command)) = (record.as_object_mut(), command.as_object()) {
            assign(record, command);
        }
        // Backpressure can keep this command in our queue after its caller has
        // cancelled or timed out. Only a command actually written to stdin may
        // still take effect; never send an abandoned queued operation later.
        let written = self.write(&record, Some(id.clone()));
        let peer = self.clone();
        spawn(async move {
            if written.await.is_err()
                && let Some(request) = peer.take_pending(&id)
            {
                request.done.reject(pi_rpc_closed_error(&request.command, peer.0.exit.get().cloned()));
            }
        });
        done.promise()
    }

    fn listen<F: ?Sized + 'static>(&self, listener: Rc<F>, list: fn(&Inner) -> &Listeners<F>) -> Unsubscribe {
        let id = self.0.next_listener.get();
        self.0.next_listener.set(id + 1);
        list(&self.0).borrow_mut().push((id, listener));
        let client = Rc::downgrade(&self.0);
        Unsubscribe(Box::new(move || {
            if let Some(inner) = client.upgrade() {
                list(&inner).borrow_mut().retain(|(known, _)| *known != id);
            }
        }))
    }

    pub fn on_event(&self, listener: impl Fn(&PiSessionEvent) + 'static) -> Unsubscribe {
        self.listen(Rc::new(listener) as Rc<dyn Fn(&PiSessionEvent)>, |inner| &inner.event_listeners)
    }

    /// Successful replies, delivered synchronously and in stream order with events. An awaited reply
    /// resumes only after every later record of the same stdout chunk has been handled, so state read
    /// from it there can be older than an event that followed it.
    pub fn on_response(&self, listener: impl Fn(&str, &Value) + 'static) -> Unsubscribe {
        self.listen(Rc::new(listener) as Rc<dyn Fn(&str, &Value)>, |inner| &inner.response_listeners)
    }

    /// Dialog requests block the extension until answered; a caller that listens must answer or cancel each one.
    pub fn on_extension_ui(&self, listener: impl Fn(&PiExtensionUiRequest) + 'static) -> Unsubscribe {
        self.listen(Rc::new(listener) as Rc<dyn Fn(&PiExtensionUiRequest)>, |inner| &inner.ui_listeners)
    }

    pub fn respond_extension_ui(&self, response: &PiExtensionUiResponse) {
        if self.0.exit.get().is_none() && !self.0.closing.get() {
            self.write(&response.to_value(), None);
        }
    }

    /// Orderly stop: stdin EOF (Pi's own shutdown), then the process tree while its root still names
    /// it, then SIGKILL on this child's own handle. Idempotent. The default grace is 5 seconds.
    ///
    /// The tree comes before any signal to the root. On Windows `kill()` is TerminateProcess of the
    /// root alone, Pi's SIGTERM handler never runs, and `taskkill /T` cannot find the children of a
    /// root that has gone; the official managed launcher makes that root cmd.exe, above
    /// pi-launcher.js and Pi. On POSIX the tree killer still sends SIGTERM first.
    pub fn close(&self, grace_ms: Option<u64>) -> Promise<PiExit> {
        if let Some(closing) = self.0.close_promise.get() {
            return closing.clone();
        }
        self.0.closing.set(true);
        let grace_ms = grace_ms.unwrap_or(5_000);
        let client = self.clone();
        let closing = Promise::start(async move {
            let inner = &client.0;
            // Records already queued (a dialog cancel, a last command) are written before stdin ends.
            tokio::select! {
                biased;
                () = inner.write_chain.idle() => {}
                () = sleep(grace_ms.min(1_000)) => {}
            }
            inner.child.stdin().end();
            if let Some(exit) = client.exited_within(grace_ms).await {
                return Ok(exit);
            }
            let _ = (inner.kill_tree)(inner.child.pid()).await;
            if let Some(exit) = client.exited_within(2_000).await {
                return Ok(exit);
            }
            // The tree killer signals only what it can enumerate (no pgrep/ps, a failed taskkill). This
            // handle names our own child, so it cannot reach a reused PID.
            inner.child.kill(Signal::SIGKILL);
            if let Some(exit) = client.exited_within(5_000).await {
                return Ok(exit);
            }
            Ok(PiExit { code: None, signal: None, expected: true, stderr_tail: client.stderr_text() })
        });
        self.0.close_promise.get_or_init(|| closing).clone()
    }

    /// Immediate stop for unusable peers; no orderly shutdown is attempted.
    pub fn terminate(&self) {
        self.0.closing.set(true);
        if self.0.exit.get().is_some() {
            return;
        }
        self.0.child.stdin().destroy();
        spawn_quiet((self.0.kill_tree)(self.0.child.pid()));
    }

    async fn exited_within(&self, ms: u64) -> Option<PiExit> {
        tokio::select! {
            biased;
            exit = self.exited() => exit.ok(),
            () = sleep(ms) => None,
        }
    }

    /// `only_while`: a request that is not sent when it is no longer pending.
    fn write(&self, record: &Value, only_while: Option<String>) -> Promise<()> {
        let line = encode_pi_record(record);
        let client = self.clone();
        self.0.write_chain.push(async move {
            // As a promise callback in the original: after the caller's own step.
            tb_js::next_turn().await;
            let inner = &client.0;
            if only_while.is_some_and(|id| inner.pending.borrow().iter().all(|request| request.id != id)) {
                return Ok(());
            }
            let stdin = inner.child.stdin();
            if stdin.is_destroyed() || !stdin.is_writable() || inner.exit.get().is_some() {
                return Err(JsError::new("Pi stdin is closed"));
            }
            // Honor backpressure: a large prompt (inline images) must not be interleaved or dropped.
            stdin.write(line).await
        })
    }

    fn receive(&self, line: &str) {
        let frame = parse_pi_frame(line);
        if matches!(frame, PiFrame::Invalid(_)) {
            return;
        }
        self.0.frames.set(self.0.frames.get() + 1);
        match frame {
            PiFrame::Response(response) => self.settle(response),
            PiFrame::ExtensionUi(request) => copies(&self.0.ui_listeners).iter().for_each(|listener| listener(&request)),
            PiFrame::Event(event) => copies(&self.0.event_listeners).iter().for_each(|listener| listener(&event)),
            PiFrame::Invalid(_) => {}
        }
    }

    fn settle(&self, response: PiResponseFrame) {
        // Parse errors carry no id; the affected request ends by its own deadline.
        let Some(request) = response.id.as_deref().filter(|id| !id.is_empty()).and_then(|id| self.take_pending(id)) else { return };
        let Pending { command, done, .. } = request;
        if response.success {
            copies(&self.0.response_listeners).iter().for_each(|listener| listener(&command, &response.data));
            done.resolve(Rc::new(response.data));
            return;
        }
        let raw = response.error.as_deref().unwrap_or("Pi rejected the command");
        let message =
            Some(sanitize_pi_error_text(raw, PI_ERROR_TEXT_LIMIT)).filter(|text| !text.is_empty()).unwrap_or_else(|| "Pi rejected the command".to_owned());
        done.reject(pi_rpc_command_error(&command, message, classify_pi_error(raw), None));
    }
}

/// A dialog waits for an answer.
pub fn is_pi_dialog(request: &PiExtensionUiRequest) -> bool {
    matches!(request.method, PiUiMethod::Select { .. } | PiUiMethod::Confirm { .. } | PiUiMethod::Input { .. } | PiUiMethod::Editor { .. })
}

/// The native default selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiCatalogCurrent {
    pub provider: String,
    pub model_id: String,
    pub thinking_level: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiCatalogSnapshot {
    /// `get_available_models` as returned: only models whose provider has usable credentials.
    pub models: Vec<Value>,
    /// Absent when no model is usable.
    pub current: Option<PiCatalogCurrent>,
}

pub struct PiCatalogQuery {
    pub launch: PiLaunchSpec,
    pub cwd: String,
    pub env: Env,
    pub extra_args: Vec<String>,
    pub signal: Option<AbortSignal>,
    /// 4 seconds by default.
    pub timeout_ms: Option<u64>,
    pub spawn_fn: Option<SpawnFn>,
    pub kill_process_tree_fn: Option<KillProcessTreeFn>,
}

impl PiCatalogQuery {
    pub fn new(launch: PiLaunchSpec, cwd: impl Into<String>, env: Env) -> Self {
        Self { launch, cwd: cwd.into(), env, extra_args: Vec::new(), signal: None, timeout_ms: None, spawn_fn: None, kill_process_tree_fn: None }
    }
}

/// Read the native model catalog with a short-lived `--no-session` process.
/// It never switches models or writes a session. `timeout_ms` bounds the whole
/// call, including process startup: about two seconds, several times that when
/// the computer is busy or every engine starts at once. Extension dialogs are
/// cancelled: a catalog read cannot consent to anything. Once begun, this must
/// run to its end: a caller that stops waiting aborts `signal`.
pub async fn query_pi_catalog(input: PiCatalogQuery) -> Res<PiCatalogSnapshot> {
    let timeout_ms = input.timeout_ms.unwrap_or(15_000);
    let deadline = now_ms() + timeout_ms as i64;
    let remaining = move || (deadline - now_ms()).max(1) as u64;
    tb_js::abort::check(input.signal.as_ref())?;
    let mut args = vec!["--no-session".to_owned()];
    args.extend(input.extra_args);
    let client = PiRpcClient::start(PiRpcClientOptions {
        args,
        startup_timeout_ms: Some(timeout_ms),
        spawn_fn: input.spawn_fn,
        kill_process_tree_fn: input.kill_process_tree_fn,
        signal: input.signal.clone(),
        // From the first record on: an extension may open a dialog while Pi is still starting.
        on_extension_ui: Some(Rc::new(|request, peer| {
            if is_pi_dialog(request) {
                peer.respond_extension_ui(&PiExtensionUiResponse::cancelled(&request.id));
            }
        })),
        ..PiRpcClientOptions::new(input.launch, input.cwd, input.env)
    })
    .await?;
    let ask = |command: &str| client.request(obj! { "type": command }, PiRequestOptions { signal: input.signal.clone(), timeout_ms: Some(remaining()) });
    let replies = futures_util::future::try_join(ask("get_available_models"), ask("get_state")).await;
    // Do not hold the caller for an orderly exit; the escalation continues in the background.
    spawn_quiet(client.close(Some(300)));
    let (models, state) = replies?;
    let model = state.prop("model");
    let current = model.filter(|model| !is_pi_placeholder_model(Some(model))).map(|model| PiCatalogCurrent {
        provider: model.str_prop("provider").unwrap_or_default().to_owned(),
        model_id: model.str_prop("id").unwrap_or_default().to_owned(),
        thinking_level: to_text(state.prop("thinkingLevel")).into_owned(),
    });
    Ok(PiCatalogSnapshot { models: models.arr_prop("models").cloned().unwrap_or_default(), current })
}
