//! `src/codex/deepseek-harness-protocol.ts`: JSON requests over loopback HTTP
//! and event streams over WebSockets.
//!
//! `frames` has the types the adapter sees and the message formats, `remote`
//! the multiplexed stream of an authenticated harness, `legacy` the two streams
//! of one without a launch token, `socket` the connection itself.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::rc::{Rc, Weak};

use bytes::Bytes;
use indexmap::IndexMap;
use reqwest::{Method, StatusCode, redirect::Policy};
use tb_engine_kit::http::local_client;
use tb_js::json::ValueExt;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value, bail, json, obj, re};
use url::Url;

mod frames;
mod legacy;
mod remote;
mod socket;
#[cfg(test)]
mod tests;

pub use frames::{
    FrameHandler, HistoryPage, HistoryProjections, Payload, Projections, ProtocolHandlers, RPC_ERROR, Receipt, ReconnectReason, ReplyError, RpcFailure,
    ServerRequest, Values, event_of, rpc_error, values_of,
};
use frames::{HttpFailure, TransportFailure, http_error, required_string, server_response};
use remote::{FollowAddress, Remote, Waterfall};
use socket::{Socket, SocketEvent, SocketFailure};

#[derive(Clone)]
pub struct ProtocolOptions {
    pub request_timeout_ms: u64,
    pub connect_timeout_ms: u64,
    pub reconnect_initial_delay_ms: u64,
    pub reconnect_max_delay_ms: u64,
    pub on_malformed_frame: Option<Rc<dyn Fn(&JsError)>>,
    pub on_handler_error: Option<Rc<dyn Fn(&JsError)>>,
}

impl Default for ProtocolOptions {
    fn default() -> Self {
        Self {
            request_timeout_ms: 30_000,
            connect_timeout_ms: 15_000,
            reconnect_initial_delay_ms: 250,
            reconnect_max_delay_ms: 5_000,
            on_malformed_frame: None,
            on_handler_error: None,
        }
    }
}

/// One attempt to have the event streams open.
struct Generation {
    id: u64,
    mux: Socket,
    /// The second stream of a legacy harness.
    host: Option<Socket>,
    remote: Option<Remote>,
    connected: Deferred<()>,
    connect_timer: RefCell<Option<Timer>>,
    is_reconnect: bool,
    /// Which streams of a legacy harness are open: mux and host.
    open: Cell<[bool; 2]>,
}

impl Generation {
    /// Ends the wait for the connection. False when it was over before.
    fn settle(&self, result: Res<()>) -> bool {
        let timer = self.connect_timer.borrow_mut().take();
        drop(timer);
        self.connected.settle(result)
    }

