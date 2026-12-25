#![allow(dead_code, reason = "every test file uses a part of it")]
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

/// A directory of one test, removed with it.
pub struct Folder(PathBuf);

impl Folder {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!("tb-bus-{}", tb_js::hash::random_hex(8)));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    pub fn path(&self) -> String {
        self.0.to_str().unwrap().to_owned()
    }
    /// A state directory below it with this `config.json`.
    pub fn bot(&self, name: &str, config: &str) -> String {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("config.json"), config).unwrap();
        path.to_str().unwrap().to_owned()
    }
    pub fn write(&self, name: &str, text: &str) {
        std::fs::write(self.0.join(name), text).unwrap();
    }
    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap_or_default()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The one thread of the worker, for at most a minute.
pub fn run<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let local = tokio::task::LocalSet::new();
    local.block_on(&runtime, async { tokio::time::timeout(Duration::from_secs(60), work).await.expect("test timed out") })
}

/// Waits until something has happened that another task does.
pub async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("never happened: {what}");
}

/// What a scripted peer does with one task, once its request has been read.
pub type Talk = std::rc::Rc<dyn Fn(tokio::net::TcpStream) -> tb_js::promise::LocalFuture<'static, ()>>;

/// A peer of another version: answers the health check as it is told, and
/// everything else as scripted.
pub struct Peer {
    pub port: u16,
    pub requests: std::rc::Rc<std::cell::Cell<usize>>,
    pub healthy: std::rc::Rc<std::cell::Cell<bool>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub fn http(status: &str, body: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).into_bytes()
}

pub fn answer(bytes: Vec<u8>) -> Talk {
    use tokio::io::AsyncWriteExt;
    std::rc::Rc::new(move |mut stream| {
        let bytes = bytes.clone();
        Box::pin(async move {
            let _ = stream.write_all(&bytes).await;
            let _ = stream.shutdown().await;
        })
    })
}

pub async fn peer(name: &str, talk: Talk) -> Peer {
    use std::{cell::Cell, rc::Rc};
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (requests, healthy) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(true)));
    let (count, state, name) = (requests.clone(), healthy.clone(), name.to_owned());
    let task = tokio::task::spawn_local(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (talk, count, state, name) = (talk.clone(), count.clone(), state.clone(), name.clone());
            tokio::task::spawn_local(async move {
                let mut request = Vec::new();
                loop {
                    let text = String::from_utf8_lossy(&request).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let head = head.to_ascii_lowercase();
                        let length = head.split("content-length: ").nth(1).map_or(0, |rest| rest.split("\r\n").next().unwrap().parse().unwrap());
                        if body.len() >= length {
                            break;
                        }
                    }
                    let mut chunk = [0; 8192];
                    match stream.read(&mut chunk).await {
                        Ok(count @ 1..) => request.extend_from_slice(&chunk[..count]),
                        _ => return,
                    }
                }
                if request.starts_with(b"GET /api/health ") {
                    let status = if state.get() { "ok" } else { "busy" };
                    let code = if state.get() { "200 OK" } else { "503 Service Unavailable" };
                    answer(http(code, &format!(r#"{{"kind":"cc-telegram-bridge","instance":"{name}","status":"{status}","pid":1}}"#)))(stream).await;
                    return;
                }
                count.set(count.get() + 1);
                talk(stream).await;
            });
        }
    });
    Peer { port, requests, healthy, task }
}

/// A port that was free a moment ago.
pub async fn released_port() -> u16 {
    tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap().local_addr().unwrap().port()
}

/// The id of a process that has ended.
pub fn exited_pid() -> i64 {
    let mut child = std::process::Command::new("node").args(["-e", ""]).spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid.into()
}

type Turn = std::rc::Rc<dyn Fn(tb_core_api::TurnInput) -> tb_js::promise::LocalFuture<'static, tb_js::Res<tb_core_api::TurnResponse>>>;

/// A bridge whose turns are scripted. Every input is kept.
pub struct FakeBridge {
    pub turns: std::cell::RefCell<Vec<tb_core_api::TurnInput>>,
    script: Turn,
}

impl FakeBridge {
    pub fn new<F>(script: impl Fn(tb_core_api::TurnInput) -> F + 'static) -> std::rc::Rc<Self>
    where
        F: Future<Output = tb_js::Res<tb_core_api::TurnResponse>> + 'static,
    {
        std::rc::Rc::new(Self { turns: Default::default(), script: std::rc::Rc::new(move |input| Box::pin(script(input))) })
    }
    pub fn answering(text: &str) -> std::rc::Rc<Self> {
        let text = text.to_owned();
        Self::new(move |_| std::future::ready(Ok(reply(&text))))
    }
}

pub fn reply(text: &str) -> tb_core_api::TurnResponse {
    tb_engine_api::AdapterResponse { text: text.to_owned(), ..Default::default() }.into()
}

#[async_trait::async_trait(?Send)]
impl tb_core_api::CoreBridge for FakeBridge {
    async fn handle_authorized_message(&self, input: tb_core_api::TurnInput) -> tb_js::Res<tb_core_api::TurnResponse> {
        self.turns.borrow_mut().push(input.clone());
        (self.script)(input).await
    }
}

/// The lines of a log in a state directory.
pub fn log(state_dir: &str, name: &str) -> Vec<tb_js::Value> {
    let text = std::fs::read_to_string(format!("{state_dir}/{name}.log.jsonl")).unwrap_or_default();
    text.lines().map(|line| tb_js::json::parse(line).unwrap()).collect()
}
