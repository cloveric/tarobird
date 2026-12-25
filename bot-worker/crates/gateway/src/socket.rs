//! A WebSocket client with the behaviour of the `ws` package that the Hub
//! connection relies on: events in order, `readyState`, `terminate()` and a
//! result for every single write.
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tb_js::promise::LocalFuture;
use tb_js::{Deferred, JsError, Promise, Res, bail};
use tb_protocol::fragments_node::FrameSocket;
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::client_async_with_config;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Bytes, Message};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadyState {
    Connecting,
    Open,
    Closing,
    Closed,
}

#[derive(Debug)]
pub enum SocketEvent {
    Open,
    Message(String),
    Pong,
    /// Always followed by `Close`.
    Error(String),
    Close,
}

#[derive(Clone, Copy)]
pub struct SocketOptions {
    pub max_payload: usize,
    pub handshake_timeout: Duration,
}

type Handler = Box<dyn Fn(&Socket, SocketEvent)>;
type CloseListener = Box<dyn FnOnce()>;

/// A message and its result. Like the callbacks of `ws`, the result comes in
/// any case: a write that the end of the connection cuts off has failed.
struct Write(Message, Deferred<()>);

impl Drop for Write {
    fn drop(&mut self) {
        self.1.reject(JsError::new("socket_disconnected"));
    }
}

struct Inner {
    state: Cell<ReadyState>,
    outgoing: mpsc::UnboundedSender<Write>,
    terminated: Notify,
    handler: Handler,
    close_listeners: RefCell<Vec<(u64, CloseListener)>>,
    next_listener: Cell<u64>,
}

#[derive(Clone)]
pub struct Socket(Rc<Inner>);

/// Removes the listener when dropped, like `ws.off("close", …)` in `finally`.
#[must_use = "dropping the guard removes the listener"]
pub struct CloseGuard {
    socket: Weak<Inner>,
    id: u64,
}

impl Drop for CloseGuard {
    fn drop(&mut self) {
        if let Some(inner) = self.socket.upgrade() {
            let removed = {
                let mut listeners = inner.close_listeners.borrow_mut();
                listeners.iter().position(|(id, _)| *id == self.id).map(|index| listeners.remove(index))
            };
            drop(removed);
        }
    }
}

impl Socket {
    /// Starts connecting. Events arrive from the event loop, never before this
    /// returns.
    pub fn open(url: &str, options: SocketOptions, on_event: impl Fn(&Socket, SocketEvent) + 'static) -> Self {
        let (outgoing, queue) = mpsc::unbounded_channel();
        let socket = Self(Rc::new(Inner {
            state: Cell::new(ReadyState::Connecting),
            outgoing,
            terminated: Notify::new(),
            handler: Box::new(on_event),
            close_listeners: RefCell::default(),
            next_listener: Cell::new(0),
        }));
        let (url, running) = (url.to_owned(), socket.clone());
        tokio::task::spawn_local(async move {
            if let Err(error) = running.run(&url, options, queue).await {
                running.0.state.set(ReadyState::Closing);
                running.emit(SocketEvent::Error(error.message().to_owned()));
            }
            running.closed();
        });
        socket
    }

    pub fn same(&self, other: &Socket) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub fn state(&self) -> ReadyState {
        self.0.state.get()
    }

    pub fn is_open(&self) -> bool {
        self.state() == ReadyState::Open
    }

    fn emit(&self, event: SocketEvent) {
        (self.0.handler)(self, event);
    }

    /// Drops the connection without a closing handshake. `Close` follows.
    pub fn terminate(&self) {
        if matches!(self.state(), ReadyState::Connecting | ReadyState::Open) {
            self.0.state.set(ReadyState::Closing);
            self.0.terminated.notify_waiters();
        }
    }

    /// Runs `listener` once when the connection has ended; at once if it has.
    pub fn on_close(&self, listener: impl FnOnce() + 'static) -> CloseGuard {
        let id = self.0.next_listener.get();
        self.0.next_listener.set(id + 1);
        if self.state() != ReadyState::Closed {
            self.0.close_listeners.borrow_mut().push((id, Box::new(listener)));
        }
        CloseGuard { socket: Rc::downgrade(&self.0), id }
    }

    /// Resolves when the message has been handed to the operating system.
    pub fn send(&self, text: String) -> Promise<()> {
        self.write(Message::text(text))
    }

    pub fn ping(&self) -> Promise<()> {
        self.write(Message::Ping(Bytes::new()))
    }

    fn write(&self, message: Message) -> Promise<()> {
        if !self.is_open() {
            return Promise::rejected(JsError::new("socket_disconnected"));
        }
        let done = Deferred::new();
        let promise = done.promise();
        // A refused write is dropped and thereby rejected.
        let _ = self.0.outgoing.send(Write(message, done));
        promise
    }

