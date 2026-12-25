//! One client connection of the Bus server.
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use bytes::BytesMut;
use tb_js::{AbortController, Promise};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;

use super::message::{Body, Head, Malformed, take_head};
use super::{Answer, MAX_BODY_BYTES, Server};

/// `keepAliveTimeout` with its buffer: how long a client may stay silent after
/// an answer.
const KEEP_ALIVE: Duration = Duration::from_millis(5_000 + 1_000);
const HEADERS_TIMEOUT: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
const TIMEOUT_CHECKS: Duration = Duration::from_secs(30);

/// Input that arrives while an answer is being prepared is kept up to here.
const READ_AHEAD: usize = 64 * 1024;

const REQUEST_TIMED_OUT: &[u8] = b"HTTP/1.1 408 Request Timeout\r\nConnection: close\r\n\r\n";

#[derive(Default)]
pub struct Connection {
    /// Between two requests, with nothing left to send.
    idle: Cell<bool>,
}

impl Connection {
    pub fn is_idle(&self) -> bool {
        self.idle.get()
    }
}

/// Why a connection ends without an answer to its request.
enum End {
    /// Nothing more to say.
    Gone,
    Malformed(&'static [u8]),
}

impl From<Malformed> for End {
    fn from(error: Malformed) -> Self {
        Self::Malformed(error.response())
    }
}

impl From<std::io::Error> for End {
    fn from(_: std::io::Error) -> Self {
        Self::Gone
    }
}

/// The original's `finally` for a connection that ends in any way.
struct Registered(Rc<Server>, u64);

impl Drop for Registered {
    fn drop(&mut self) {
        let removed = self.0.connections.borrow_mut().remove(&self.1);
        drop(removed);
        self.0.connection_closed.notify_waiters();
    }
}

/// Only an unfinished response losing its connection cancels execution.
struct Execution {
    controller: AbortController,
    answered: bool,
}

impl Drop for Execution {
    fn drop(&mut self) {
        if !self.answered {
            self.controller.abort();
        }
    }
}

struct Session {
    server: Rc<Server>,
    connection: Rc<Connection>,
    stream: TcpStream,
    buffer: BytesMut,
    /// When the current request began, for the limits of a slow client.
    started: Instant,
    /// Set after an answer, until the next request.
    kept_alive: bool,
}

impl Connection {
    pub async fn serve(self: Rc<Self>, server: Rc<Server>, id: u64, stream: TcpStream) {
        let _registered = Registered(server.clone(), id);
        let _ = stream.set_nodelay(true);
        let mut session = Session { server, connection: self, stream, buffer: BytesMut::with_capacity(8 * 1024), started: Instant::now(), kept_alive: false };
        if let Err(End::Malformed(response)) = session.run().await {
            let _ = session.stream.write_all(response).await;
        }
        let _ = session.stream.shutdown().await;
    }
}

impl Session {
    async fn run(&mut self) -> Result<(), End> {
        while let Some(head) = self.head().await? {
            if !self.request(head).await? {
                break;
            }
            self.connection.idle.set(self.buffer.is_empty());
            self.started = Instant::now();
        }
        Ok(())
    }

    /// Node only looks for overdue requests from time to time.
    fn deadline(&self, limit: Duration) -> Instant {
        let since = self.server.listening_since.get().unwrap_or(self.started);
        let elapsed = (self.started + limit).saturating_duration_since(since);
        since + TIMEOUT_CHECKS * u32::try_from(elapsed.as_nanos().div_ceil(TIMEOUT_CHECKS.as_nanos())).unwrap_or(u32::MAX)
    }

    /// Reads more input into the buffer. `false`: the client has closed.
    async fn read(&mut self, limit: Duration) -> Result<bool, End> {
        let deadline = (!self.connection.is_idle()).then(|| self.deadline(limit));
        let silence = self.kept_alive.then(|| Instant::now() + KEEP_ALIVE);
        let until = [deadline, silence].into_iter().flatten().min();
        let read = self.stream.read_buf(&mut self.buffer);
        let count = match until {
            None => read.await?,
            Some(until) => match tokio::time::timeout_at(until, read).await {
                Ok(count) => count?,
                Err(_) if silence == Some(until) => return Err(End::Gone),
                Err(_) => return Err(End::Malformed(REQUEST_TIMED_OUT)),
            },
        };
        if count > 0 && self.connection.idle.replace(false) {
            self.started = Instant::now();
        }
        Ok(count > 0)
    }

    /// `None`: the client has closed the connection between two requests.
    async fn head(&mut self) -> Result<Option<Head>, End> {
        loop {
            if let Some(head) = take_head(&mut self.buffer)? {
                self.kept_alive = false;
                return Ok(Some(head));
            }
            if !self.read(HEADERS_TIMEOUT).await? {
                return if self.buffer.is_empty() { Ok(None) } else { Err(Malformed::BadRequest.into()) };
            }
        }
    }

