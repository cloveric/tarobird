//! The small HTTP server on 127.0.0.1 that receives hook events
//! (`node:http` in the original). One request per connection.
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use tb_js::promise::LocalFuture;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, bail};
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
    closing: AbortSignal,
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
        // Shutdown cancels incomplete requests and the post-response linger.
        // Accepted events are drained separately by the relay.
        let count = self.closing.race(async { self.reader.read(&mut buffer).await.map_err(|error| JsError::new(error.to_string())) }).await?;
        self.rest.extend_from_slice(&buffer[..count]);
        Ok(count > 0)
    }

    async fn line(&mut self) -> Res<String> {
        loop {
            if let Some(end) = self.rest.windows(2).position(|pair| pair == b"\r\n") {
                if end > MAX_HEADER_BYTES {
                    bail!("Parse Error: Header overflow");
                }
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
        let length = self.header("content-length");
        if let Some(encoding) = self.header("transfer-encoding") {
            if !encoding.eq_ignore_ascii_case("chunked") || length.is_some() {
                bail!("Parse Error: Invalid transfer encoding");
            }
            loop {
                let line = self.line().await?;
                let size = line.split(';').next().unwrap_or_default().trim();
                if !size.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    bail!("Parse Error: Invalid character in chunk size");
                }
                let Ok(size) = usize::from_str_radix(size, 16) else { bail!("Parse Error: Invalid character in chunk size") };
                if size == 0 {
                    let mut trailers = 0;
                    loop {
                        let line = self.line().await?;
                        if line.is_empty() {
                            return Ok(body);
                        }
                        trailers += line.len() + 2;
                        if trailers > MAX_HEADER_BYTES {
                            bail!("Parse Error: Header overflow");
                        }
                    }
                }
                if size > limit.saturating_sub(body.len()) {
                    bail!("{too_long}");
                }
                self.take(size, &mut body).await?;
                if !self.line().await?.is_empty() {
                    bail!("Parse Error: Invalid chunk terminator");
                }
            }
        }
        let length = match length {
            None => 0,
            Some(value) if value.bytes().all(|byte| byte.is_ascii_digit()) => {
                value.parse::<usize>().map_err(|_| JsError::new("Parse Error: Invalid Content-Length"))?
            }
            Some(_) => bail!("Parse Error: Invalid Content-Length"),
        };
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
    closing: AbortController,
    drained: Deferred<()>,
}

/// Counts a connection until its task ends, however it ends.
struct Connection(Rc<State>);

impl Drop for Connection {
    fn drop(&mut self) {
        self.0.open.set(self.0.open.get() - 1);
        if self.0.open.get() == 0 {
            self.0.drained.resolve(());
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
        // Count the listener too. Aborting its task only schedules a drop.
        let state = Rc::new(State { open: Cell::new(1), closing: AbortController::new(), drained: Deferred::new() });
        let shared = state.clone();
        let listener_guard = Connection(state.clone());
        let accepting = tokio::task::spawn_local(async move {
            let _listener_guard = listener_guard;
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        shared.open.set(shared.open.get() + 1);
                        let connection = Connection(shared.clone());
                        let handler = handler.clone();
                        tb_js::spawn(async move {
                            serve(stream, handler, connection.0.closing.signal()).await;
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
        self.state.closing.abort();
        let _ = self.state.drained.promise().await;
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.accepting.abort();
        self.state.closing.abort();
    }
}

async fn read_head(reader: OwnedReadHalf, closing: AbortSignal) -> Res<Request> {
    let mut request = Request { method: String::new(), url: String::new(), headers: Vec::new(), reader, closing, rest: Vec::new() };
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

async fn serve(stream: TcpStream, handler: Handler, closing: AbortSignal) {
    let (reader, mut writer) = stream.into_split();
    // A broken request is a `clientError`: the connection is dropped.
    let Ok(Ok(mut request)) = tokio::time::timeout(HEADERS_TIMEOUT, read_head(reader, closing)).await else { return };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn local(test: impl Future<Output = ()>) {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, test);
    }

    #[test]
    fn accepts_chunks_up_to_the_remaining_budget() {
        local(async {
            for (limit, accepted) in [(5, true), (4, false)] {
                let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
                let (peer, _) = listener.accept().await.unwrap();
                client.write_all(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n3;ext=x\r\ncde\r\n0\r\n\r\n").await.unwrap();
                let mut request = read_head(peer.into_split().0, AbortController::new().signal()).await.unwrap();
                let result = request.body(limit, "too long").await;
                if accepted {
                    assert_eq!(result.unwrap(), b"abcde");
                } else {
                    assert_eq!(result.unwrap_err().message(), "too long");
                }
            }
        });
    }

    #[test]
    fn concurrent_close_releases_the_listener_and_idle_connections() {
        local(async {
            let server = Server::listen(Rc::new(|_| Box::pin(async { Answer::new(202, "ok") }))).await.unwrap();
            let address = ("127.0.0.1", server.port);
            let _idle = TcpStream::connect(address).await.unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                while server.state.open.get() < 2 {
                    tokio::task::yield_now().await;
                }
                tokio::join!(server.close(), server.close());
                server.close().await;
            })
            .await
            .unwrap();
            assert_eq!(server.state.open.get(), 0);
            assert!(TcpStream::connect(address).await.is_err());
        });
    }

    async fn body(request: &str) -> Res<Vec<u8>> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        client.write_all(format!("POST / HTTP/1.1\r\n{request}").as_bytes()).await.unwrap();
        client.shutdown().await.unwrap();
        read_head(peer.into_split().0, AbortController::new().signal()).await?.body(16, "too long").await
    }

    #[test]
    fn bounds_the_combined_chunk_trailers() {
        local(async {
            let chunked = "Transfer-Encoding: chunked\r\n\r\n1\r\na\r\n0\r\n";
            let trailer = "X: a\r\n";
            assert_eq!(body(&format!("{chunked}{trailer}\r\n")).await.unwrap(), b"a");
            let many = trailer.repeat(MAX_HEADER_BYTES / 4 + 1);
            assert!(body(&format!("{chunked}{many}\r\n")).await.is_err());
        });
    }

    #[test]
    fn rejects_invalid_or_ambiguous_body_lengths() {
        local(async {
            assert!(body("\r\n").await.unwrap().is_empty());
            assert_eq!(body("Content-Length: 1\r\n\r\na").await.unwrap(), b"a");
            for length in ["", "-1", "+1", "x", "18446744073709551616", "1\r\nContent-Length: 1"] {
                assert!(body(&format!("Content-Length: {length}\r\n\r\na")).await.is_err(), "{length}");
            }
            assert!(body("Content-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n").await.is_err());
            assert!(body("Transfer-Encoding: chunked\r\n\r\n+1\r\na\r\n0\r\n\r\n").await.is_err());
        });
    }
}
