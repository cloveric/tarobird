//! Helpers for the tests inside this crate.
use std::future::Future;

pub struct Temp(String);

impl Temp {
    pub fn path(&self) -> &str {
        &self.0
    }
    pub fn join(&self, name: &str) -> String {
        tb_js::path::join(&[&self.0, name])
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn temp(name: &str) -> Temp {
    let path = tb_js::path::join(&[&tb_js::path::tmp(), &format!("tb-state-{name}-{}", tb_js::hash::uuid())]);
    std::fs::create_dir_all(&path).unwrap();
    // macOS keeps its temporary directory behind a symlink.
    Temp(std::fs::canonicalize(&path).map(tb_js::path::plain).unwrap().to_string_lossy().into_owned())
}

/// Runs a test the way the worker runs: one thread with a local task set.
pub fn local<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

pub async fn sleep(ms: u64) {
    tb_js::time::sleep(ms).await;
}

/// The names in a directory, or none when it does not exist.
pub fn list(path: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(path) else { return Vec::new() };
    let mut names: Vec<String> = entries.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// The pid of a process that has already ended.
pub fn dead_pid() -> i64 {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap()).arg("--list").stdout(std::process::Stdio::null()).spawn().unwrap();
    child.wait().unwrap();
    i64::from(child.id())
}

/// Holds the first operation of a kind on matching paths until released.
pub struct Gate {
    started: tb_js::Deferred<()>,
    release: tb_js::Deferred<()>,
    _hook: crate::files::faults::Installed,
}

impl Gate {
    pub fn new(op: crate::files::Op, wanted: impl Fn(&str) -> bool + 'static) -> Self {
        let (started, release, used) = (tb_js::Deferred::new(), tb_js::Deferred::new(), std::cell::Cell::new(false));
        let (signal, wait) = (started.clone(), release.promise());
        let hook = crate::files::faults::install(move |seen, path| {
            (seen == op && wanted(path) && !used.replace(true)).then(|| {
                signal.resolve(());
                let wait = wait.clone();
                Box::pin(async move { wait.await.err() }) as tb_js::promise::LocalFuture<'static, _>
            })
        });
        Self { started, release, _hook: hook }
    }
    pub async fn reached(&self) {
        self.started.promise().await.unwrap();
    }
    pub fn open(&self) {
        self.release.resolve(());
    }
}
