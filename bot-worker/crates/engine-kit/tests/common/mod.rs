//! Shared by the test files; each uses a part of it.
#![allow(dead_code, reason = "every test file uses a part of it")]
use std::cell::RefCell;
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tb_js::{Value, json};

/// Runs a test on one thread, like the worker.
pub fn run<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async { tokio::time::timeout(Duration::from_secs(60), work).await.expect("the test hangs") })
}

/// Runs a test with a clock that jumps to the next timer when nothing else
/// happens.
pub fn run_paused<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

/// `vi.advanceTimersByTimeAsync(ms)`
pub async fn advance(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
    settle().await;
}

/// Lets everything that is ready run.
pub async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

/// A list that listeners append to.
#[derive(Clone, Default)]
pub struct Log(Rc<RefCell<Vec<String>>>);

impl Log {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn add(&self, entry: impl Into<String>) {
        self.0.borrow_mut().push(entry.into());
    }
    pub fn all(&self) -> Vec<String> {
        self.0.borrow().clone()
    }
}

/// A directory under the system's temporary one, removed at the end.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("tb-kit-{name}-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&path).unwrap();
        Self(std::fs::canonicalize(path).map(tb_js::path::plain).unwrap())
    }
    pub fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
    pub fn text(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
    pub fn write(&self, name: &str, content: impl AsRef<[u8]>) -> String {
        let path = self.path(name);
        std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }
    #[cfg(unix)]
    pub fn script(&self, name: &str, content: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = self.write(name, content);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
pub fn alive(pid: u32) -> bool {
    tb_engine_kit::child::kill_pid(pid, None).is_ok()
}

pub async fn until(mut check: impl FnMut() -> bool, ms: u64) -> bool {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    check()
}

/// The recorded results of the TypeScript original.
pub fn vectors(name: &str) -> Value {
    let path = format!("{}/../../vectors/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    tb_js::json::parse(&text).unwrap()
}

/// Compares with a recorded value and reports every difference at the end.
#[derive(Default)]
pub struct Check {
    count: usize,
    failures: Vec<String>,
}

impl Check {
    pub fn same(&mut self, label: &str, actual: Value, expected: &Value) {
        self.count += 1;
        let (actual, expected) = (tb_js::json::stringify(&actual), tb_js::json::stringify(expected));
        if actual != expected {
            self.failures.push(format!("{label}\n  rust: {actual}\n  node: {expected}"));
        }
    }
    pub fn finish(self, at_least: usize) {
        assert!(self.count >= at_least, "only {} cases were compared", self.count);
        let shown = self.failures.iter().take(20).cloned().collect::<Vec<_>>().join("\n");
        assert!(self.failures.is_empty(), "{} of {} differ:\n{shown}", self.failures.len(), self.count);
    }
}

/// `undefined` is recorded as `{ "$undefined": true }`.
pub fn undefined() -> Value {
    json!({ "$undefined": true })
}

pub fn or_undefined<T: Into<Value>>(value: Option<T>) -> Value {
    value.map_or_else(undefined, Into::into)
}
