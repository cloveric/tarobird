//! `src/bus/bus-server.ts`: the local endpoint through which other Bots of
//! this computer hand this one a task.
//!
//! The HTTP part behaves like `http.createServer` of the bundled Node with its
//! defaults: the same answers to malformed requests, the same keep-alive and
//! the same time limits. Requests that a client sends without waiting for the
//! answer to the first are answered one after the other.
mod connection;
mod message;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use tb_core_api::BusTalkResponse;
use tb_js::{AbortSignal, JsError, Res, Value, hash, json, obj};
use tb_state::os;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::Instant;

use crate::bus_config::{is_peer_allowed, load_bus_config};
use crate::bus_protocol::{
    BusErrorResponseInput, bus_talk_response_value, create_bus_error_response, create_bus_talk_response_envelope, parse_bus_talk_request,
    parse_bus_talk_response,
};
use connection::Connection;

pub use crate::bus_handler::BusTalkHandler;

pub const MAX_BODY_BYTES: usize = 256 * 1024;
pub const MAX_CONCURRENT_BUS_TALKS: usize = 8;
pub const BUS_SERVER_SHUTDOWN_TIMEOUT_MS: u64 = 5_000;

/// Constant-time comparison of the `Authorization: Bearer <secret>` header
/// against the expected secret, so the bus secret can't be recovered byte-by-byte
/// via response timing.
fn bearer_secret_matches(auth_header: Option<&str>, expected_secret: &str) -> bool {
    let Some(auth_header) = auth_header.filter(|header| !header.is_empty()) else { return false };
    let expected = format!("Bearer {expected_secret}");
    auth_header.len() == expected.len() && hash::timing_safe_equal(auth_header.as_bytes(), expected.as_bytes())
}

/// A status with its JSON text.
struct Answer {
    status: u16,
    body: String,
}

impl Answer {
    fn json(status: u16, body: &Value) -> Self {
        Self { status, body: json::stringify(body) }
    }

    fn talk(status: u16, response: &BusTalkResponse) -> Self {
        Self::json(status, &bus_talk_response_value(response))
    }
}

struct Server {
    instance_name: String,
    state_dir: String,
    handler: BusTalkHandler,
    startup_secret: Option<String>,
    active_talks: Cell<usize>,
    accepting: RefCell<Option<JoinHandle<()>>>,
    /// Node looks for overdue requests every 30 seconds from here on.
    listening_since: Cell<Option<Instant>>,
    next_connection: Cell<u64>,
    connections: RefCell<HashMap<u64, (Rc<Connection>, AbortHandle)>>,
    connection_closed: Notify,
}

/// `http.Server` of the Bus. A clone is the same server.
#[derive(Clone)]
pub struct BusServer(Rc<Server>);

/// Counts one talk until its handler has settled, whether or not anyone still
/// waits for the answer.
struct ActiveTalk(Rc<Server>);

impl ActiveTalk {
    fn begin(server: &Rc<Server>) -> Self {
        server.active_talks.set(server.active_talks.get() + 1);
        Self(server.clone())
    }
}

impl Drop for ActiveTalk {
    fn drop(&mut self) {
        self.0.active_talks.set(self.0.active_talks.get() - 1);
    }
}

impl Server {
    fn refuse(&self, status: u16, error_code: &str, retryable: bool, error: String) -> Answer {
        let from_instance = Some(self.instance_name.clone());
        let response = BusErrorResponseInput { from_instance, error, error_code: error_code.to_owned(), retryable, duration_ms: None };
        Answer::talk(status, &create_bus_error_response(response))
    }

    fn too_large(&self) -> Answer {
        self.refuse(413, "request_too_large", false, "Request body too large".to_owned())
    }

    fn health(&self) -> Answer {
        // "kind" fingerprint lets liveness probes confirm this is a
        // compatible Bus server, not an unrelated local service that
        // happens to be listening on the same port.
        // Historical wire fingerprint: already-running registry readers require
        // this exact value. It does not indicate a Telegram transport connection.
        Answer::json(200, &obj! { "kind": "cc-telegram-bridge", "instance": self.instance_name.as_str(), "status": "ok", "pid": os::pid() })
    }

    fn not_found() -> Answer {
        Answer::json(404, &obj! { "error": "Not found" })
    }

