//! Shared by the test files; each uses a part of it.
#![allow(dead_code, reason = "every test file uses a part of it")]
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tb_js::Value;
use tb_js::json::{parse, stringify};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Runs a test on one thread, like the worker.
pub fn run<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async { tokio::time::timeout(Duration::from_secs(60), work).await.expect("the test hangs") })
}

pub async fn pass(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

pub async fn until(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < deadline, "Condition was not met in time");
        pass(1).await;
    }
}

/// A directory under the system's temporary one, removed at the end.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!("tb-kimi-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
    pub fn text(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
    pub fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
    pub fn write(&self, name: &str, content: impl AsRef<[u8]>) -> String {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path.to_string_lossy().into_owned()
    }
    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The recorded results of the TypeScript original.
pub fn vectors() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../vectors/kimi.json");
    parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Compares with recorded values and reports every difference at the end.
#[derive(Default)]
pub struct Check {
    count: usize,
    failures: Vec<String>,
}

impl Check {
    pub fn same(&mut self, label: &str, actual: &Value, expected: &Value) {
        self.count += 1;
        let (actual, expected) = (stringify(actual), stringify(expected));
        if actual != expected {
            self.failures.push(format!("{label}\n  rust: {actual}\n  node: {expected}"));
        }
    }
    pub fn finish(self, at_least: usize) {
        assert!(self.count >= at_least, "only {} cases were compared", self.count);
        let shown = self.failures.iter().take(12).cloned().collect::<Vec<_>>().join("\n");
        assert!(self.failures.is_empty(), "{} of {} differ:\n{shown}", self.failures.len(), self.count);
    }
}

/// The status of a POST with a JSON body.
pub async fn post(url: &str, token: Option<&str>, body: &Value) -> u16 {
    let (host, route) = url.strip_prefix("http://").and_then(|rest| rest.split_once('/')).unwrap();
    let mut socket = tokio::net::TcpStream::connect(host).await.unwrap();
    let body = stringify(body);
    let token = token.map(|token| format!("x-tarocub-kimi-hook-token: {token}\r\n")).unwrap_or_default();
    let head = format!("POST /{route} HTTP/1.1\r\nhost: {host}\r\ncontent-type: application/json\r\n{token}content-length: {}\r\n\r\n", body.len());
    socket.write_all((head + &body).as_bytes()).await.unwrap();
    let mut answer = String::new();
    socket.read_to_string(&mut answer).await.unwrap();
    answer.split(' ').nth(1).unwrap().parse().unwrap()
}
