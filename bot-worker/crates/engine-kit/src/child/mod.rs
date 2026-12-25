//! Child processes with the events of `node:child_process`.
//!
//! Adapters start engines with [`crate::engine_process::spawn_engine`] (which
//! also knows Windows launchers) and end them with
//! [`crate::process_tree::kill_process_tree`]; this module is what both build
//! on. An adapter reads like the original:
//!
//! ```no_run
//! use std::{cell::RefCell, rc::Rc};
//! use tb_engine_kit::{BoundedJsonlDecoder, Env, SpawnOptions, TextTail, kill_process_tree, spawn_engine};
//! use tb_js::{JsError, Res};
//!
//! async fn ask(prompt: &str) -> Res {
//!     let options = SpawnOptions { cwd: Some("/work".into()), env: Some(Env::current()), ..SpawnOptions::default() };
//!     let child = spawn_engine("engine", &["--stdio"], options)?;
//!     let lines = RefCell::new(BoundedJsonlDecoder::new(1 << 20, || JsError::new("Engine line is too long")));
//!     let output = child.stdout().clone();
//!     child.stdout().on_data(move |chunk| match lines.borrow_mut().push(chunk) {
//!         Ok(records) => records.iter().for_each(|line| drop(line.len())),
//!         Err(error) => output.destroy_with(error),
//!     });
//!     let errors = Rc::new(RefCell::new(TextTail::new(8192)));
//!     let tail = errors.clone();
//!     child.stderr().on_data(move |chunk| tail.borrow_mut().push(chunk));
//!     child.on_exit(|exit| tb_js::warn!("engine ended: {:?} {:?}", exit.code, exit.signal));
//!     // Order is kept without awaiting; await only to learn about a failure.
//!     child.stdin().write(format!("{prompt}\n")).await?;
//!     child.stdin().end();
//!     // Any number of waiters: `exited` rejects if the program never started.
//!     let exit = child.exited().await?;
//!     kill_process_tree(child.pid(), Default::default()).await;
//!     if exit.code == Some(0) { Ok(()) } else { Err(JsError::new(errors.borrow().text())) }
//! }
//! ```
//!
//! What to know:
//!
//! - Nothing here kills a process when a handle is dropped. A process ends when
//!   it exits, when something kills it, or on Windows with the worker itself.
//! - A program that cannot be found is not an `Err` of `spawn`: as in Node the
//!   child reports `on_error` and then `on_close` with code −2, and `exited()`
//!   rejects. `Err` means the arguments were unusable or the system refused.
//! - `on_exit` can come before the last output; `on_close` comes after all
//!   output was delivered. A grandchild that keeps stdout open delays `close`.
//! - After `exit` unread streams are resumed and stdin is destroyed.
//! - Listeners run on the event loop, never inside the call that caused them,
//!   and are dropped after `close`, so a listener may own the adapter's `Rc`.
//! - A listener must not keep a `RefCell` borrowed while it calls out.
use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

use tb_js::abort::ListenerGuard;
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value};

use crate::env::Env;

#[cfg(any(windows, test))]
mod command_line;
mod exec_file;
pub mod fake;
mod listeners;
mod pipe;
mod signal;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(any(windows, test))]
mod windows_program;

pub use exec_file::{ExecFn, ExecHandle, ExecOptions, ExecOutput, exec, exec_file, exec_fn};
pub use listeners::{Listener, ListenerScope};
pub use pipe::Pipe;
pub(crate) use pipe::{defer, later};
pub use signal::{Signal, kill_pid};

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

/// One entry of `stdio`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stdio {
    Ignore,
    Pipe,
    Inherit,
}

/// `SpawnOptions`. The default is Node's: current directory and environment,
/// three pipes, same process group, windows shown only if the program opens one.
#[derive(Clone)]
pub struct SpawnOptions {
    pub cwd: Option<String>,
    /// The complete environment; `None` passes on this process's own.
    pub env: Option<Env>,
    /// Index is the descriptor number in the child; 3 and up are extra pipes,
    /// open in both directions.
    pub stdio: Vec<Stdio>,
    /// Own session and process group on Unix, no job object on Windows.
    pub detached: bool,
    pub windows_hide: bool,
    /// `windowsVerbatimArguments`: the arguments already are a command line.
    pub windows_verbatim: bool,
    /// Sends `kill_signal` when the process still runs after this time.
    pub timeout_ms: Option<u64>,
    pub kill_signal: Signal,
    /// Sends `kill_signal` on abort and reports an `AbortError` to `on_error`.
    pub signal: Option<AbortSignal>,
}

impl Default for SpawnOptions {
    fn default() -> Self {
        Self {
            cwd: None,
            env: None,
            stdio: vec![Stdio::Pipe; 3],
            detached: false,
            windows_hide: false,
            windows_verbatim: false,
            timeout_ms: None,
            kill_signal: Signal::SIGTERM,
            signal: None,
        }
    }
}