    /// `None`: the caller is gone.
    async fn talk(self: Rc<Self>, body: Vec<u8>, authorization: Option<String>, signal: AbortSignal) -> Option<Answer> {
        let request = parse_bus_talk_request(&String::from_utf8_lossy(&body));
        drop(body);
        let Some(request) = request else {
            return Some(self.refuse(400, "invalid_request", false, "Invalid request body".to_owned()));
        };
        let Some(bus_config) = load_bus_config(&self.state_dir).await else {
            return Some(self.refuse(403, "bus_disabled", false, "Bus is not enabled on this instance".to_owned()));
        };
        let expected_secret = self.startup_secret.as_deref().unwrap_or(&bus_config.secret);
        if !expected_secret.is_empty() && !bearer_secret_matches(authorization.as_deref(), expected_secret) {
            return Some(self.refuse(401, "auth_failed", false, "Invalid or missing bus secret".to_owned()));
        }
        if !is_peer_allowed(&bus_config, &request.from_instance) {
            let error = format!("Instance \"{}\" is not in the peer list", request.from_instance);
            return Some(self.refuse(403, "peer_not_allowed", false, error));
        }
        if request.depth >= bus_config.max_depth {
            let error = format!("Max delegation depth ({}) exceeded", bus_config.max_depth);
            return Some(self.refuse(429, "max_depth_exceeded", false, error));
        }
        if self.active_talks.get() >= MAX_CONCURRENT_BUS_TALKS {
            return Some(self.refuse(503, "server_busy", true, "Bus server is at its concurrent request limit".to_owned()));
        }
        if signal.is_aborted() {
            return None;
        }
        let active = ActiveTalk::begin(&self);
        let result = (self.handler)(request, signal.clone()).await;
        drop(active);
        if signal.is_aborted() {
            return None;
        }
        Some(match result.map(|result| parse_bus_talk_response(&bus_talk_response_value(&result))) {
            Ok(Some(result)) => Answer::talk(200, &create_bus_talk_response_envelope(result)),
            Ok(None) => self.refuse(500, "invalid_handler_response", true, "Handler returned invalid bus response".to_owned()),
            Err(error) => self.refuse(500, "internal_error", true, error.message().to_owned()),
        })
    }

    async fn accept(self: Rc<Self>, listener: TcpListener) {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let id = self.next_connection.get();
                    self.next_connection.set(id + 1);
                    let connection = Rc::new(Connection::default());
                    let task = tokio::task::spawn_local(connection.clone().serve(self.clone(), id, stream));
                    self.connections.borrow_mut().insert(id, (connection, task.abort_handle()));
                }
                // Out of files, or a client that was gone again at once.
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    }

    fn close_connections(&self, only_idle: bool) {
        for (connection, task) in self.connections.borrow().values() {
            if !only_idle || connection.is_idle() {
                task.abort();
            }
        }
    }
}

pub fn create_bus_server(instance_name: impl Into<String>, state_dir: impl Into<String>, handler: BusTalkHandler, startup_secret: Option<String>) -> BusServer {
    BusServer(Rc::new(Server {
        instance_name: instance_name.into(),
        state_dir: state_dir.into(),
        handler,
        startup_secret,
        active_talks: Cell::new(0),
        accepting: RefCell::default(),
        listening_since: Cell::new(None),
        next_connection: Cell::new(0),
        connections: RefCell::default(),
        connection_closed: Notify::new(),
    }))
}

impl BusServer {
    /// `server.listening`
    pub fn is_listening(&self) -> bool {
        self.0.accepting.borrow().is_some()
    }
}

/// Port 0 takes any free port. Returns the port in use.
pub async fn start_bus_server(server: &BusServer, port: i64) -> Res<u16> {
    let Ok(port) = u16::try_from(port) else {
        let message = format!("options.port should be >= 0 and < 65536. Received type number ({port}).");
        return Err(JsError::class(&["RangeError"], message).with_code("ERR_SOCKET_BAD_PORT"));
    };
    let bound = match TcpListener::bind(("127.0.0.1", port)).await {
        Ok(listener) => listener.local_addr().map(|address| (listener, address.port())),
        Err(error) => Err(error),
    };
    let (listener, bound_port) = bound.map_err(|error| {
        let error = JsError::from(error);
        JsError::new(format!("listen {} 127.0.0.1:{port}", error.message())).with_code(error.code().unwrap_or("UNKNOWN"))
    })?;
    server.0.listening_since.set(Some(Instant::now()));
    *server.0.accepting.borrow_mut() = Some(tokio::task::spawn_local(server.0.clone().accept(listener)));
    Ok(bound_port)
}

/// Stops listening at once. The returned future ends when the running requests
/// have ended, or have been cut off after the timeout (normally
/// `BUS_SERVER_SHUTDOWN_TIMEOUT_MS`).
pub fn stop_bus_server(server: &BusServer, timeout_ms: u64) -> impl Future<Output = ()> + use<> {
    let server = server.0.clone();
    let accepting = server.accepting.borrow_mut().take();
    if let Some(accepting) = &accepting {
        accepting.abort();
        server.close_connections(true);
    }
    async move {
        let Some(accepting) = accepting else { return };
        // The port is free from here on.
        let _ = accepting.await;
        let all_closed = async {
            loop {
                let closed = server.connection_closed.notified();
                if server.connections.borrow().is_empty() {
                    return;
                }
                closed.await;
            }
        };
        if tokio::time::timeout(Duration::from_millis(timeout_ms), all_closed).await.is_err() {
            server.close_connections(false);
        }
    }
}
