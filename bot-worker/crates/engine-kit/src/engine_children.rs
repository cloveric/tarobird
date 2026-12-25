//! `src/codex/engine-children.ts`
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use futures_util::future::join_all;
use tb_js::Promise;
use tokio::time::sleep;

use crate::child::{ExecFn, ExecOptions, exec_fn};
use crate::env::Platform;
use crate::process_tree::{KillOptions, kill_process_tree};

/// A command that is over sooner needs no look.
const LOOK_DELAY_MS: u64 = 500;
/// The longest wait between two looks at an engine that is its own shell.
const LONGEST_WAIT_MS: u64 = 30_000;

type KillTree = Rc<dyn Fn(u32) -> Promise<()>>;

struct Row {
    pid: u32,
    parent: u32,
    group: u32,
    started: String,
}

struct Inner {
    pid: Option<u32>,
    exec_file: ExecFn,
    kill_tree: KillTree,
    /// The engine runs the programs of a command itself, one after the other, without a shell process around them.
    own_shell: bool,
    children: RefCell<HashMap<u32, String>>,
    running: RefCell<HashSet<String>>,
    background: Cell<bool>,
    looking: Cell<bool>,
    again: Cell<bool>,
    /// Counts the waits for a later look. Only the newest one leads to a look.
    later: Cell<u64>,
    wait: Cell<u64>,
    ended: Cell<bool>,
}

/// What an engine process started itself: the shells of its commands. When the
/// engine dies they go to init and nothing leads to them any more, so they are
/// noted while it lives, each with its start time. Only its own children: what
/// a command left behind on purpose is nobody's once the shell of that command
/// is over. The npm package of an engine starts the engine itself from a small
/// launcher: that one stays in the launcher's process group, the shell of a
/// command has a group of its own.
#[derive(Clone)]
pub struct EngineChildren(Rc<Inner>);

impl EngineChildren {
    pub fn new(pid: Option<u32>) -> Self {
        Self::with(pid, exec_fn(), Rc::new(|pid| kill_process_tree(Some(pid), KillOptions::default())), false)
    }

    /// For an engine that is its own shell, see `own_shell`.
    pub fn of_own_shell(pid: Option<u32>) -> Self {
        Self::with(pid, exec_fn(), Rc::new(|pid| kill_process_tree(Some(pid), KillOptions::default())), true)
    }

    pub fn with(pid: Option<u32>, exec_file: ExecFn, kill_tree: KillTree, own_shell: bool) -> Self {
        Self(Rc::new(Inner {
            pid: pid.filter(|pid| *pid != 0),
            exec_file,
            kill_tree,
            own_shell,
            children: RefCell::default(),
            running: RefCell::default(),
            background: Cell::new(false),
            looking: Cell::new(false),
            again: Cell::new(false),
            later: Cell::new(0),
            wait: Cell::new(LOOK_DELAY_MS),
            ended: Cell::new(false),
        }))
    }

    /// The engine was told to run a command, or was allowed to. One in the
    /// background goes on after its result.
    pub fn started(&self, id: &str, background: bool) {
        self.0.running.borrow_mut().insert(id.to_owned());
        if background {
            self.0.background.set(true);
        }
        self.0.wait.set(LOOK_DELAY_MS);
        self.look();
    }

    /// A command has its result, so the next in line may start.
    pub fn finished(&self, id: &str) {
        let more = {
            let mut running = self.0.running.borrow_mut();
            running.remove(id) && !running.is_empty()
        };
        if more {
            self.look();
        }
    }

    /// The engine is gone. `died`: nobody asked it to, so what it had started
    /// is ended for it.
    pub fn end(&self, died: bool) -> Promise<()> {
        self.0.ended.set(true);
        if !died || self.0.children.borrow().is_empty() {
            return Promise::resolved(());
        }
        let this = self.0.clone();
        Promise::start(async move {
            let rows = this.list().await;
            // A number that went to another process meanwhile has another start time.
            let left = rows.iter().filter(|row| this.children.borrow().get(&row.pid) == Some(&row.started)).map(|row| (this.kill_tree)(row.pid));
            join_all(left.collect::<Vec<_>>()).await;
            Ok(())
        })
    }

    /// Looks a moment later, once for all that start until then.
    fn look(&self) {
        let inner = &self.0;
        if inner.pid.is_none() || inner.ended.get() || Platform::current().is_windows() {
            return;
        }
        if inner.looking.replace(true) {
            inner.again.set(true);
            return;
        }
        let weak = Rc::downgrade(inner);
        tb_js::spawn(async move {
            sleep(Duration::from_millis(LOOK_DELAY_MS)).await;
            let Some(inner) = weak.upgrade() else { return };
            inner.looking.set(false);
            if inner.again.take() {
                Self(inner.clone()).look();
            } else if inner.own_shell && !inner.running.borrow().is_empty() {
                Self(inner.clone()).look_later();
            }
            if inner.ended.get() || inner.running.borrow().is_empty() && !inner.background.take() {
                return;
            }
            inner.background.set(false);
            let rows = inner.list().await;
            let Some(engine) = rows.iter().find(|row| Some(row.pid) == inner.pid).filter(|_| !inner.ended.get()) else { return };
            let (mut children, mut parents) = (HashMap::new(), vec![engine.pid]);
            while let Some(parent) = parents.pop() {
                for row in rows.iter().filter(|row| row.parent == parent) {
                    if children.insert(row.pid, row.started.clone()).is_none() && row.group == engine.group {
                        parents.push(row.pid);
                    }
                }
            }
            inner.children.replace(children);
        });
    }

    /// The next program of a command can start at any time, so the looks go on, each after twice the wait.
    fn look_later(&self) {
        let inner = &self.0;
        let (number, wait) = (inner.later.get() + 1, inner.wait.get());
        inner.later.set(number);
        inner.wait.set(LONGEST_WAIT_MS.min(wait * 2));
        let weak = Rc::downgrade(inner);
        tb_js::spawn(async move {
            sleep(Duration::from_millis(wait)).await;
            if let Some(inner) = weak.upgrade().filter(|inner| inner.later.get() == number) {
                Self(inner).look();
            }
        });
    }
}

impl Inner {
    async fn list(&self) -> Vec<Row> {
        let options = ExecOptions { timeout_ms: Some(3_000), ..ExecOptions::default() };
        let Ok(output) = (self.exec_file)("ps", &["-axo", "pid=,ppid=,pgid=,lstart="], options).result.await else { return Vec::new() };
        let rows = output.stdout.lines().filter_map(|line| {
            let (pid, rest) = line.trim().split_once(' ')?;
            let (parent, rest) = rest.trim_start().split_once(' ')?;
            let (group, started) = rest.trim_start().split_once(' ')?;
            Some(Row { pid: pid.parse().ok()?, parent: parent.parse().ok()?, group: group.parse().ok()?, started: started.trim_start().to_owned() })
        });
        rows.collect()
    }
}