    /// Waits for `terminate()`. The state is checked after registering, so a
    /// call in between is not missed.
    async fn terminated(&self) {
        let notified = self.0.terminated.notified();
        if matches!(self.state(), ReadyState::Connecting | ReadyState::Open) {
            notified.await;
        }
    }

    async fn run(&self, url: &str, options: SocketOptions, mut queue: mpsc::UnboundedReceiver<Write>) -> Res {
        let failed = |error: &dyn std::fmt::Display| JsError::new(error.to_string());
        let connect = async {
            let request = url.into_client_request().map_err(|error| failed(&error))?;
            let host = request.uri().host().unwrap_or_default().trim_matches(['[', ']']).to_owned();
            let port = request.uri().port_u16().unwrap_or(80);
            let stream = TcpStream::connect((host.as_str(), port)).await.map_err(|error| failed(&error))?;
            // Replies must not wait for the previous packet's acknowledgement.
            let _ = stream.set_nodelay(true);
            let config = WebSocketConfig::default()
                .max_message_size(Some(options.max_payload))
                .max_frame_size(Some(options.max_payload))
                .read_buffer_size(16 * 1024)
                .write_buffer_size(0);
            let (stream, _) = client_async_with_config(request, stream, Some(config)).await.map_err(|error| failed(&error))?;
            Ok::<_, JsError>(stream)
        };
        let stream = tokio::select! {
            biased;
            () = self.terminated() => bail!("WebSocket was closed before the connection was established"),
            connected = tokio::time::timeout(options.handshake_timeout, connect) => match connected {
                Ok(connected) => connected?,
                Err(_) => bail!("Opening handshake has timed out"),
            },
        };
        self.0.state.set(ReadyState::Open);
        let (mut sink, mut incoming) = stream.split();
        let writer = self.clone();
        let writing = tokio::task::spawn_local(async move {
            while let Some(mut write) = queue.recv().await {
                let message = std::mem::replace(&mut write.0, Message::Pong(Bytes::new()));
                let written = tokio::select! {
                    biased;
                    () = writer.terminated() => Err(JsError::new("socket_disconnected")),
                    written = sink.send(message) => written.map_err(|error| JsError::new(error.to_string())),
                };
                write.1.settle(written);
            }
        });
        // The sending half must be gone before `Close`, or the connection would
        // stay open; dropping the task also ends a write that cannot finish.
        let _stop_writing = AbortOnDrop(writing);
        self.emit(SocketEvent::Open);
        let mut closing = None;
        loop {
            let message = tokio::select! {
                biased;
                () = self.terminated(), if closing.is_none() => return Ok(()),
                () = async { tokio::time::sleep_until(closing.unwrap_or_else(tokio::time::Instant::now)).await }, if closing.is_some() => return Ok(()),
                message = incoming.next() => message,
            };
            match message {
                None => return Ok(()),
                Some(Ok(Message::Text(text))) => self.emit(SocketEvent::Message(text.as_str().to_owned())),
                Some(Ok(Message::Binary(bytes))) => self.emit(SocketEvent::Message(String::from_utf8_lossy(&bytes).into_owned())),
                Some(Ok(Message::Pong(_))) => self.emit(SocketEvent::Pong),
                // The library answers pings and completes the closing handshake.
                // The Hub then ends the connection; `ws` waits 30 seconds for it.
                Some(Ok(Message::Close(_))) => {
                    self.0.state.set(ReadyState::Closing);
                    closing = Some(tokio::time::Instant::now() + Duration::from_secs(30));
                }
                Some(Ok(_)) => {}
                Some(Err(error)) => {
                    use tokio_tungstenite::tungstenite::Error;
                    // A connection that just ends is an ordinary close for `ws`.
                    if matches!(
                        error,
                        Error::ConnectionClosed
                            | Error::AlreadyClosed
                            | Error::Protocol(tokio_tungstenite::tungstenite::error::ProtocolError::ResetWithoutClosingHandshake)
                    ) {
                        return Ok(());
                    }
                    return Err(failed(&error));
                }
            }
        }
    }

    fn closed(&self) {
        self.0.state.set(ReadyState::Closed);
        let listeners = std::mem::take(&mut *self.0.close_listeners.borrow_mut());
        for (_, listener) in listeners {
            listener();
        }
        self.emit(SocketEvent::Close);
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl FrameSocket for Socket {
    fn is_open(&self) -> bool {
        Socket::is_open(self)
    }
    fn send(&self, raw: String) -> LocalFuture<'static, Res> {
        Box::pin(Socket::send(self, raw))
    }
}
