//! Ending a process with all its descendants.
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use futures_util::future::join_all;
use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::{Deferred, Promise, Res};
use tokio::time::sleep;

use crate::child::{ExecFn, ExecHandle, ExecOptions, Signal, exec_fn, kill_pid};
use crate::env::Platform;

/// `process.kill(pid, signal)`; `None` is signal 0.
pub type KillFn = Rc<dyn Fn(u32, Option<Signal>) -> Res>;
/// The start time of a process, or `None` when it is not known.
pub type ReadProcessIdentityFn = Rc<dyn Fn(u32) -> Promise<Option<String>>>;

/// A pathological fork storm must not turn one stop into unbounded `pgrep` work.
const MAX_TREE_PROCESSES: usize = 4096;
/// A wedged `pgrep`/`ps`/`taskkill` must not stall termination or its waiters.
const EXEC_TIMEOUT_MS: u64 = 3_000;
/// Waiting on a kill is bounded even when the tools misbehave. At the bound the
/// call expires: it sends nothing more and its timers and tools are cleaned up.
const WAIT_MARGIN_MS: u64 = 5_000;
const DEFAULT_GRACE_MS: u64 = 2_000;

struct Pending {
    done: Promise<()>,
    expire: Deferred<()>,
}

thread_local! {
    /// In-flight kills of this process and how to expire each early.
    static PENDING: RefCell<Vec<Pending>> = const { RefCell::new(Vec::new()) };
}

/// `None` means the original's default.
#[derive(Clone, Default)]
pub struct KillOptions {
    pub grace_ms: Option<u64>,
    pub exec_file: Option<ExecFn>,
    pub kill: Option<KillFn>,
    pub platform: Option<Platform>,
    pub read_identity: Option<ReadProcessIdentityFn>,
}

impl KillOptions {
    pub fn grace(ms: u64) -> Self {
        Self { grace_ms: Some(ms), ..Self::default() }
    }
}

/// Stops a tool that is still running when its result is no longer wanted.
struct Tool(ExecHandle);

impl Drop for Tool {
    fn drop(&mut self) {
        if !self.0.result.is_settled() {
            self.0.kill();
        }
    }
}

/// Output of a tool, and whether it succeeded, within `EXEC_TIMEOUT_MS`.
async fn bounded_exec(exec_file: &ExecFn, command: &str, args: &[&str]) -> (bool, String) {
    let tool = Tool(exec_file(command, args, ExecOptions::default()));
    tokio::select! {
        biased;
        result = tool.0.result.clone() => match result {
            Ok(output) => (true, output.stdout),
            Err(error) => (false, error.get_str("stdout").unwrap_or_default()),
        },
        () = sleep(Duration::from_millis(EXEC_TIMEOUT_MS)) => (false, String::new()),
    }
}

async fn read_unix_process_identity(exec_file: &ExecFn, pid: u32) -> Option<String> {
    let (ok, stdout) = bounded_exec(exec_file, "ps", &["-o", "lstart=", "-p", &pid.to_string()]).await;
    let identity = trim(&stdout);
    (ok && !identity.is_empty()).then(|| identity.to_owned())
}

/// Descendants deepest-first, all listed before any signal is sent. A root that
/// forwards SIGTERM and exits would otherwise re-parent grandchildren to init
/// before their own `pgrep -P` runs, and they would never be signalled.
fn list_descendants<'a>(exec_file: &'a ExecFn, pid: u32, seen: &'a RefCell<HashSet<u32>>) -> LocalFuture<'a, Vec<u32>> {
    Box::pin(async move {
        let (_, stdout) = bounded_exec(exec_file, "pgrep", &["-P", &pid.to_string()]).await;
        let mut children = Vec::new();
        for child in stdout.split_whitespace().filter_map(|value| value.parse::<u32>().ok()) {
            let mut seen = seen.borrow_mut();
            if child > 0 && !seen.contains(&child) && seen.len() < MAX_TREE_PROCESSES {
                seen.insert(child);
                children.push(child);
            }
        }
        let nested = join_all(children.iter().map(|child| list_descendants(exec_file, *child, seen))).await;
        nested.into_iter().zip(children).flat_map(|(nested, child)| nested.into_iter().chain([child])).collect()
    })
}

