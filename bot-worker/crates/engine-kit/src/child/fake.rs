//! A child process that a test plays itself, in place of `vi.fn()` spawns.
//! Pass `|_, _, _| Ok(fake.child.clone())` where an adapter takes a `SpawnFn`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_js::{JsError, Res};

use super::{ChildProcess, Control, Exit, Pipe, Signal, Stdio};

type KillHandler = Rc<dyn Fn(Signal) -> bool>;

#[derive(Default)]
struct Signals {
    sent: RefCell<Vec<Signal>>,
    handler: RefCell<Option<KillHandler>>,
}

impl Control for Signals {
    fn kill(&self, signal: Signal) -> Res<bool> {
        self.sent.borrow_mut().push(signal);
        let handler = self.handler.borrow().clone();
        Ok(handler.is_none_or(|handler| handler(signal)))
    }
}

/// The test's side of a child process.
#[derive(Clone)]
pub struct FakeChild {
    /// Hand this to the code under test.
    pub child: ChildProcess,
    /// The other ends of the child's streams: read what was written to
    /// `stdio[0]`, write to `stdio[1]` what the engine prints.
    pub stdio: Vec<Option<Pipe>>,
    signals: Rc<Signals>,
}

impl FakeChild {
    pub fn new(pid: u32) -> Self {
        Self::with_stdio(pid, &[Stdio::Pipe; 3])
    }

    pub fn with_stdio(pid: u32, kinds: &[Stdio]) -> Self {
        let signals = Rc::new(Signals::default());
        let (mut ours, mut theirs) = (Vec::new(), Vec::new());
        for kind in kinds {
            let pair = (*kind == Stdio::Pipe).then(Pipe::pair);
            let (child, test) = pair.unzip();
            theirs.push(child);
            ours.push(test);
        }
        let child = ChildProcess::build("fake", Some(pid), theirs, Some(signals.clone()));
        child.0.spawned.resolve(());
        Self { child, stdio: ours, signals }
    }

    fn stream(&self, index: usize) -> &Pipe {
        self.stdio(index).unwrap_or(&self.child.0.missing)
    }

    pub fn stdio(&self, index: usize) -> Option<&Pipe> {
        self.stdio.get(index).and_then(Option::as_ref)
    }

    /// What the adapter writes to the engine arrives here.
    pub fn stdin(&self) -> &Pipe {
        self.stream(0)
    }

    /// Write here what the engine prints.
    pub fn stdout(&self) -> &Pipe {
        self.stream(1)
    }

    pub fn stderr(&self) -> &Pipe {
        self.stream(2)
    }

    /// Everything the adapter writes to stdin from now on, as text.
    pub fn input(&self) -> Rc<RefCell<String>> {
        let text = Rc::new(RefCell::new(String::new()));
        let sink = text.clone();
        self.stdin().on_data(move |chunk| sink.borrow_mut().push_str(&String::from_utf8_lossy(chunk)));
        text
    }

    /// `child.emit("exit", code, signal)`: ends the process and its output.
    pub fn exit(&self, code: Option<i64>, signal: Option<Signal>) {
        if self.child.has_exited() {
            return;
        }
        self.child.finish(Exit { code, signal });
        for stream in self.stdio.iter().skip(1).flatten() {
            stream.end();
        }
    }

    /// `child.emit("error", error)` for a program that could not be started.
    pub fn fail(&self, error: JsError) {
        if !self.child.has_exited() {
            self.child.0.pid.set(None);
            self.child.fail(error, -2);
            for stream in self.stdio.iter().skip(1).flatten() {
                stream.end();
            }
        }
    }

    /// Signals sent with `child.kill`.
    pub fn signals(&self) -> Vec<Signal> {
        self.signals.sent.borrow().clone()
    }

    /// What `child.kill` does and returns; the default only records.
    pub fn on_kill(&self, handler: impl Fn(Signal) -> bool + 'static) {
        *self.signals.handler.borrow_mut() = Some(Rc::new(handler));
    }

    /// Ends the process on the first signal, as most engines do.
    pub fn exit_when_killed(&self) {
        let (weak, done) = (Rc::downgrade(&self.child.0), Cell::new(false));
        let outputs: Vec<Pipe> = self.stdio.iter().skip(1).flatten().cloned().collect();
        self.on_kill(move |signal| {
            if let Some(inner) = weak.upgrade().filter(|_| !done.replace(true)) {
                let child = ChildProcess(inner);
                let outputs = outputs.clone();
                super::defer(move || {
                    child.finish(Exit { code: None, signal: Some(signal) });
                    outputs.iter().for_each(|stream| drop(stream.end()));
                });
            }
            true
        });
    }
}

/// A real process with one command, for tests of what outlives an engine.
#[cfg(unix)]
pub struct EngineWithCommand {
    pub process: std::process::Child,
    pub shell: u32,
}

#[cfg(unix)]
impl EngineWithCommand {
    #[expect(clippy::unwrap_used, reason = "a test cannot go on without it")]
    pub fn start() -> Self {
        let program = "/bin/sh -c 'sleep 60; true' >/dev/null & echo $!; wait";
        let mut process = std::process::Command::new("/bin/sh").args(["-c", program]).stdout(std::process::Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(process.stdout.take().unwrap()), &mut line).unwrap();
        Self { process, shell: line.trim().parse().unwrap() }
    }

    /// Ends the process alone, as a crash does.
    pub fn die(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }

    pub fn command_goes_on(&self) -> bool {
        std::process::Command::new("kill")
            .args(["-0", &self.shell.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}

#[cfg(unix)]
impl Drop for EngineWithCommand {
    fn drop(&mut self) {
        self.die();
        if self.command_goes_on() {
            let _ = std::process::Command::new("kill").args(["-9", &self.shell.to_string()]).status();
        }
    }
}