    fn close_sockets(&self) {
        for socket in [Some(&self.mux), self.host.as_ref()].into_iter().flatten() {
            let socket = socket.clone();
            tb_js::spawn(async move { socket.close().await });
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Mux,
    Host,
}

struct Client {
    base_url: Url,
    launch_url: Option<Url>,
    http: reqwest::Client,
    options: ProtocolOptions,
    catalog_method: Cell<&'static str>,
    handlers: RefCell<Option<ProtocolHandlers>>,
    generation: RefCell<Option<Rc<Generation>>>,
    generation_id: Cell<u64>,
    reconnect_delay_ms: Cell<u64>,
    reconnect_timer: RefCell<Option<Timer>>,
    authentication: RefCell<Option<Promise<()>>>,
    session_cookie: RefCell<Option<String>>,
    followed: RefCell<IndexMap<String, FollowAddress>>,
    waterfalls: RefCell<HashMap<String, Waterfall>>,
    projections: RefCell<HashMap<String, Projections>>,
    /// Frames on their way to the handlers, in order.
    deliveries: RefCell<VecDeque<(u64, Target, ServerRequest)>>,
    delivering: Cell<bool>,
    closing: Cell<bool>,
    this: Weak<Client>,
}

#[derive(Clone)]
pub struct DeepSeekHarnessProtocolClient(Rc<Client>);

/// `Promise.resolve().then(work)`: after the current work, in order.
pub(crate) fn microtask(work: impl FnOnce() + 'static) {
    tb_js::spawn(async move {
        tb_js::next_turn().await;
        work();
    });
}

pub(crate) struct LaunchTokens {
    pub tokens: Vec<String>,
    pub unexpected_query: bool,
}

/// The launch tokens in a startup address, and whether it has other parameters.
pub(crate) fn launch_tokens(url: &Url) -> LaunchTokens {
    let (mut tokens, mut unexpected_query) = (Vec::new(), false);
    for (key, value) in url.query_pairs() {
        if key == "token" { tokens.push(value.into_owned()) } else { unexpected_query = true }
    }
    LaunchTokens { tokens, unexpected_query }
}

impl DeepSeekHarnessProtocolClient {
    pub fn new(base_url: &str, options: ProtocolOptions) -> Res<Self> {
        let parsed = Url::parse(base_url).map_err(|_| JsError::type_error("Invalid URL").with_code("ERR_INVALID_URL"))?;
        let LaunchTokens { tokens, unexpected_query } = launch_tokens(&parsed);
        if unexpected_query || tokens.len() > 1 || tokens.first().is_some_and(String::is_empty) {
            bail!("Invalid authenticated DeepSeek Harness startup URL");
        }
        let launch_url = (tokens.len() == 1).then(|| parsed.clone());
        let mut base_url = parsed;
        base_url.set_path("/");
        base_url.set_query(None);
        base_url.set_fragment(None);
        // Never through a proxy, as with `fetch`: the harness is on this computer.
        let http = local_client().redirect(Policy::none()).build().map_err(|error| JsError::new(error.to_string()))?;
        Ok(Self(Rc::new_cyclic(|this| Client {
            base_url,
            launch_url,
            http,
            catalog_method: Cell::new("models/catalog"),
            handlers: RefCell::default(),
            generation: RefCell::default(),
            generation_id: Cell::new(0),
            reconnect_delay_ms: Cell::new(options.reconnect_initial_delay_ms),
            reconnect_timer: RefCell::default(),
            authentication: RefCell::default(),
            session_cookie: RefCell::default(),
            followed: RefCell::default(),
            waterfalls: RefCell::default(),
            projections: RefCell::default(),
            deliveries: RefCell::default(),
            delivering: Cell::new(false),
            closing: Cell::new(false),
            options: ProtocolOptions { connect_timeout_ms: options.connect_timeout_ms.max(1), ..options },
            this: this.clone(),
        })))
    }

    pub async fn read_model_catalog(&self, signal: Option<&AbortSignal>) -> Res<Value> {
        self.0.read_model_catalog(signal).await
    }

    pub async fn request(&self, method: &str, payload: Value, signal: Option<&AbortSignal>) -> Res<Value> {
        self.0.request(method, payload, signal).await
    }

    /// `request("session.history", …)`, sharing the records a followed session
    /// already holds. Read histories only with this method.
    pub async fn history(&self, payload: Value, signal: Option<&AbortSignal>) -> Res<HistoryPage> {
        if self.0.launch_url.is_some() {
            return self.0.read_remote_history(&payload, signal).await;
        }
        Ok(HistoryPage::from_value(self.0.request("session.history", payload, signal).await?))
    }

    pub async fn respond(&self, rpc_id: &str, value: Value, signal: Option<&AbortSignal>) -> Res<Receipt> {
        if self.0.launch_url.is_some() {
            return self.0.respond_remote(rpc_id, remote::Outcome::Result(value), signal).await;
        }
        self.0.respond_legacy(rpc_id, json!({ "ok": true, "value": value }), signal).await
    }

    pub async fn respond_error(&self, rpc_id: &str, error: &ReplyError, signal: Option<&AbortSignal>) -> Res<Receipt> {
        if self.0.launch_url.is_some() {
            let rejected = obj! {
                "name": "Error", "message": error.message, "code" ?: Some(&error.code).filter(|code| !code.is_empty()),
                "details" ?: error.details.clone(),
            };
            return self.0.respond_remote(rpc_id, remote::Outcome::Rejected(rejected), signal).await;
        }
        self.0.respond_legacy(rpc_id, json!({ "ok": false, "error": error.to_value() }), signal).await
    }

    pub async fn connect(&self, handlers: ProtocolHandlers) -> Res {
        *self.0.handlers.borrow_mut() = Some(handlers);
        self.0.closing.set(false);
        self.0.stop_reconnecting();
        self.0.open_generation(false).await
    }

    pub async fn close(&self) {
        let client = &self.0;
        client.closing.set(true);
        let handlers = client.handlers.borrow_mut().take();
        drop(handlers);
        client.followed.borrow_mut().clear();
        client.projections.borrow_mut().clear();
        client.stop_reconnecting();
        let Some(generation) = client.generation.borrow_mut().take() else { return };
        let closed = || JsError::new("DeepSeek Harness protocol client closed");
        generation.settle(Err(closed()));
        if let Some(remote) = &generation.remote {
            remote.reject_follows(&closed());
        }
        match &generation.host {
            Some(host) => drop(tokio::join!(generation.mux.close(), host.close())),
            None => generation.mux.close().await,
        }
    }
}

impl Client {
    fn strong(&self) -> Rc<Client> {
        self.this.upgrade().unwrap_or_else(|| unreachable!("a client method runs on a living client"))
    }

    fn generation(&self) -> Option<Rc<Generation>> {
        self.generation.borrow().clone()
    }

    fn is_current(&self, id: u64) -> bool {
        self.generation.borrow().as_ref().is_some_and(|generation| generation.id == id)
    }

    fn handlers(&self) -> Option<ProtocolHandlers> {
        self.handlers.borrow().clone()
    }

    fn stop_reconnecting(&self) {
        let timer = self.reconnect_timer.borrow_mut().take();
        drop(timer);
    }

    /// DSH moved the read-only catalog from the session to the settings controller.
    /// Negotiate per server, never retry a failed provider read or a mutating RPC.
    async fn read_model_catalog(&self, signal: Option<&AbortSignal>) -> Res<Value> {
        if self.launch_url.is_none() {
            return self.request_raw("session/modelCatalog", json!({}), signal).await;
        }
        let method = self.catalog_method.get();
        let error = match self.invoke_remote(method, json!({}), signal).await {
            Ok(catalog) => return Ok(catalog),
            Err(error) => error,
        };
        let moved = error.data::<HttpFailure>().is_some_and(|failure| failure.status == 404 && failure.path == format!("/api/{method}"));
        if !moved {
            return Err(error);
        }
        tb_js::abort::check(signal)?;
        let alternate = if method == "models/catalog" { "session/modelCatalog" } else { "models/catalog" };
        let catalog = self.invoke_remote(alternate, json!({}), signal).await?;
        self.catalog_method.set(alternate);
        Ok(catalog)
    }

    async fn request(&self, method: &str, payload: Value, signal: Option<&AbortSignal>) -> Res<Value> {
        let unusable = |segment: &str| matches!(segment, "" | "." | "..") || !re!(r"^[A-Za-z0-9_$.-]+$").test(segment);
        if method.split('/').any(unusable) {
            bail!("Invalid DeepSeek Harness RPC method: {}", json::stringify(method));
        }
        if method == "session.unfollowSubagent" {
            if self.launch_url.is_some() {
                self.unfollow(&required_string(payload.prop("childSessionId"), "session.unfollowSubagent childSessionId")?);
            }
            return Ok(json!({ "ok": true }));
        }
        if self.launch_url.is_some() {
            return self.request_remote(method, payload, signal).await;
        }
        self.request_raw(method, payload, signal).await
    }

    async fn request_raw(&self, method: &str, payload: Value, signal: Option<&AbortSignal>) -> Res<Value> {
        let rpc_id = tb_js::hash::uuid();
        let envelope = json!({ "type": "client-request", "rpcId": rpc_id, "method": method, "payload": payload });
        let answer = server_response(self.post_json(&format!("/api/{method}"), &envelope, signal).await?)?;
        if answer.rpc_id != rpc_id {
            bail!("DeepSeek Harness rpcId mismatch for {method}: sent {rpc_id}, got {}", answer.rpc_id);
        }
        answer.result.map_err(|(code, message, details)| rpc_error(&code, &message, details, Some(method)))
    }

    async fn invoke_remote(&self, endpoint: &str, args: Value, signal: Option<&AbortSignal>) -> Res<Value> {
        self.request_raw(endpoint, json!({ "args": args }), signal).await
    }

    async fn respond_legacy(&self, rpc_id: &str, result: Value, signal: Option<&AbortSignal>) -> Res<Receipt> {
        let envelope = json!({ "type": "client-response", "rpcId": rpc_id, "result": result });
        frames::receipt(self.post_json("/api/respond", &envelope, signal).await?)
    }

    /// Runs a request until the answer was read, the timeout or the abort.
    async fn within_limits<T>(&self, signal: Option<&AbortSignal>, work: impl Future<Output = Res<T>>) -> Res<T> {
        tb_js::abort::check(signal)?;
        let aborted = async {
            match signal {
                Some(signal) => signal.cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            reason = aborted => Err(reason),
            result = work => result,
            () = tb_js::time::sleep(self.options.request_timeout_ms) => {
                Err(JsError::class(&["TimeoutError"], "The operation was aborted due to timeout"))
            }
        }
    }

    async fn send(&self, method: Method, url: Url, headers: &[(&str, &str)], body: Option<Bytes>) -> Res<reqwest::Response> {
        let (host, port) = (url.host_str().unwrap_or_default().to_owned(), url.port_or_known_default().unwrap_or(80));
        let mut request = self.http.request(method, url).header("user-agent", "node").header("accept-language", "*").header("sec-fetch-mode", "cors");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if let Some(body) = body {
            request = request.body(body);
        }
        request.send().await.map_err(|error| {
            let mut source = error.source();
            while let Some(current) = source {
                if let Some(io) = current.downcast_ref::<std::io::Error>() {
                    return JsError::type_error("fetch failed").with_cause(socket::connect_error(io, &host, port));
                }
                source = current.source();
            }
            JsError::type_error("fetch failed").with_cause(JsError::new("other side closed").with_code("UND_ERR_SOCKET"))
        })
    }

    async fn post_json(&self, path: &str, body: &Value, signal: Option<&AbortSignal>) -> Res<Value> {
        let body = Bytes::from(json::stringify(body));
        let url = self.base_url.join(path).map_err(|_| JsError::type_error("Invalid URL"))?;
        for attempt in 0..2 {
            self.ensure_authenticated(signal).await?;
            let cookie = self.session_cookie.borrow().clone();
            let request = async {
                let mut headers = vec![("accept", "*/*"), ("content-type", "application/json")];
                headers.extend(cookie.as_deref().map(|cookie| ("cookie", cookie)));
                let response = self.send(Method::POST, url.clone(), &headers, Some(body.clone())).await?;
                let status = response.status();
                if !status.is_success() {
                    return Ok(Err(status));
                }
                let bytes = response.bytes().await.map_err(|_| JsError::type_error("terminated"))?;
                json::parse(&String::from_utf8_lossy(&bytes)).map(Ok)
            };
            match self.within_limits(signal, request).await? {
                Ok(answer) => return Ok(answer),
                Err(StatusCode::UNAUTHORIZED) if self.launch_url.is_some() && attempt == 0 => self.invalidate_session_cookie(cookie.as_deref()),
                Err(status) => return Err(http_error(path, status.as_u16())),
            }
        }
        bail!("DeepSeek Harness transport failure for {path}: authentication retry exhausted")
    }

    async fn ensure_authenticated(&self, signal: Option<&AbortSignal>) -> Res {
        if self.launch_url.is_none() || self.session_cookie.borrow().is_some() {
            return Ok(());
        }
        let shared = self.authentication.borrow().clone();
        let pending = shared.unwrap_or_else(|| {
            let (client, signal) = (self.strong(), signal.cloned());
            let pending = Promise::start(async move {
                let exchanged = client.exchange_launch_token(signal.as_ref()).await;
                let finished = client.authentication.borrow_mut().take();
                drop(finished);
                exchanged
            });
            if !pending.is_settled() {
                *self.authentication.borrow_mut() = Some(pending.clone());
            }
            pending
        });
        pending.await
    }

    fn invalidate_session_cookie(&self, cookie: Option<&str>) {
        let mut current = self.session_cookie.borrow_mut();
        if cookie.is_some() && current.as_deref() == cookie {
            *current = None;
        }
    }

    async fn exchange_launch_token(&self, signal: Option<&AbortSignal>) -> Res {
        let Some(url) = self.launch_url.clone() else { return Ok(()) };
        let response = self.within_limits(signal, self.send(Method::GET, url, &[("accept", "text/html")], None)).await?;
        if response.status() != StatusCode::SEE_OTHER {
            bail!("DeepSeek Harness browser authentication failed: HTTP {}", response.status().as_u16());
        }
        let header = response.headers().get("set-cookie").and_then(|value| value.to_str().ok()).unwrap_or_default();
        let cookie = tb_js::string::trim(header.split(';').next().unwrap_or_default());
        if !re!(r"^[^=;\s]+=[^;\s]+$").test(cookie) {
            bail!("DeepSeek Harness browser authentication returned no valid session cookie");
        }
        *self.session_cookie.borrow_mut() = Some(cookie.to_owned());
        Ok(())
    }

    async fn open_generation(&self, is_reconnect: bool) -> Res {
        if self.closing.get() || self.handlers.borrow().is_none() {
            return Ok(());
        }
        self.ensure_authenticated(None).await?;
        if self.closing.get() || self.handlers.borrow().is_none() {
            return Ok(());
        }
        let id = self.generation_id.get() + 1;
        self.generation_id.set(id);
        let cookie = self.session_cookie.borrow().clone();
        let is_remote = self.launch_url.is_some();
        let mux = self.open_socket(id, Target::Mux, if is_remote { "/api/remote.mux" } else { "/api/events.mux" }, cookie.as_deref())?;
        let host = (!is_remote).then(|| self.open_socket(id, Target::Host, "/api/events.host", cookie.as_deref())).transpose()?;
        let generation = Rc::new(Generation {
            id,
            mux,
            host,
            remote: is_remote.then(|| Remote::new(cookie)),
            connected: Deferred::new(),
            connect_timer: RefCell::default(),
            is_reconnect,
            open: Cell::default(),
        });
        let previous = self.generation.borrow_mut().replace(generation.clone());
        if let Some(previous) = previous {
            previous.close_sockets();
            if let Some(remote) = &previous.remote {
                remote.reject_follows(&JsError::new("DeepSeek Harness downlink generation was superseded"));
            }
        }
        let (client, limit) = (self.strong(), self.options.connect_timeout_ms);
        let timer = set_timeout(limit, move || {
            client.failed(
                id,
                JsError::new(if is_remote {
                    format!("DeepSeek Harness remote event stream did not become ready within {limit}ms")
                } else {
                    format!("DeepSeek Harness downlinks did not both open within {limit}ms")
                }),
            );
        });
        *generation.connect_timer.borrow_mut() = Some(timer);
        generation.connected.promise().await
    }

    fn open_socket(&self, id: u64, target: Target, path: &'static str, cookie: Option<&str>) -> Res<Socket> {
        let (client, url) = (self.strong(), socket::downlink_url(&self.base_url, path)?);
        let is_remote = self.launch_url.is_some();
        Ok(Socket::open(url, cookie, move |event| match event {
            SocketEvent::Open if client.closing.get() || !client.is_current(id) => {}
            SocketEvent::Open if is_remote => client.open_remote_streams(id),
            SocketEvent::Open => client.legacy_opened(id, target),
            SocketEvent::Message(_) if client.closing.get() || !client.is_current(id) => {}
            SocketEvent::Message(raw) => {
                let handled = if is_remote { client.remote_frame(id, &raw) } else { client.legacy_frame(id, target, &raw) };
                if let (Err(error), Some(report)) = (handled, &client.options.on_malformed_frame) {
                    report(&error);
                }
            }
            SocketEvent::Failed(SocketFailure::Error(error)) => client.failed(id, error),
            SocketEvent::Failed(SocketFailure::UnexpectedResponse(status)) if is_remote => client.failed(id, frames::transport_error(path, status)),
            SocketEvent::Failed(SocketFailure::UnexpectedResponse(status)) => client.failed(id, JsError::new(format!("Unexpected server response: {status}"))),
            SocketEvent::Close => client.failed(
                id,
                JsError::new(match target {
                    _ if is_remote => "DeepSeek Harness remote mux closed",
                    Target::Mux => "DeepSeek Harness mux downlink closed",
                    Target::Host => "DeepSeek Harness host downlink closed",
                }),
            ),
        }))
    }

    /// The streams of a generation can be used.
    fn ready(&self, id: u64) {
        let Some(generation) = self.generation().filter(|generation| generation.id == id && !generation.connected.is_settled()) else { return };
        self.reconnect_delay_ms.set(self.options.reconnect_initial_delay_ms);
        if generation.is_reconnect {
            // Recovery is application work layered on top of the sockets. If it
            // fails, this generation is not actually usable: close it and retry
            // instead of leaking an unhandled rejection while leaving callers
            // blocked behind the adapter's recovery barrier.
            let client = self.strong();
            microtask(move || {
                let Some(on_reconnect) = client.handlers().and_then(|handlers| handlers.on_reconnect) else { return };
                let recovered = on_reconnect(ReconnectReason::Transport);
                tb_js::spawn(async move {
                    if let Err(error) = recovered.await
                        && client.is_current(id)
                    {
                        client.handle_generation_loss(id, error);
                    }
                });
            });
        }
        generation.settle(Ok(()));
    }

    fn failed(&self, id: u64, error: JsError) {
        let Some(generation) = self.generation().filter(|generation| generation.id == id) else { return };
        generation.settle(Err(error.clone()));
        self.handle_generation_loss(id, error);
    }

    fn handle_generation_loss(&self, id: u64, error: JsError) {
        if self.closing.get() || !self.is_current(id) {
            return;
        }
        let Some(generation) = self.generation.borrow_mut().take() else { return };
        if let Some(remote) = &generation.remote {
            if error.data::<TransportFailure>().is_some_and(|failure| failure.status == 401) {
                self.invalidate_session_cookie(remote.session_cookie.as_deref());
            }
            remote.reject_follows(&error);
        }
        generation.close_sockets();
        self.notify_disconnect(error);
        self.schedule_reconnect();
    }

    fn notify_disconnect(&self, error: JsError) {
        let client = self.strong();
        microtask(move || {
            if let Some(on_disconnect) = client.handlers().and_then(|handlers| handlers.on_disconnect) {
                client.contain(on_disconnect(error));
            }
        });
    }

    fn schedule_reconnect(&self) {
        if self.closing.get() || self.reconnect_timer.borrow().is_some() || self.handlers.borrow().is_none() {
            return;
        }
        let delay = self.reconnect_delay_ms.get();
        self.reconnect_delay_ms.set((delay * 2).min(self.options.reconnect_max_delay_ms));
        let client = self.strong();
        let timer = set_timeout(delay, move || {
            let fired = client.reconnect_timer.borrow_mut().take();
            tb_js::spawn(async move {
                let Err(error) = client.open_generation(true).await else { return };
                // Connection failures are normally handled by `handle_generation_loss`,
                // which has already reported the failure and scheduled the next try.
                if client.closing.get() || client.reconnect_timer.borrow().is_some() {
                    return;
                }
                client.notify_disconnect(error);
                client.schedule_reconnect();
            });
            drop(fired);
        });
        *self.reconnect_timer.borrow_mut() = Some(timer);
    }

    /// Hands a frame to its handler after the current work. Frames keep their
    /// order; one of a generation that has ended meanwhile is dropped.
    fn deliver(&self, id: u64, target: Target, frame: ServerRequest) {
        self.deliveries.borrow_mut().push_back((id, target, frame));
        if self.delivering.replace(true) {
            return;
        }
        let client = self.strong();
        microtask(move || {
            loop {
                let next = client.deliveries.borrow_mut().pop_front();
                let Some((id, target, frame)) = next else { break };
                if client.closing.get() || !client.is_current(id) {
                    continue;
                }
                let Some(handlers) = client.handlers() else { continue };
                client.contain(match target {
                    Target::Mux => (handlers.on_mux_frame)(frame),
                    Target::Host => (handlers.on_host_frame)(frame),
                });
            }
            client.delivering.set(false);
        });
    }

    /// `void promise.catch(error => this.reportHandlerError(error))`
    fn contain(&self, handled: Promise<()>) {
        let Some(report) = self.options.on_handler_error.clone() else { return };
        match handled.peek() {
            Some(Ok(())) => {}
            Some(Err(error)) => report(&error),
            None => tb_js::spawn(async move {
                if let Err(error) = handled.await {
                    report(&error);
                }
            }),
        }
    }
}