/// The two arguments of `exit` and `close`: one of them is set. A program that
/// could not be started closes with a negative error number as its code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    pub code: Option<i64>,
    pub signal: Option<Signal>,
}

/// How a started process is signalled. `Ok(false)`: it is already gone.
trait Control {
    fn kill(&self, signal: Signal) -> Res<bool>;
}

struct Started {
    pid: u32,
    control: Rc<dyn Control>,
    stdio: Vec<Option<Pipe>>,
}

/// Why a start failed: the system error name and number.
struct StartError {
    code: String,
    errno: i64,
}

struct Inner {
    file: String,
    pid: Cell<Option<u32>>,
    stdio: Vec<Option<Pipe>>,
    missing: Pipe,
    control: RefCell<Option<Rc<dyn Control>>>,
    killed: Cell<bool>,
    exit: Cell<Option<Exit>>,
    /// `_closesNeeded - _closesGot`
    closes: Cell<usize>,

    spawned: Deferred<()>,
    exited: Deferred<Exit>,
    closed: Deferred<Exit>,
    abort: RefCell<Option<ListenerGuard>>,
    deepseek_desktop: Cell<bool>,
    /// Command and arguments to report as not found if `cmd.exe` exits with 1.
    missing_command: RefCell<Option<(String, Vec<String>)>>,

    on_spawn: Listeners<()>,
    on_error: Listeners<JsError>,
    on_exit: Listeners<Exit>,
    on_close: Listeners<Exit>,
}

use listeners::Listeners;

/// `ChildProcess`. Cheap to clone; dropping it does not end the process.
#[derive(Clone)]
pub struct ChildProcess(Rc<Inner>);

impl fmt::Debug for ChildProcess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ChildProcess({:?}, {:?})", self.0.pid.get(), self.0.exit.get())
    }
}

/// Starts a program, like tests may want to replace it.
pub type SpawnFn = Rc<dyn Fn(&str, &[String], SpawnOptions) -> Res<ChildProcess>>;

