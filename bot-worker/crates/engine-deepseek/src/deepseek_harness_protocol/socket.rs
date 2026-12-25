//! A WebSocket to the harness with the events of the `ws` package: one of
//! `open` or `error` first, `close` always last.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tb_js::{Deferred, JsError, Res};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::client_async_with_config;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::tungstenite::http::{HeaderValue, header::COOKIE};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error, Message};
use url::Url;

/// The limit of `ws` for one message.
const MAX_PAYLOAD: usize = 100 * 1024 * 1024;
const CLOSE_MS: u64 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Connecting,
    Open,
    Closing,
    Closed,
}

pub enum SocketFailure {
    Error(JsError),
    /// The server answered the upgrade with an ordinary HTTP status.
    UnexpectedResponse(u16),
}

pub enum SocketEvent {
    Open,
    Message(String),
    Failed(SocketFailure),
    Close,
}

type Handler = Box<dyn Fn(SocketEvent)>;

struct Inner {
    state: Cell<State>,
    outgoing: mpsc::UnboundedSender<Message>,
    terminated: Notify,
    closed: Deferred<()>,
    handler: RefCell<Option<Handler>>,
}

#[derive(Clone)]
pub struct Socket(Rc<Inner>);

impl Socket {
    /// Starts connecting. Events never arrive before this returns.
    pub fn open(url: Url, cookie: Option<&str>, handler: impl Fn(SocketEvent) + 'static) -> Self {
        let (outgoing, queue) = mpsc::unbounded_channel();
        let socket = Self(Rc::new(Inner {
            state: Cell::new(State::Connecting),
            outgoing,
            terminated: Notify::new(),
            closed: Deferred::new(),
            handler: RefCell::new(Some(Box::new(handler))),
        }));
        let (running, cookie) = (socket.clone(), cookie.map(str::to_owned));
        tb_js::spawn(async move {
            tb_js::next_turn().await;
            if let Err(failure) = running.run(&url, cookie.as_deref(), queue).await {
                running.0.state.set(State::Closing);
                running.emit(SocketEvent::Failed(failure));
            }
            running.0.state.set(State::Closed);
            running.0.closed.resolve(());
            running.emit(SocketEvent::Close);
            // The handler holds the client, which holds this socket.
            let handler = running.0.handler.borrow_mut().take();
            drop(handler);
        });
        socket
    }

    fn emit(&self, event: SocketEvent) {
        if let Some(handler) = &*self.0.handler.borrow() {
            handler(event);
        }
    }

    pub fn is_open(&self) -> bool {
        self.0.state.get() == State::Open
    }

    /// Queues a message on an open socket.
    pub fn send(&self, text: String) {
        if self.is_open() {
            let _ = self.0.outgoing.send(Message::text(text));
        }
    }

    /// Ends the connection without a closing handshake.
    fn terminate(&self) {
        if self.0.state.get() != State::Closed {
            self.0.state.set(State::Closing);
            self.0.terminated.notify_one();
        }
    }

    /// Closes the connection, waiting a moment for the other side to agree.
    pub async fn close(&self) {
        match self.0.state.get() {
            State::Closed => return,
            State::Connecting => self.terminate(),
            State::Open => {
                self.0.state.set(State::Closing);
                let _ = self.0.outgoing.send(Message::Close(None));
            }
            State::Closing => {}
        }
        if tokio::time::timeout(Duration::from_millis(CLOSE_MS), self.0.closed.promise()).await.is_err() {
            self.terminate();
        }
    }

