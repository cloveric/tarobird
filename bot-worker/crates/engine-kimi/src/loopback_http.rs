//! The small HTTP server on 127.0.0.1 that receives hook events
//! (`node:http` in the original). One request per connection.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_js::promise::LocalFuture;
use tb_js::{Deferred, JsError, Promise, Res, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::OwnedReadHalf;
use tokio::net::{TcpListener, TcpStream};

/// Node's `maxHeaderSize`, `headersTimeout`, `requestTimeout` and `keepAliveTimeout`.
const MAX_HEADER_BYTES: usize = 16 * 1024;
const HEADERS_TIMEOUT: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
const LINGER: Duration = Duration::from_secs(5);

pub struct Request {
    pub method: String,
    pub url: String,
    headers: Vec<(String, String)>,
    reader: OwnedReadHalf,
    /// Bytes received behind the headers.
    rest: Vec<u8>,
}

impl Request {
    /// Repeated headers are joined, as Node does.
    pub fn header(&self, name: &str) -> Option<String> {
        let found: Vec<&str> = self.headers.iter().filter(|(key, _)| key == name).map(|(_, value)| value.as_str()).collect();
        (!found.is_empty()).then(|| found.join(", "))
    }

    async fn fill(&mut self) -> Res<bool> {
        let mut buffer = [0; 16 * 1024];
        let count = self.reader.read(&mut buffer).await.map_err(|error| JsError::new(error.to_string()))?;
        self.rest.extend_from_slice(&buffer[..count]);
        Ok(count > 0)
    }

    async fn line(&mut self) -> Res<String> {
        loop {
            if let Some(end) = self.rest.windows(2).position(|pair| pair == b"\r\n") {
                let line = String::from_utf8_lossy(&self.rest[..end]).into_owned();
                self.rest.drain(..end + 2);
                return Ok(line);
            }
            if self.rest.len() > MAX_HEADER_BYTES || !self.fill().await? {
                bail!("aborted");
            }
        }
    }

    async fn take(&mut self, count: usize, body: &mut Vec<u8>) -> Res {
        let mut missing = count;
        while missing > 0 {
            if self.rest.is_empty() && !self.fill().await? {
                bail!("aborted");
            }
            let part = missing.min(self.rest.len());
            body.extend(self.rest.drain(..part));
            missing -= part;
        }
        Ok(())
    }

    /// The whole body, or an error as soon as it is longer than `limit`.
    pub async fn body(&mut self, limit: usize, too_long: &str) -> Res<Vec<u8>> {
        let mut body = Vec::new();
        if self.header("transfer-encoding").is_some_and(|value| value.to_ascii_lowercase().ends_with("chunked")) {
            loop {
                let line = self.line().await?;
                let size = line.split(';').next().unwrap_or_default().trim();
                let Ok(size) = usize::from_str_radix(size, 16) else { bail!("Parse Error: Invalid character in chunk size") };
                if size == 0 {
                    while !self.line().await?.is_empty() {}
                    return Ok(body);
                }
                if body.len() + size > limit {
                    bail!("{too_long}");
                }
                self.take(size, &mut body).await?;
                self.line().await?;
            }
        }
        let length = self.header("content-length").and_then(|value| value.parse::<usize>().ok()).unwrap_or(0);
        if length > limit {
            bail!("{too_long}");
        }
        self.take(length, &mut body).await?;
        Ok(body)
    }
}

pub struct Answer {
    pub status: u16,
    pub text: &'static str,
    /// Runs when the answer is on its way.
    pub then: Option<Box<dyn FnOnce()>>,
}

impl Answer {
    pub fn new(status: u16, text: &'static str) -> Self {
        Self { status, text, then: None }
    }

    fn message(&self) -> String {
        let reason = match self.status {
            202 => "Accepted",
            400 => "Bad Request",
            403 => "Forbidden",
            404 => "Not Found",
            413 => "Payload Too Large",
            422 => "Unprocessable Entity",
            _ => "Service Unavailable",
        };
        format!(
            "HTTP/1.1 {} {reason}\r\ncontent-type: text/plain; charset=utf-8\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
            self.status,
            self.text.len(),
            self.text
        )
    }
}

pub type Handler = Rc<dyn for<'a> Fn(&'a mut Request) -> LocalFuture<'a, Answer>>;

