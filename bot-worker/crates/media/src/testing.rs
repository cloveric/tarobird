//! Shared by the unit tests.
use std::future::Future;

/// Runs a test on one thread, like the worker.
pub fn local<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work)
}

/// Waits until something has happened, for at most five seconds.
#[track_caller]
pub fn until(condition: impl Fn() -> bool) -> impl Future<Output = ()> {
    let place = std::panic::Location::caller();
    async move {
        for _ in 0..1000 {
            if condition() {
                return;
            }
            tb_js::time::sleep(5).await;
        }
        panic!("nothing happened, waited at {place}");
    }
}

/// A new private directory, removed when dropped.
pub struct Temp(pub String);

impl Temp {
    pub fn new() -> Self {
        let path = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("tb-media-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path.to_string_lossy().into_owned())
    }
    pub fn path(&self, name: &str) -> String {
        tb_js::path::join(&[&self.0, name])
    }
    pub fn write(&self, name: &str, data: impl AsRef<[u8]>) -> String {
        let path = self.path(name);
        std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(&path, data).unwrap();
        path
    }
    /// A shell script that stands in for a program.
    #[cfg(unix)]
    pub fn script(&self, name: &str, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = self.write(name, format!("#!/bin/sh\n{body}\n"));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An HTTP server for one test; it ends with the test.
pub struct Server {
    pub port: u16,
    pub requests: std::rc::Rc<std::cell::RefCell<Vec<Request>>>,
}

#[derive(Clone, Debug, Default)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub content_type: String,
    pub body: String,
}

impl Request {
    /// The recording that a service is asked to transcribe.
    #[cfg(unix)]
    pub fn file(&self) -> String {
        use tb_js::json::ValueExt;
        tb_js::json::parse(&self.body).ok().and_then(|body| body.str_prop("path").map(str::to_owned)).unwrap_or_default()
    }
}

#[derive(Clone, Default)]
pub struct Reply {
    pub status: u16,
    pub text: String,
    pub location: Option<String>,
    pub delay_ms: u64,
}

impl Reply {
    pub fn text(status: u16, text: impl Into<String>) -> Self {
        Self { status, text: text.into(), ..Self::default() }
    }
    /// Closes the connection without an answer.
    pub fn drop() -> Self {
        Self::default()
    }
    pub fn hang() -> Self {
        Self { delay_ms: 60_000, ..Self::default() }
    }
}

impl Server {
    pub async fn start(answer: impl Fn(&Request) -> Reply + 'static) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = std::rc::Rc::<std::cell::RefCell<Vec<Request>>>::default();
        let (answer, seen) = (std::rc::Rc::new(answer), requests.clone());
        tokio::task::spawn_local(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::task::spawn_local(serve(stream, answer.clone(), seen.clone()));
            }
        });
        Self { port, requests }
    }
    #[cfg(unix)]
    pub fn files(&self) -> Vec<String> {
        self.requests.borrow().iter().filter(|request| request.method == "POST").map(Request::file).collect()
    }
}

async fn serve(mut stream: tokio::net::TcpStream, answer: std::rc::Rc<impl Fn(&Request) -> Reply>, seen: std::rc::Rc<std::cell::RefCell<Vec<Request>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut data = Vec::new();
    let request = loop {
        if stream.read_buf(&mut data).await.unwrap_or(0) == 0 {
            return;
        }
        let text = String::from_utf8_lossy(&data);
        let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
        let header = |name: &str| {
            head.lines().find_map(|line| line.split_once(": ").filter(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.to_owned()))
        };
        if body.len() < header("content-length").map_or(0, |length| length.parse().unwrap()) {
            continue;
        }
        let mut start = head.split(' ').map(str::to_owned);
        let (method, path) = (start.next().unwrap(), start.next().unwrap());
        break Request { method, path, content_type: header("content-type").unwrap_or_default(), body: body.to_owned() };
    };
    let reply = answer(&request);
    seen.borrow_mut().push(request);
    tb_js::time::sleep(reply.delay_ms).await;
    if reply.status > 0 {
        let location = reply.location.map(|to| format!("Location: {to}\r\n")).unwrap_or_default();
        let head = format!("HTTP/1.1 {} X\r\nContent-Length: {}\r\n{location}Connection: close\r\n\r\n", reply.status, reply.text.len());
        let _ = stream.write_all((head + &reply.text).as_bytes()).await;
    }
}