/// The value as Node shows it in an argument error.
fn inspect(value: &str) -> String {
    let mut out = String::from("'");
    for ch in value.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            ch if (ch as u32) < 0x20 || ch as u32 == 0x7f => out.push_str(&format!("\\x{:02X}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('\'');
    if tb_js::string::len16(&out) > 128 { format!("{}...", tb_js::string::head16(&out, 128)) } else { out }
}

fn invalid(kind: &str, name: &str, reason: &str, value: &str) -> JsError {
    JsError::type_error(format!("The {kind} '{name}' {reason}. Received {}", inspect(value))).with_code("ERR_INVALID_ARG_VALUE")
}

fn check(file: &str, args: &[String], options: &SpawnOptions) -> Res {
    const NULL: &str = "must be a string without null bytes";
    if file.contains('\0') {
        return Err(invalid("argument", "file", NULL, file));
    }
    if file.is_empty() {
        return Err(invalid("argument", "file", "cannot be empty", file));
    }
    if let Some((index, arg)) = args.iter().enumerate().find(|(_, arg)| arg.contains('\0')) {
        return Err(invalid("argument", &format!("args[{index}]"), NULL, arg));
    }
    if let Some(cwd) = options.cwd.as_deref().filter(|cwd| cwd.contains('\0')) {
        return Err(invalid("property", "options.cwd", "must be a string, Uint8Array, or URL without null bytes", cwd));
    }
    for (name, value) in options.env.iter().flat_map(Env::iter) {
        if name.contains('\0') || value.contains('\0') {
            // The original shows the value here; it may be a credential.
            return Err(JsError::type_error("The property 'options.env' must contain only strings without null bytes").with_code("ERR_INVALID_ARG_VALUE"));
        }
    }
    Ok(())
}

fn start_failure(file: &str, args: Vec<String>, code: &str, errno: Value) -> JsError {
    JsError::new(format!("spawn {file} {code}"))
        .with_code(code)
        .with("errno", errno)
        .with("syscall", format!("spawn {file}"))
        .with("path", file)
        .with("spawnargs", args)
}

/// `child_process.spawn(file, args, options)`, without any launcher handling.
pub fn spawn<A: AsRef<str>>(file: &str, args: &[A], options: SpawnOptions) -> Res<ChildProcess> {
    let args: Vec<String> = args.iter().map(|arg| arg.as_ref().to_owned()).collect();
    check(file, &args, &options)?;
    let (timeout, kill_signal, signal) = (options.timeout_ms, options.kill_signal, options.signal.clone());
    let deferred: Deferred<Exit> = Deferred::new();
    let child = match system::start(file, &args, &options, deferred.clone()) {
        Ok(started) => {
            let child = ChildProcess::build(file, Some(started.pid), started.stdio, Some(started.control));
            let inner = child.0.clone();
            defer(move || {
                inner.spawned.resolve(());
                inner.on_spawn.emit(&());
            });
            let waiting = child.clone();
            later(async move {
                if let Ok(exit) = deferred.promise().await {
                    waiting.finish(exit);
                }
            });
            child
        }
        // Reported by the child itself; every other error is thrown.
        Err(error) if matches!(error.code.as_str(), "EACCES" | "EAGAIN" | "EMFILE" | "ENFILE" | "ENOENT") => {
            let failure = start_failure(file, args, &error.code, Value::from(error.errno));
            // Nothing can be written, but the output ends only after the failure
            // was told and whoever waits for it has seen it: it is the reason.
            let mut outputs = Vec::new();
            let mut stream = |index: usize| {
                if index != 1 && index != 2 {
                    return Pipe::ended();
                }
                let (output, end) = Pipe::ending();
                outputs.push(end);
                output
            };
            let stdio = options.stdio.iter().enumerate().map(|(index, kind)| (*kind == Stdio::Pipe).then(|| stream(index))).collect();
            let child = ChildProcess::build(file, None, stdio, None);
            let failed = child.clone();
            later(async move {
                failed.fail(failure, error.errno);
                for _ in 0..2 {
                    tb_js::next_turn().await;
                }
                drop(outputs);
            });
            child
        }
        Err(error) => {
            return Err(JsError::new(format!("spawn {}", error.code)).with_code(error.code).with("errno", error.errno).with("syscall", "spawn"));
        }
    };
    if let Some(ms) = timeout.filter(|ms| *ms > 0) {
        let child = child.clone();
        later(async move {
            tokio::select! {
                biased;
                _ = child.exited() => {}
                () = tb_js::time::sleep(ms) => { child.kill(kill_signal); }
            }
        });
    }
    if let Some(signal) = signal {
        let target = child.clone();
        let abort = move |reason: &JsError| {
            if target.kill(kill_signal) {
                let error = JsError::class(&["AbortError"], "The operation was aborted").with_code("ABORT_ERR").with_cause(reason.clone());
                target.0.on_error.emit(&error);
            }
        };
        match signal.reason() {
            Some(reason) => defer(move || abort(&reason)),
            None => *child.0.abort.borrow_mut() = Some(signal.on_abort(abort)),
        }
    }
    Ok(child)
}

impl ChildProcess {
    fn build(file: &str, pid: Option<u32>, stdio: Vec<Option<Pipe>>, control: Option<Rc<dyn Control>>) -> ChildProcess {
        let outputs: Vec<Pipe> = stdio.iter().skip(1).flatten().cloned().collect();
        let child = Self(Rc::new(Inner {
            file: file.to_owned(),
            pid: Cell::new(pid),
            stdio,
            missing: Pipe::missing(),
            control: RefCell::new(control),
            killed: Cell::new(false),
            exit: Cell::new(None),
            closes: Cell::new(1 + outputs.len()),
            spawned: Deferred::new(),
            exited: Deferred::new(),
            closed: Deferred::new(),
            abort: RefCell::new(None),
            deepseek_desktop: Cell::new(false),
            missing_command: RefCell::new(None),
            on_spawn: Listeners::default(),
            on_error: Listeners::default(),
            on_exit: Listeners::default(),
            on_close: Listeners::default(),
        }));
        for output in outputs {
            let inner = child.0.clone();
            output.on_close(move |_| maybe_close(&inner));
        }
        child
    }

    /// `_handle.onexit`
    fn finish(&self, exit: Exit) {
        let inner = &self.0;
        inner.exit.set(Some(exit));
        inner.control.borrow_mut().take();
        inner.abort.borrow_mut().take();
        self.stdin().destroy();
        let missing = inner.missing_command.borrow_mut().take().filter(|_| exit.code == Some(1));
        if let Some((command, args)) = missing {
            let error = start_failure(&command, args, "ENOENT", Value::from("ENOENT"));
            inner.exited.reject(error.clone());
            inner.on_error.emit(&error);
        } else {
            inner.exited.resolve(exit);
            inner.on_exit.emit(&exit);
        }
        self.flush();
    }

    fn fail(&self, error: JsError, errno: i64) {
        let inner = &self.0;
        inner.exit.set(Some(Exit { code: Some(errno), signal: None }));
        inner.abort.borrow_mut().take();
        self.stdin().destroy();
        inner.spawned.reject(error.clone());
        inner.exited.reject(error.clone());
        inner.on_error.emit(&error);
        self.flush();
    }

    /// Unread output must not keep the process object open forever.
    fn flush(&self) {
        let inner = self.0.clone();
        defer(move || {
            for stream in inner.stdio.iter().flatten().filter(|stream| stream.is_readable()) {
                stream.resume();
            }
        });
        maybe_close(&self.0);
    }

    /// `child.pid`; absent when the program could not be started. Stays after
    /// the exit.
    pub fn pid(&self) -> Option<u32> {
        self.0.pid.get()
    }

    /// `child.spawnfile`
    pub fn file(&self) -> &str {
        &self.0.file
    }

    /// `child.stdin`. When it was not piped, a closed stream takes its place.
    pub fn stdin(&self) -> &Pipe {
        self.stdio(0).unwrap_or(&self.0.missing)
    }

    /// `child.stdout`, or a closed stream when it was not piped.
    pub fn stdout(&self) -> &Pipe {
        self.stdio(1).unwrap_or(&self.0.missing)
    }

    /// `child.stderr`, or a closed stream when it was not piped.
    pub fn stderr(&self) -> &Pipe {
        self.stdio(2).unwrap_or(&self.0.missing)
    }

    /// `child.stdio[index]`; `None` where the option was not `Pipe`.
    pub fn stdio(&self, index: usize) -> Option<&Pipe> {
        self.0.stdio.get(index).and_then(Option::as_ref)
    }

    /// `child.kill(signal)`: signals this process only, not its children.
    /// False when it already ended.
    pub fn kill(&self, signal: Signal) -> bool {
        let control = self.0.control.borrow().clone();
        let Some(control) = control else { return false };
        match control.kill(signal) {
            Ok(sent) => {
                if sent {
                    self.0.killed.set(true);
                }
                sent
            }
            Err(error) => {
                self.0.on_error.emit(&error);
                false
            }
        }
    }

    /// `child.killed`: a signal was sent, not that the process is gone.
    pub fn killed(&self) -> bool {
        self.0.killed.get()
    }

    /// `child.exitCode`
    pub fn exit_code(&self) -> Option<i64> {
        self.0.exit.get().and_then(|exit| exit.code)
    }

    /// `child.signalCode`
    pub fn signal_code(&self) -> Option<Signal> {
        self.0.exit.get().and_then(|exit| exit.signal)
    }

    /// `exitCode !== null || signalCode !== null`: it ended or never started.
    pub fn has_exited(&self) -> bool {
        self.0.exit.get().is_some()
    }

    /// Resolves once the process runs, rejects if it could not be started.
    pub fn spawned(&self) -> Promise<()> {
        self.0.spawned.promise()
    }

    /// Resolves when the process ended, at once if it already did. Rejects
    /// with the start error if it never ran.
    pub fn exited(&self) -> Promise<Exit> {
        self.0.exited.promise()
    }

    /// Resolves when the process ended and all its output was delivered. Never
    /// rejects: a failed start has a negative code.
    pub fn closed(&self) -> Promise<Exit> {
        self.0.closed.promise()
    }

    pub fn on_spawn(&self, listener: impl Fn() + 'static) -> Listener {
        self.0.on_spawn.add(move |()| listener())
    }

    /// `child.on("error", listener)`: the program could not be started or
    /// signalled.
    pub fn on_error(&self, listener: impl Fn(&JsError) + 'static) -> Listener {
        self.0.on_error.add(listener)
    }

    /// `child.on("exit", listener)`; not called for an exit in the past.
    pub fn on_exit(&self, listener: impl Fn(Exit) + 'static) -> Listener {
        self.0.on_exit.add(move |exit| listener(*exit))
    }

    /// `child.on("close", listener)`; not called for a close in the past.
    pub fn on_close(&self, listener: impl Fn(Exit) + 'static) -> Listener {
        self.0.on_close.add(move |exit| listener(*exit))
    }

    pub fn same(&self, other: &ChildProcess) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub(crate) fn mark_deepseek_desktop(&self) {
        self.0.deepseek_desktop.set(true);
    }

    pub(crate) fn is_deepseek_desktop(&self) -> bool {
        self.0.deepseek_desktop.get()
    }

    pub(crate) fn report_missing(&self, command: String, args: Vec<String>) {
        *self.0.missing_command.borrow_mut() = Some((command, args));
    }
}

fn maybe_close(inner: &Rc<Inner>) {
    let left = inner.closes.get().saturating_sub(1);
    inner.closes.set(left);
    let (0, Some(exit)) = (left, inner.exit.get()) else { return };
    inner.closed.resolve(exit);
    inner.on_close.emit(&exit);
    inner.on_spawn.clear();
    inner.on_error.clear();
    inner.on_exit.clear();
    inner.on_close.clear();
}

/// Raises the limit of open files to the maximum the system allows, as Node
/// does when it starts. Children inherit it: engines were always started with
/// the raised limit. The worker program calls this once.
pub fn raise_open_file_limit() {
    #[cfg(unix)]
    unix::raise_open_file_limit();
}