struct State {
    open: Cell<usize>,
    /// Set once the server no longer accepts connections.
    closed: RefCell<Option<Deferred<()>>>,
}

/// Counts a connection until its task ends, however it ends.
struct Connection(Rc<State>);

impl Drop for Connection {
    fn drop(&mut self) {
        self.0.open.set(self.0.open.get() - 1);
        let waiting = self.0.closed.borrow().clone();
        if let Some(waiting) = waiting.filter(|_| self.0.open.get() == 0) {
            waiting.resolve(());
        }
    }
}

pub struct Server {
    pub port: u16,
    state: Rc<State>,
    accepting: tokio::task::AbortHandle,
}

impl Server {
    /// `server.listen(0, "127.0.0.1")`
    pub async fn listen(handler: Handler) -> Res<Self> {
        let failed = |error: std::io::Error| JsError::new(format!("listen {error}"));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(failed)?;
        let port = listener.local_addr().map_err(failed)?.port();
        let state = Rc::new(State { open: Cell::new(0), closed: RefCell::new(None) });
        let shared = state.clone();
        let accepting = tokio::task::spawn_local(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        shared.open.set(shared.open.get() + 1);
                        let connection = Connection(shared.clone());
                        let handler = handler.clone();
                        tb_js::spawn(async move {
                            serve(stream, handler).await;
                            drop(connection);
                        });
                    }
                    // Out of file handles, for example; the next attempt may work.
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        });
        Ok(Self { port, state, accepting: accepting.abort_handle() })
    }

    /// `server.close()`: no new connections, and waits for the open ones.
    pub async fn close(&self) {
        self.accepting.abort();
        let done = Deferred::new();
        *self.state.closed.borrow_mut() = Some(done.clone());
        if self.state.open.get() > 0 {
            let _ = done.promise().await;
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

async fn read_head(reader: OwnedReadHalf) -> Res<Request> {
    let mut request = Request { method: String::new(), url: String::new(), headers: Vec::new(), reader, rest: Vec::new() };
    let mut first = request.line().await?;
    // An empty line before the request is allowed.
    if first.is_empty() {
        first = request.line().await?;
    }
    let mut parts = first.split(' ');
    let (Some(method), Some(url), Some(version)) = (parts.next(), parts.next(), parts.next()) else { bail!("Parse Error") };
    if !version.starts_with("HTTP/1.") || method.is_empty() {
        bail!("Parse Error");
    }
    (request.method, request.url) = (method.to_owned(), url.to_owned());
    let mut size = 0;
    loop {
        let line = request.line().await?;
        if line.is_empty() {
            return Ok(request);
        }
        size += line.len();
        let Some((name, value)) = line.split_once(':') else { bail!("Parse Error") };
        if size > MAX_HEADER_BYTES {
            bail!("Parse Error: Header overflow");
        }
        request.headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
    }
}

async fn serve(stream: TcpStream, handler: Handler) {
    let (reader, mut writer) = stream.into_split();
    // A broken request is a `clientError`: the connection is dropped.
    let Ok(Ok(mut request)) = tokio::time::timeout(HEADERS_TIMEOUT, read_head(reader)).await else { return };
    if request.header("expect").is_some_and(|value| value.eq_ignore_ascii_case("100-continue")) {
        let _ = writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await;
    }
    // A request that never ends loses its connection.
    let Ok(answer) = tokio::time::timeout(REQUEST_TIMEOUT, handler(&mut request)).await else { return };
    let message = answer.message();
    let sent = Promise::start(async move {
        let _ = writer.write_all(message.as_bytes()).await;
        let _ = writer.shutdown().await;
        Ok(())
    });
    if let Some(then) = answer.then {
        then();
    }
    let _ = sent.await;
    // Lets the client read the answer before the connection is reset because
    // of a body nobody read.
    let _ = tokio::time::timeout(LINGER, async {
        while matches!(request.fill().await, Ok(true)) {
            request.rest.clear();
        }
    })
    .await;
}