    /// Answers one request. `false`: it was the last of its connection.
    async fn request(&mut self, mut head: Head) -> Result<bool, End> {
        if head.method == "CONNECT" {
            return Err(End::Gone);
        }
        if head.is_http_1_1 {
            if !head.has_host {
                self.stream.write_all(&empty_response("400 Bad Request", "Connection: close\r\n", "", head.method)).await?;
                return Ok(false);
            }
            if let Some(expect) = &head.expect {
                if !tb_js::re!(r"(?:^|\W)100-continue(?:$|\W)", "i").test(expect) {
                    let connection = connection_header(head.keep_alive);
                    self.stream.write_all(&empty_response("417 Expectation Failed", "", connection, head.method)).await?;
                    return self.finish_body(&mut head).await;
                }
                self.stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
            }
        }
        match (head.method, head.url.as_str()) {
            ("POST", "/api/talk") => self.talk(head).await,
            (method, url) => {
                let answer = if method == "GET" && url == "/api/health" { self.server.health() } else { Server::not_found() };
                self.respond(&head, &answer).await?;
                self.finish_body(&mut head).await
            }
        }
    }

    async fn talk(&mut self, mut head: Head) -> Result<bool, End> {
        let mut body = Vec::new();
        loop {
            while let Some(part) = head.body.take(&mut self.buffer)? {
                if body.len() + part.len() > MAX_BODY_BYTES {
                    // Flush the 413 fully before tearing down the request. Destroying the
                    // socket immediately races the response write, so the client often saw
                    // ECONNRESET (a retryable transport error) instead of the non-retryable
                    // request_too_large body. The rest of the request is read afterwards.
                    self.respond(&head, &self.server.too_large()).await?;
                    return self.finish_body(&mut head).await;
                }
                body.extend_from_slice(&part);
            }
            if head.body.is_done() {
                break;
            }
            if !self.read(REQUEST_TIMEOUT).await? {
                return Err(Malformed::BadRequest.into());
            }
        }
        let controller = AbortController::new();
        let mut execution = Execution { controller: controller.clone(), answered: false };
        // On its own, because a handler goes on after its caller has gone.
        let work = self.server.clone().talk(body, head.authorization.take(), controller.signal());
        let answer = Promise::start(async move { Ok(work.await.map(Rc::new)) });
        let answer = loop {
            tokio::select! {
                biased;
                answer = answer.clone() => break answer,
                read = self.stream.read_buf(&mut self.buffer), if self.buffer.len() < READ_AHEAD => {
                    // Whoever ends the connection no longer waits for an answer.
                    if read? == 0 {
                        return Err(End::Gone);
                    }
                }
            }
        };
        let Ok(Some(answer)) = answer else { return Err(End::Gone) };
        execution.answered = true;
        self.respond(&head, &answer).await?;
        Ok(head.keep_alive)
    }

    async fn respond(&mut self, head: &Head, answer: &Answer) -> Result<(), End> {
        let reason = match answer.status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            413 => "Payload Too Large",
            429 => "Too Many Requests",
            503 => "Service Unavailable",
            _ => "Internal Server Error",
        };
        let mut response = format!(
            "HTTP/1.1 {} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{}{}\r\n",
            answer.status,
            answer.body.len(),
            date_header(),
            connection_header(head.keep_alive),
        );
        if head.method != "HEAD" {
            response.push_str(&answer.body);
        }
        self.kept_alive = head.keep_alive;
        Ok(self.stream.write_all(response.as_bytes()).await?)
    }

    /// Reads what is left of a request that has already been answered.
    async fn finish_body(&mut self, head: &mut Head) -> Result<bool, End> {
        if !head.keep_alive {
            return Ok(false);
        }
        self.kept_alive = true;
        loop {
            while head.body.take(&mut self.buffer)?.is_some() {}
            if matches!(head.body, Body::Done) {
                return Ok(true);
            }
            if !self.read(REQUEST_TIMEOUT).await? {
                return Err(Malformed::BadRequest.into());
            }
        }
    }
}

fn date_header() -> String {
    format!("Date: {} GMT\r\n", chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S"))
}

fn connection_header(keep_alive: bool) -> &'static str {
    if keep_alive { "Connection: keep-alive\r\nKeep-Alive: timeout=5\r\n" } else { "Connection: close\r\n" }
}

/// An answer without a body, as `response.end()` writes it.
fn empty_response(status: &str, before: &str, after: &str, method: &str) -> Vec<u8> {
    let end = if method == "HEAD" { "\r\n" } else { "Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n" };
    format!("HTTP/1.1 {status}\r\n{before}{}{after}{end}", date_header()).into_bytes()
}