    async fn connect(url: &Url, cookie: Option<&str>) -> Result<tokio_tungstenite::WebSocketStream<TcpStream>, SocketFailure> {
        let failed = |message: String| SocketFailure::Error(JsError::new(message));
        let mut request = url.as_str().into_client_request().map_err(|error| failed(error.to_string()))?;
        if let Some(cookie) = cookie {
            let value = HeaderValue::from_str(cookie).map_err(|_| failed("Invalid character in header content [\"cookie\"]".to_owned()))?;
            request.headers_mut().insert(COOKIE, value);
        }
        let (host, port) = (url.host_str().unwrap_or_default().trim_matches(['[', ']']), url.port_or_known_default().unwrap_or(80));
        let stream = TcpStream::connect((host, port)).await.map_err(|error| SocketFailure::Error(connect_error(&error, host, port)))?;
        // Requests must not wait for the previous packet's acknowledgement.
        let _ = stream.set_nodelay(true);
        let config = WebSocketConfig::default().max_message_size(Some(MAX_PAYLOAD)).max_frame_size(Some(MAX_PAYLOAD)).write_buffer_size(0);
        match client_async_with_config(request, stream, Some(config)).await {
            Ok((stream, _)) => Ok(stream),
            Err(Error::Http(response)) => Err(SocketFailure::UnexpectedResponse(response.status().as_u16())),
            Err(Error::Io(_) | Error::ConnectionClosed | Error::AlreadyClosed | Error::Protocol(ProtocolError::HandshakeIncomplete)) => {
                Err(SocketFailure::Error(JsError::new("socket hang up").with_code("ECONNRESET")))
            }
            Err(error) => Err(failed(error.to_string())),
        }
    }

    async fn run(&self, url: &Url, cookie: Option<&str>, mut queue: mpsc::UnboundedReceiver<Message>) -> Result<(), SocketFailure> {
        let stream = tokio::select! {
            biased;
            () = self.0.terminated.notified() => {
                return Err(SocketFailure::Error(JsError::new("WebSocket was closed before the connection was established")));
            }
            stream = Self::connect(url, cookie) => stream?,
        };
        if self.0.state.get() == State::Connecting {
            self.0.state.set(State::Open);
            self.emit(SocketEvent::Open);
        }
        let (mut sink, mut incoming) = stream.split();
        let writing = async {
            while let Some(message) = queue.recv().await {
                if sink.send(message).await.is_err() {
                    break;
                }
            }
            // A lost connection is reported by the reading side.
            std::future::pending::<()>().await;
        };
        let reading = async {
            loop {
                match incoming.next().await {
                    None | Some(Err(Error::ConnectionClosed | Error::AlreadyClosed | Error::Protocol(ProtocolError::ResetWithoutClosingHandshake))) => {
                        return Ok(());
                    }
                    Some(Ok(Message::Text(text))) => self.emit(SocketEvent::Message(text.as_str().to_owned())),
                    Some(Ok(Message::Binary(bytes))) => self.emit(SocketEvent::Message(String::from_utf8_lossy(&bytes).into_owned())),
                    Some(Ok(Message::Close(_))) => self.0.state.set(State::Closing),
                    // The library answers pings and closing handshakes.
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return Err(SocketFailure::Error(JsError::new(error.to_string()))),
                }
                // What a message started runs before the next one, as in Node.
                tb_js::next_turn().await;
            }
        };
        tokio::select! {
            biased;
            () = self.0.terminated.notified() => Ok(()),
            result = reading => result,
            () = writing => Ok(()),
        }
    }
}

/// The error Node reports for a refused connection.
pub(super) fn connect_error(error: &std::io::Error, host: &str, port: u16) -> JsError {
    let code = match error.kind() {
        std::io::ErrorKind::ConnectionRefused => "ECONNREFUSED".to_owned(),
        std::io::ErrorKind::ConnectionReset => "ECONNRESET".to_owned(),
        std::io::ErrorKind::TimedOut => "ETIMEDOUT".to_owned(),
        _ => tb_js::fs::io_error(error, "connect", None).code().unwrap_or("EIO").to_owned(),
    };
    JsError::new(format!("connect {code} {host}:{port}")).with_code(code)
}

/// `new URL(path, base)` with the scheme of a WebSocket.
pub(super) fn downlink_url(base: &Url, path: &str) -> Res<Url> {
    let mut url = base.join(path).map_err(|_| JsError::type_error("Invalid URL"))?;
    let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
    let _ = url.set_scheme(scheme);
    Ok(url)
}
