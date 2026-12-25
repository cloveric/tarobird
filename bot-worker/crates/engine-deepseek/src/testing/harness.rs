//! A scripted `dsh web`: its HTTP requests and event streams on loopback.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use futures_util::{SinkExt, StreamExt};
use tb_js::json::ValueExt;
use tb_js::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};
use url::Url;

#[derive(Clone, Debug)]
pub struct Recorded {
    pub path: String,
    pub body: Value,
    pub cookie: Option<String>,
}

type Respond = Rc<dyn Fn(&str, &Value) -> Value>;
type Snapshot = Rc<dyn Fn(&str) -> Value>;

pub struct FakeHarness {
    pub port: u16,
    pub requests: RefCell<Vec<Recorded>>,
    pub status_by_path: RefCell<HashMap<String, u16>>,
    pub authentication_requests: RefCell<Vec<String>>,
    pub held_upgrades: RefCell<HashSet<String>>,
    pub remote_messages: RefCell<Vec<Value>>,
    pub remote_streams: RefCell<HashMap<String, String>>,
    pub control_baseline: RefCell<Value>,
    pub auto_follow: Cell<bool>,
    respond: RefCell<Respond>,
    follow_snapshot: RefCell<Snapshot>,
    authentication: RefCell<Option<(String, String)>>,
    sockets: RefCell<HashMap<String, mpsc::UnboundedSender<Option<String>>>>,
    held: RefCell<Vec<TcpStream>>,
    connections: RefCell<HashMap<String, usize>>,
    accepting: RefCell<Option<tokio::task::JoinHandle<()>>>,
}

/// `{ ok: true, value }` for a request.
pub fn answer(body: &Value, value: Value) -> Value {
    json!({ "type": "server-response", "rpcId": body["rpcId"], "result": { "ok": true, "value": value } })
}

pub fn refusal(body: &Value, code: &str, message: &str) -> Value {
    json!({ "type": "server-response", "rpcId": body["rpcId"], "result": { "ok": false, "error": { "code": code, "message": message, "details": {} } } })
}

pub fn snapshot(session_id: &str, cwd: &str) -> Value {
    json!({
        "type": "snapshot", "header": { "version": 0, "id": session_id, "createdAt": 1, "cwd": cwd }, "cursor": 0, "records": [],
        "hasMore": false, "projections": { "asOfSeq": 0, "values": {} },
    })
}

