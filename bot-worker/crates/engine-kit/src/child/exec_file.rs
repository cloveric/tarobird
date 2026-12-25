//! `execFile` and its promise form: run a tool, collect its output.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_js::string::head16;
use tb_js::{AbortSignal, Deferred, JsError, Promise, Value};

use super::{ChildProcess, Exit, Signal, SpawnOptions, later, spawn};
use crate::env::Env;
use crate::text_decoder::Utf8Decoder;

#[derive(Clone)]
pub struct ExecOptions {
    pub cwd: Option<String>,
    pub env: Option<Env>,
    pub timeout_ms: Option<u64>,
    /// Bytes per stream; more ends the program with an error.
    pub max_buffer: usize,
    pub kill_signal: Signal,
    pub windows_hide: bool,
    pub signal: Option<AbortSignal>,
}

impl Default for ExecOptions {
    fn default() -> Self {
        Self { cwd: None, env: None, timeout_ms: None, max_buffer: 1024 * 1024, kill_signal: Signal::SIGTERM, windows_hide: false, signal: None }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecOutput {
    pub stdout: String,
    pub stderr: String,
}

/// A running tool: its result and a way to stop it.
#[derive(Clone)]
pub struct ExecHandle {
    pub result: Promise<ExecOutput>,
    kill: Rc<dyn Fn()>,
}

impl ExecHandle {
    pub fn new(result: Promise<ExecOutput>, kill: impl Fn() + 'static) -> Self {
        Self { result, kill: Rc::new(kill) }
    }

    /// `child.kill()`
    pub fn kill(&self) {
        (self.kill)();
    }
}

/// Runs a tool, like tests may want to replace it.
pub type ExecFn = Rc<dyn Fn(&str, &[&str], ExecOptions) -> ExecHandle>;

/// The real `execFile` as an [`ExecFn`].
pub fn exec_fn() -> ExecFn {
    Rc::new(exec_file)
}

struct Collector {
    text: RefCell<String>,
    bytes: Cell<usize>,
    decoder: RefCell<Utf8Decoder>,
}

struct Run {
    child: ChildProcess,
    command: String,
    streams: [Collector; 2],
    killed: Cell<bool>,
    failure: RefCell<Option<JsError>>,
    done: Deferred<ExecOutput>,
    options: ExecOptions,
}

impl Run {
    /// Closes the output and signals the program; `close` then reports it.
    fn stop(&self) {
        self.child.stdout().destroy();
        self.child.stderr().destroy();
        self.killed.set(true);
        self.child.kill(self.options.kill_signal);
    }

    fn collect(&self, index: usize, text: String) {
        let stream = &self.streams[index];
        let before = stream.bytes.get();
        stream.bytes.set(before + text.len());
        if before + text.len() > self.options.max_buffer {
            let room = self.options.max_buffer.saturating_sub(before);
            stream.text.borrow_mut().push_str(head16(&text, room));
            let name = if index == 0 { "stdout" } else { "stderr" };
            let error = JsError::class(&["RangeError"], format!("{name} maxBuffer length exceeded")).with_code("ERR_CHILD_PROCESS_STDIO_MAXBUFFER");
            *self.failure.borrow_mut() = Some(error);
            self.stop();
        } else {
            stream.text.borrow_mut().push_str(&text);
        }
    }

    fn finish(&self, exit: Exit) {
        if self.done.is_settled() {
            return;
        }
        let take = |index: usize| {
            let mut text = std::mem::take(&mut *self.streams[index].text.borrow_mut());
            text.push_str(&self.streams[index].decoder.borrow_mut().end());
            text
        };
        let output = ExecOutput { stdout: take(0), stderr: take(1) };
        let failure = self.failure.borrow_mut().take();
        if failure.is_none() && exit.code == Some(0) {
            self.done.resolve(output);
            return;
        }
        let error = failure.unwrap_or_else(|| {
            let mut message = format!("Command failed: {}", self.command);
            if !output.stderr.is_empty() {
                message.push_str(&format!("\n{}", output.stderr));
            }
            JsError::new(message)
                .with("code", exit.code.map_or(Value::Null, Value::from))
                .with("killed", self.child.killed() || self.killed.get())
                .with("signal", exit.signal.map_or(Value::Null, |signal| Value::from(signal.name())))
        });
        let error = error.with("cmd", self.command.as_str()).with("stdout", output.stdout).with("stderr", output.stderr);
        self.done.reject(error);
    }
}

/// `execFile(file, args, options)`. A failure carries Node's properties: the
/// exit code as `get("code")`, `killed`, `signal`, `cmd`, `stdout`, `stderr`;
/// a program that did not start has `code()` like `ENOENT`.
pub fn exec_file(file: &str, args: &[&str], options: ExecOptions) -> ExecHandle {
    let child = spawn(
        file,
        args,
        SpawnOptions {
            cwd: options.cwd.clone(),
            env: options.env.clone(),
            windows_hide: options.windows_hide,
            kill_signal: options.kill_signal,
            signal: options.signal.clone(),
            ..SpawnOptions::default()
        },
    );
    let child = match child {
        Ok(child) => child,
        Err(error) => return ExecHandle::new(Promise::rejected(error), || {}),
    };
    let collector = || Collector { text: RefCell::default(), bytes: Cell::new(0), decoder: RefCell::default() };
    let run = Rc::new(Run {
        command: std::iter::once(file).chain(args.iter().copied()).collect::<Vec<_>>().join(" "),
        streams: [collector(), collector()],
        killed: Cell::new(false),
        failure: RefCell::new(None),
        done: Deferred::new(),
        child: child.clone(),
        options,
    });
    for (index, stream) in [child.stdout(), child.stderr()].into_iter().enumerate() {
        let run = run.clone();
        stream.on_data(move |chunk| {
            let text = run.streams[index].decoder.borrow_mut().write(chunk);
            if !text.is_empty() {
                run.collect(index, text);
            }
        });
    }
    let failing = run.clone();
    child.on_error(move |error| {
        *failing.failure.borrow_mut() = Some(error.clone());
        failing.child.stdout().destroy();
        failing.child.stderr().destroy();
        failing.finish(Exit { code: Some(0), signal: None });
    });
    let closing = run.clone();
    child.on_close(move |exit| closing.finish(exit));
    if let Some(ms) = run.options.timeout_ms.filter(|ms| *ms > 0) {
        let run = run.clone();
        later(async move {
            tokio::select! {
                biased;
                _ = run.done.promise() => {}
                () = tb_js::time::sleep(ms) => run.stop(),
            }
        });
    }
    ExecHandle::new(run.done.promise(), move || {
        child.kill(Signal::SIGTERM);
    })
}

/// `promisify(execFile)`
pub fn exec(file: &str, args: &[&str], options: ExecOptions) -> Promise<ExecOutput> {
    exec_file(file, args, options).result
}