async fn terminate_unix_tree(pid: u32, exec_file: ExecFn, kill: KillFn, grace_ms: u64, read_identity: Option<ReadProcessIdentityFn>) {
    let identity_of = async |target: u32| match &read_identity {
        Some(read) => read(target).await.ok().flatten(),
        None => read_unix_process_identity(&exec_file, target).await,
    };
    let seen = RefCell::new(HashSet::from([pid]));
    let mut targets = list_descendants(&exec_file, pid, &seen).await;
    targets.push(pid);
    // Start times are read before any signal, while each listed PID still
    // names the process found in the tree. Escalation compares them again, so
    // a PID reused after exit is not killed. A PID reused between listing and
    // signalling is a residual race this cannot exclude.
    let identities = join_all(targets.iter().map(|target| identity_of(*target))).await;
    let signalled: Vec<(u32, Option<String>)> =
        targets.into_iter().zip(identities).filter(|(target, _)| kill(*target, Some(Signal::SIGTERM)).is_ok()).collect();
    if signalled.is_empty() {
        return;
    }
    let alive = |target: u32| kill(target, None).is_ok();
    // Resolve as soon as every signalled member is gone; otherwise escalate once.
    let period = Duration::from_millis(grace_ms.clamp(10, 100));
    let gone = async {
        loop {
            sleep(period).await;
            if !signalled.iter().any(|(target, _)| alive(*target)) {
                return;
            }
        }
    };
    tokio::select! {
        biased;
        () = gone => return,
        () = sleep(Duration::from_millis(grace_ms)) => {}
    }
    join_all(signalled.iter().map(async |(target, identity)| {
        let Some(identity) = identity else { return };
        if identity_of(*target).await.as_ref() == Some(identity) && alive(*target) {
            // An error means it is already gone.
            let _ = kill(*target, Some(Signal::SIGKILL));
        }
    }))
    .await;
}

async fn terminate_windows_tree(pid: u32, exec_file: ExecFn, kill: KillFn) {
    // Keep the root alive until taskkill has enumerated its descendants.
    let options = ExecOptions { windows_hide: true, timeout_ms: Some(EXEC_TIMEOUT_MS), ..ExecOptions::default() };
    let tool = exec_file("taskkill", &["/F", "/T", "/PID", &pid.to_string()], options);
    if tool.result.await.is_err() {
        let _ = kill(pid, Some(Signal::SIGKILL));
    }
}

/// Terminate a process and its descendants: SIGTERM, a grace period, then a
/// start-time-checked SIGKILL (Windows: `taskkill /T`). The returned promise
/// resolves once the tree is gone or escalation was sent, and in any case
/// within the grace period + 5 s even if the process tools hang; it never
/// rejects. After it resolves no further signal is sent for this call.
/// Callers may still fire-and-forget; a worker must
/// [`settle_process_tree_kills`] before exiting, since pending escalation dies
/// with its process.
pub fn kill_process_tree(pid: Option<u32>, options: KillOptions) -> Promise<()> {
    let Some(pid) = pid.filter(|pid| *pid != 0) else { return Promise::resolved(()) };
    let exec_file = options.exec_file.unwrap_or_else(exec_fn);
    let kill = options.kill.unwrap_or_else(|| Rc::new(kill_pid));
    let platform = options.platform.unwrap_or(Platform::current());
    let grace_ms = options.grace_ms.unwrap_or(DEFAULT_GRACE_MS);
    let expire = Deferred::new();
    let expired = expire.promise();
    let done = Promise::start(async move {
        let work = async {
            if platform.is_windows() {
                terminate_windows_tree(pid, exec_file, kill).await;
            } else {
                terminate_unix_tree(pid, exec_file, kill, grace_ms, options.read_identity).await;
            }
        };
        // Completion, the bound or an early expiry (settle_process_tree_kills)
        // all end the call the same way: dropping `work` leaves nothing that
        // could send a later signal, no timer and no tool.
        tokio::select! {
            biased;
            _ = expired => {}
            () = work => {}
            () = sleep(Duration::from_millis(grace_ms + WAIT_MARGIN_MS)) => {}
        }
        Ok(())
    });
    if !done.is_settled() {
        PENDING.with_borrow_mut(|pending| pending.push(Pending { done: done.clone(), expire }));
        let tracked = done.clone();
        tb_js::spawn(async move {
            let _ = tracked.clone().await;
            PENDING.with_borrow_mut(|pending| pending.retain(|entry| !entry.done.same(&tracked)));
        });
    }
    done
}

/// Bounded wait for every tree termination started by this process, including
/// ones started while waiting. A process about to exit (or release a lock its
/// successor needs) calls this so SIGTERM and SIGKILL escalation are delivered
/// rather than abandoned. Kills still pending at the deadline are expired: once
/// this returns, none of them sends another signal. The original waits 5000 ms.
pub async fn settle_process_tree_kills(timeout_ms: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let pending: Vec<_> = PENDING.with_borrow(|pending| pending.iter().map(|entry| entry.done.clone()).collect());
        if pending.is_empty() || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::select! {
            biased;
            _ = join_all(pending) => tb_js::next_turn().await,
            () = tokio::time::sleep_until(deadline) => {}
        }
    }
    let expiring: Vec<_> = PENDING.with_borrow(|pending| pending.iter().map(|entry| entry.expire.clone()).collect());
    for expire in expiring {
        expire.resolve(());
    }
}