/// Waits for something that happens on its own.
pub async fn until(what: &str, test: impl Fn() -> bool) {
    for _ in 0..5_000 {
        if test() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    panic!("never happened: {what}");
}

impl FakeHarness {
    pub async fn start() -> Rc<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let harness = Rc::new(Self {
            port: listener.local_addr().unwrap().port(),
            requests: RefCell::default(),
            status_by_path: RefCell::default(),
            authentication_requests: RefCell::default(),
            held_upgrades: RefCell::default(),
            remote_messages: RefCell::default(),
            remote_streams: RefCell::default(),
            control_baseline: RefCell::new(json!({ "queues": {}, "jobs": {}, "projections": {} })),
            auto_follow: Cell::new(true),
            respond: RefCell::new(Rc::new(|_, body| answer(body, json!({})))),
            follow_snapshot: RefCell::new(Rc::new(|session_id| snapshot(session_id, "/tmp/workspace"))),
            authentication: RefCell::default(),
            sockets: RefCell::default(),
            held: RefCell::default(),
            connections: RefCell::default(),
            accepting: RefCell::default(),
        });
        let served = harness.clone();
        let accepting = tokio::task::spawn_local(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let served = served.clone();
                tokio::task::spawn_local(async move { served.serve(stream).await });
            }
        });
        *harness.accepting.borrow_mut() = Some(accepting);
        harness
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Answers only requests with a cookie that this launch token buys.
    pub fn require_authentication(&self, token: &str, cookie: &str) -> String {
        *self.authentication.borrow_mut() = Some((token.to_owned(), cookie.to_owned()));
        format!("{}/?token={token}", self.url())
    }

    pub fn on_request(&self, respond: impl Fn(&str, &Value) -> Value + 'static) {
        *self.respond.borrow_mut() = Rc::new(respond);
    }

    pub fn on_follow(&self, snapshot: impl Fn(&str) -> Value + 'static) {
        *self.follow_snapshot.borrow_mut() = Rc::new(snapshot);
    }

    pub fn paths(&self) -> Vec<String> {
        self.requests.borrow().iter().map(|request| request.path.clone()).collect()
    }

    pub fn opened(&self, endpoint: &str) -> usize {
        self.remote_messages.borrow().iter().filter(|message| message.str_prop("endpoint") == Some(endpoint)).count()
    }

    pub fn connections(&self, path: &str) -> usize {
        self.connections.borrow().get(path).copied().unwrap_or(0)
    }

    pub fn send(&self, path: &str, payload: impl Into<Value>) {
        let text = match payload.into() {
            Value::String(text) => text,
            payload => payload.to_string(),
        };
        self.sockets.borrow()[path].send(Some(text)).unwrap();
    }

    pub async fn remote_stream(&self, endpoint: &str) -> String {
        until(endpoint, || self.remote_streams.borrow().contains_key(endpoint)).await;
        self.remote_streams.borrow()[endpoint].clone()
    }

    pub fn send_remote(&self, endpoint: &str, value: Value) {
        let stream_id = self.remote_streams.borrow()[endpoint].clone();
        self.send("/api/remote.mux", json!({ "type": "item", "streamId": stream_id, "value": value }));
    }

    /// Drops a stream's connection without a closing handshake.
    pub fn terminate(&self, path: &str) {
        let _ = self.sockets.borrow()[path].send(None);
    }

    pub fn close(&self) {
        if let Some(accepting) = self.accepting.borrow_mut().take() {
            accepting.abort();
        }
        for socket in self.sockets.borrow().values() {
            let _ = socket.send(None);
        }
        self.held.borrow_mut().clear();
    }

    async fn serve(self: Rc<Self>, stream: TcpStream) {
        let mut stream = BufReader::new(stream);
        loop {
            let (mut first, mut headers) = (String::new(), HashMap::new());
            if stream.read_line(&mut first).await.unwrap_or(0) == 0 {
                return;
            }
            loop {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let Some((name, value)) = line.trim_end().split_once(':') else { break };
                headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
            }
            let mut words = first.split(' ');
            let (method, target) = (words.next().unwrap().to_owned(), words.next().unwrap().to_owned());
            let url = Url::parse("http://127.0.0.1").unwrap().join(&target).unwrap();
            let cookie = headers.get("cookie").cloned();
            let authentication = self.authentication.borrow().clone();
            let authorized = authentication.as_ref().is_none_or(|(_, expected)| cookie.as_ref() == Some(expected));
            if let Some(key) = headers.get("sec-websocket-key") {
                let mut stream = stream.into_inner();
                let known =
                    if authentication.is_some() { url.path() == "/api/remote.mux" } else { matches!(url.path(), "/api/events.mux" | "/api/events.host") };
                if !authorized {
                    stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n").await.unwrap();
                } else if self.held_upgrades.borrow().contains(url.path()) {
                    self.held.borrow_mut().push(stream);
                } else if known {
                    let accept = derive_accept_key(key.as_bytes());
                    let reply =
                        format!("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
                    stream.write_all(reply.as_bytes()).await.unwrap();
                    self.serve_socket(url.path(), stream).await;
                }
                return;
            }
            let length = headers.get("content-length").map_or(0, |length| length.parse().unwrap());
            let mut body = vec![0; length];
            stream.read_exact(&mut body).await.unwrap();
            let (status, extra, text) = match &authentication {
                Some((token, cookie)) if method == "GET" && url.path() == "/" => {
                    self.authentication_requests.borrow_mut().push(target);
                    if url.query_pairs().filter(|(key, value)| key == "token" && value == token).count() == 1 {
                        (303, format!("location: /\r\nset-cookie: {cookie}; Path=/; HttpOnly; SameSite=Strict\r\n"), String::new())
                    } else {
                        (401, String::new(), "unauthorized".to_owned())
                    }
                }
                _ if !authorized => (401, String::new(), "unauthorized".to_owned()),
                _ => {
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    self.requests.borrow_mut().push(Recorded { path: target.clone(), body: body.clone(), cookie });
                    let status = self.status_by_path.borrow().get(&target).copied().unwrap_or(200);
                    let respond = self.respond.borrow().clone();
                    (status, "content-type: application/json\r\n".to_owned(), respond(&target, &body).to_string())
                }
            };
            let reply = format!("HTTP/1.1 {status} Status\r\n{extra}content-length: {}\r\n\r\n{text}", text.len());
            if stream.get_mut().write_all(reply.as_bytes()).await.is_err() {
                return;
            }
        }
    }

    async fn serve_socket(self: &Rc<Self>, path: &str, stream: TcpStream) {
        let config = WebSocketConfig::default().max_frame_size(None);
        let mut socket = WebSocketStream::from_raw_socket(stream, Role::Server, Some(config)).await;
        let (sender, mut outgoing) = mpsc::unbounded_channel();
        self.sockets.borrow_mut().insert(path.to_owned(), sender);
        *self.connections.borrow_mut().entry(path.to_owned()).or_default() += 1;
        loop {
            tokio::select! {
                biased;
                message = outgoing.recv() => match message {
                    Some(Some(text)) => if socket.send(Message::text(text)).await.is_err() { return },
                    _ => return,
                },
                message = socket.next() => match message {
                    Some(Ok(Message::Text(text))) if path == "/api/remote.mux" => self.remote_message(serde_json::from_str(&text).unwrap()),
                    Some(Ok(_)) => {}
                    _ => return,
                },
            }
        }
    }

    fn remote_message(&self, message: Value) {
        self.remote_messages.borrow_mut().push(message.clone());
        if message["type"] != "open" {
            return;
        }
        let endpoint = message["endpoint"].as_str().unwrap();
        self.remote_streams.borrow_mut().insert(endpoint.to_owned(), message["streamId"].as_str().unwrap().to_owned());
        match endpoint {
            "$events" => self.send_remote(endpoint, json!({ "type": "ready", "clientId": "client-1", "host": { "home": "/Users/example" } })),
            "session/control" => {
                let baseline = self.control_baseline.borrow().clone();
                self.send_remote(endpoint, json!({ "type": "baseline", "value": baseline }));
            }
            "session/follow" if self.auto_follow.get() => {
                let address = &message["payload"]["args"]["request"]["address"];
                let session_id = address.str_prop("childSessionId").or(address.str_prop("sessionId")).unwrap_or("session-1");
                let snapshot = self.follow_snapshot.borrow().clone();
                self.send_remote(endpoint, snapshot(session_id));
            }
            _ => {}
        }
    }
}
