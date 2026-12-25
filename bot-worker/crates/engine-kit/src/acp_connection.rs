//! The client side of an ACP connection over the pipes of a child process, for
//! every engine that speaks ACP. Behaves like `client(...).connect(stream)` of
//! `@agentclientprotocol/sdk` (`core/jsonrpc.js`, `v1/acp.js`).
//!
//! ```ignore
//! let connection = AcpClient::default()
//!     // What the agent may ask. The parameters were checked and cut down to the
//!     // known fields (`acp_schema::client_request`). An `Err` is answered as
//!     // the library does: a `request_error(..)` as it is, anything else as
//!     // "Internal error" (-32603). A method without a handler gets -32601.
//!     .on_request("session/request_permission", |params| async move { Ok(json!({..})) })
//!     // `session/update`, called in the order the updates arrive.
//!     .on_session_update(|notification| Ok(()))
//!     .connect(child.stdout(), child.stdin(), StreamOptions {
//!         max_frame_bytes, overflow_message, invalid_json_message, // texts of the engine
//!         on_activity: Rc::new(|| ()), // every chunk read, every message written
//!         on_failure: None,            // or: hears why the output became unreadable
//!     });
//! ```
//!
//! | `AcpClient` | |
//! |---|---|
//! | `on_request(method, handler)` | any request of the agent, also `terminal/*` |
//! | `on_request_permission(handler)` | short for `session/request_permission` |
//! | `on_create_elicitation(handler)` | short for `elicitation/create` |
//! | `on_session_update(handler)` | the `session/update` notifications |
//! | `on_extension(method, handler)` | a notification that only this agent has |
//! | `connect(stdout, stdin, options)` | starts reading at once |
//!
//! | `AcpConnection` (a handle; clones are the same connection) | |
//! |---|---|
//! | `request(method, params)` | sent at once, whether or not the answer is awaited |
//! | `notify(method, params)` | resolves when it is written |
//! | `close(error)` | rejects the requests that wait, refuses new ones, stops reading |
//! | `is_closed()`, `close_reason()` | `connection.signal`: closed, and the reason |
//! | `closed()` | resolves when it closes: by `close`, end of output or a failed write |
//! | `same(&other)` | `===` |
//!
//! `request_error(code, message, data)` is `new RequestError(..)`, and
//! `request_error_code(&error)` its code, `None` for every other error.
//! `PROTOCOL_VERSION` is the version `initialize` asks for.
//!
//! An answer settles its request before the messages behind it are handled,
//! even when both came in one chunk. Receivers never run inside a call of the
//! adapter, and no borrow is held while one runs.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use tb_js::json::{Map, ValueExt, parse, stringify};
use tb_js::promise::LocalFuture;
use tb_js::z::{self, Issue, Schema};
use tb_js::{Deferred, JsError, Promise, Res, Value, json, obj, spawn, warn};

use crate::acp_jsonl_stream::{AcpReadable, AcpReadableOptions, OnFailure, create_acp_readable};
use crate::acp_schema;
use crate::child::Pipe;

/// `PROTOCOL_VERSION`
pub const PROTOCOL_VERSION: u32 = 1;

pub const REQUEST_ERROR: &str = "RequestError";

/// `new RequestError(code, message, data)`
pub fn request_error(code: i64, message: impl Into<String>, data: Option<Value>) -> JsError {
    let error = JsError::class(&[REQUEST_ERROR], message).with("code", code);
    match data {
        Some(data) => error.with("data", data),
        None => error,
    }
}

/// Whether the agent's answer to `initialize` announces the session method.
pub fn session_capability(initialized: &Value, name: &str) -> bool {
    initialized.pointer("/agentCapabilities/sessionCapabilities").and_then(|session| session.get(name)).is_some_and(ValueExt::truthy)
}

/// `error instanceof RequestError ? error.code : undefined`
pub fn request_error_code(error: &JsError) -> Option<i64> {
    error.is(REQUEST_ERROR).then(|| error.get("code")?.as_i64()).flatten()
}

fn invalid_request(data: Option<Value>) -> JsError {
    request_error(-32600, "Invalid request", data)
}

type RequestHandler = Rc<dyn Fn(Value) -> LocalFuture<'static, Res<Value>>>;
type NotificationHandler = Rc<dyn Fn(Value) -> Res>;

/// How the engine's output is read, and who hears about it.
pub struct StreamOptions {
    pub max_frame_bytes: usize,
    pub overflow_message: String,
    pub invalid_json_message: Box<dyn Fn(&str) -> String>,
    /// For every chunk read and every message written.
    pub on_activity: Rc<dyn Fn()>,
    /// The output cannot be read any further. Called before the requests that
    /// wait for an answer are rejected.
    pub on_failure: Option<OnFailure>,
}

/// The handlers of `client(...).onRequest(...).onNotification(...)`. They live
/// until the engine's output has ended or the connection is closed.
#[derive(Default)]
pub struct AcpClient {
    requests: HashMap<&'static str, (Schema, RequestHandler)>,
    notifications: HashMap<&'static str, (Schema, NotificationHandler)>,
}

impl AcpClient {
    pub fn on_request<F>(mut self, method: &'static str, handler: impl Fn(Value) -> F + 'static) -> Self
    where
        F: Future<Output = Res<Value>> + 'static,
    {
        let schema = acp_schema::client_request(method);
        self.requests.insert(method, (schema, Rc::new(move |params| Box::pin(handler(params)))));
        self
    }

    pub fn on_request_permission<F>(self, handler: impl Fn(Value) -> F + 'static) -> Self
    where
        F: Future<Output = Res<Value>> + 'static,
    {
        self.on_request("session/request_permission", handler)
    }

    pub fn on_create_elicitation<F>(self, handler: impl Fn(Value) -> F + 'static) -> Self
    where
        F: Future<Output = Res<Value>> + 'static,
    {
        self.on_request("elicitation/create", handler)
    }

    /// Called in the order the updates arrive.
    pub fn on_session_update(mut self, handler: impl Fn(Value) -> Res + 'static) -> Self {
        self.notifications.insert("session/update", (acp_schema::session_notification(), Rc::new(handler)));
        self
    }

    /// A notification of the agent's own; its parameters are not checked.
    pub fn on_extension(mut self, method: &'static str, handler: impl Fn(Value) -> Res + 'static) -> Self {
        self.notifications.insert(method, (z::unknown(), Rc::new(handler)));
        self
    }

    pub fn connect(self, stdout: &Pipe, stdin: &Pipe, options: StreamOptions) -> AcpConnection {
        let on_activity = options.on_activity;
        let readable = create_acp_readable(
            stdout,
            AcpReadableOptions {
                max_frame_bytes: options.max_frame_bytes,
                overflow_message: options.overflow_message,
                invalid_json_message: options.invalid_json_message,
                on_activity: Box::new({
                    let on_activity = on_activity.clone();
                    move || on_activity()
                }),
                on_failure: options.on_failure,
            },
        );
        let connection = AcpConnection(Rc::new(Inner {
            stdin: stdin.clone(),
            on_activity,
            readable: readable.clone(),
            next_id: Cell::new(0),
            pending: RefCell::default(),
            incoming: RefCell::default(),
            reason: RefCell::new(None),
            closed: Deferred::new(),
        }));
        // `receive()`
        let (inner, handlers) = (connection.clone(), Rc::new(self));
        spawn(async move {
            let error = loop {
                match readable.next().await {
                    _ if inner.is_closed() => break None,
                    Ok(Some(message)) => {
                        let is_answer = message.get("method").is_none();
                        inner.receive(message, &handlers);
                        // As in the original, an answer settles its request
                        // before the next message is looked at, even when both
                        // came in one chunk: output behind the end of a turn
                        // does not belong to that turn.
                        if is_answer {
                            tb_js::next_turn().await;
                        }
                    }
                    Ok(None) => break None,
                    Err(error) => break Some(error),
                }
            };
            inner.close(error);
        });
        connection
    }
}

struct Pending {
    method: &'static str,
    done: Deferred<Value>,
}

struct Inner {
    stdin: Pipe,
    on_activity: Rc<dyn Fn()>,
    readable: AcpReadable,
    next_id: Cell<i64>,
    pending: RefCell<HashMap<i64, Pending>>,
    /// Requests of the agent that have no answer yet, by the text of their id,
    /// and the reason once the agent takes one back.
    incoming: RefCell<HashMap<String, Rc<RefCell<Option<JsError>>>>>,
    reason: RefCell<Option<JsError>>,
    closed: Deferred<()>,
}

#[derive(Clone)]
pub struct AcpConnection(Rc<Inner>);

fn is_id(id: &Value) -> bool {
    matches!(id, Value::Null | Value::String(_) | Value::Number(_))
}

fn is_error_response(error: &Value) -> bool {
    error.f64_prop("code").is_some_and(|code| code.fract() == 0.0) && error.str_prop("message").is_some()
}

fn error_response(error: &JsError) -> Value {
    json!({ "error": error_payload(error) })
}

fn error_payload(error: &JsError) -> Value {
    obj! { "code": error.get("code").unwrap_or(Value::Null), "message": error.message(), "data" ?: error.get("data") }
}

/// `errorToResult`
fn to_request_error(error: &JsError) -> JsError {
    if error.is(REQUEST_ERROR) {
        return error.clone();
    }
    if let Some(issues) = error.data::<Vec<Issue>>() {
        return request_error(-32602, "Invalid params", Some(acp_schema::format_issues(issues)));
    }
    let details = error.message();
    let data = if details.is_empty() { json!({}) } else { parse(details).unwrap_or_else(|_| json!({ "details": details })) };
    request_error(-32603, "Internal error", Some(data))
}

impl AcpConnection {
    pub fn same(&self, other: &AcpConnection) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub fn is_closed(&self) -> bool {
        self.0.reason.borrow().is_some()
    }

    /// Resolves when the connection closes; `close_reason` then says why.
    pub fn closed(&self) -> Promise<()> {
        self.0.closed.promise()
    }

    /// `connection.signal.reason`
    pub fn close_reason(&self) -> Option<JsError> {
        self.0.reason.borrow().clone()
    }

    /// `connection.agent.request(method, params)`: sent at once, whether or
    /// not the answer is awaited.
    pub fn request(&self, method: &'static str, params: Value) -> Promise<Value> {
        if let Some(reason) = self.close_reason() {
            return Promise::rejected(reason);
        }
        let id = self.0.next_id.replace(self.0.next_id.get() + 1);
        let done = Deferred::new();
        self.0.pending.borrow_mut().insert(id, Pending { method, done: done.clone() });
        drop(self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })));
        done.promise()
    }

    /// `connection.agent.notify(method, params)`
    pub fn notify(&self, method: &str, params: Value) -> Promise<()> {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    /// Rejects the requests that wait for an answer and refuses new ones.
    pub fn close(&self, error: Option<JsError>) {
        if self.is_closed() {
            return;
        }
        let reason = error.unwrap_or_else(|| JsError::new("ACP connection closed"));
        *self.0.reason.borrow_mut() = Some(reason.clone());
        self.0.closed.resolve(());
        let mut pending: Vec<_> = self.0.pending.borrow_mut().drain().collect();
        pending.sort_by_key(|(id, _)| *id);
        for (_, request) in pending {
            request.done.reject(reason.clone());
        }
        self.0.incoming.borrow_mut().clear();
        self.0.readable.cancel();
    }

    /// Messages are written in order; the first one that cannot be written
    /// closes the connection.
    fn send(&self, message: &Value) -> Promise<()> {
        if let Some(reason) = self.close_reason() {
            return Promise::rejected(reason);
        }
        (self.0.on_activity)();
        let written = self.0.stdin.write(format!("{}\n", stringify(message)));
        match written.peek() {
            Some(Ok(())) => written,
            Some(Err(error)) => {
                self.close(Some(error));
                written
            }
            None => {
                let connection = self.clone();
                Promise::start(async move {
                    let result = written.await;
                    if let Err(error) = &result {
                        connection.close(Some(error.clone()));
                    }
                    result
                })
            }
        }
    }

    fn refuse(&self, error: &JsError) {
        drop(self.send(&json!({ "jsonrpc": "2.0", "id": null, "error": error_payload(error) })));
    }

    /// Requests and notifications are started in the order they arrive and
    /// run side by side.
    fn receive(&self, message: Value, client: &Rc<AcpClient>) {
        let mut fields = match message {
            // ACP does not use JSON-RPC batches: reject any array with a single
            // -32600 response with `id: null`, without processing its entries.
            Value::Array(_) => return self.refuse(&request_error(-32600, "Invalid request: JSON-RPC batches are not supported", None)),
            Value::Object(fields) => fields,
            other => return self.refuse(&invalid_request(Some(other))),
        };
        if !fields.contains_key("method") && ["id", "result", "error"].iter().any(|key| fields.contains_key(*key)) {
            return self.receive_response(fields);
        }
        let valid = fields.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
            && fields.get("method").is_some_and(Value::is_string)
            && fields.get("id").is_none_or(is_id);
        if !valid {
            return self.refuse(&invalid_request(Some(Value::Object(fields))));
        }
        let method = fields.get("method").and_then(Value::as_str).unwrap_or_default().to_owned();
        let params = fields.shift_remove("params");
        match fields.shift_remove("id") {
            Some(id) => self.receive_request(id, method, params, client),
            None => self.receive_notification(&method, params, client),
        }
    }

    fn receive_response(&self, fields: Map<String, Value>) {
        let Some(id) = fields.get("id") else {
            // Messages can carry credentials, such as MCP server `env` and
            // `headers` values in `session/new`, so only the names are logged.
            let keys: Vec<String> = fields.keys().map(|key| format!("'{key}'")).collect();
            warn!("Invalid message {{ type: 'object', keys: [ {} ] }}", keys.join(", "));
            return;
        };
        let known = id.as_i64().or_else(|| id.as_f64().filter(|id| id.fract() == 0.0).map(|id| id as i64));
        let Some(Pending { method, done }) = known.and_then(|id| self.0.pending.borrow_mut().remove(&id)) else {
            warn!("Got response to unknown request {}", id.as_str().map_or_else(|| stringify(id), str::to_owned));
            return;
        };
        let valid = fields.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
            && fields.contains_key("result") != fields.contains_key("error")
            && fields.get("error").is_none_or(is_error_response);
        if !valid {
            done.reject(invalid_request(Some(Value::Object(fields))));
            return;
        }
        if let Some(error) = fields.get("error") {
            let code = error.f64_prop("code").unwrap_or_default() as i64;
            // `session/close` and `session/delete`: a session that does not
            // exist or is not active leaves the same end state.
            if code == -32002 && matches!(method, "session/close" | "session/delete") {
                done.resolve(json!({}));
                return;
            }
            done.reject(request_error(code, error.str_prop("message").unwrap_or_default(), error.prop("data").cloned()));
            return;
        }
        let result = fields.get("result").cloned().unwrap_or(Value::Null);
        let empty_object = matches!(method, "session/load" | "session/close" | "session/delete" | "session/set_mode");
        done.resolve(if result.is_null() && empty_object { json!({}) } else { result });
    }

    fn receive_request(&self, id: Value, method: String, params: Option<Value>, client: &Rc<AcpClient>) {
        let key = stringify(&id);
        let cancelled = Rc::new(RefCell::new(None));
        self.0.incoming.borrow_mut().insert(key.clone(), cancelled.clone());
        let (connection, client) = (self.clone(), client.clone());
        spawn(async move {
            // Match Rust's empty-payload handling without bypassing required fields.
            let params = params.filter(|params| !params.is_null()).unwrap_or_else(|| json!({}));
            let result = match client.requests.get(method.as_str()) {
                Some((schema, handler)) => match schema.parse(&params) {
                    Ok(params) => handler(params).await,
                    Err(error) => Err(error),
                },
                None => Err(request_error(-32601, format!("\"Method not found\": {method}"), Some(json!({ "method": method })))),
            };
            let taken_back = cancelled.borrow().clone();
            let answer = match (result, taken_back) {
                (Ok(value), _) => json!({ "result": value }),
                (Err(error), Some(reason)) if error.name() == "AbortError" || error.has_code("ABORT_ERR") => error_response(&reason),
                (Err(error), _) => error_response(&to_request_error(&error)),
            };
            let mut message = Map::from_iter([("jsonrpc".to_owned(), "2.0".into()), ("id".to_owned(), id)]);
            if let Value::Object(answer) = answer {
                message.extend(answer);
            }
            let _ = connection.send(&Value::Object(message)).await;
            let mut incoming = connection.0.incoming.borrow_mut();
            if incoming.get(&key).is_some_and(|current| Rc::ptr_eq(current, &cancelled)) {
                incoming.remove(&key);
            }
        });
    }

    fn receive_notification(&self, method: &str, params: Option<Value>, client: &AcpClient) {
        if method == "$/cancel_request" {
            let request_id = params.as_ref().and_then(|params| params.get("requestId")).filter(|id| is_id(id));
            let request = request_id.and_then(|id| Some((id, self.0.incoming.borrow().get(&stringify(id))?.clone())));
            if let Some((id, reason)) = request {
                reason.borrow_mut().get_or_insert_with(|| request_error(-32800, "Request cancelled", Some(json!({ "requestId": id }))));
            }
            return;
        }
        let Some((schema, handler)) = client.notifications.get(method) else { return };
        let result = schema.parse_opt(params.as_ref()).and_then(|params| handler(params.unwrap_or(Value::Null)));
        if let Err(error) = result {
            // Params and error data can carry credentials (such as MCP server
            // `env` and `headers` values), so log only identifying metadata.
            let error = to_request_error(&error);
            let code = error.get("code").unwrap_or(Value::Null);
            warn!("Error handling notification {{ method: '{method}', code: {code}, message: '{}' }}", error.message());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::child::fake::FakeChild;

    fn run(work: impl Future<Output = ()>) {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, work);
    }

    async fn settle() {
        for _ in 0..20 {
            tb_js::next_turn().await;
        }
    }

    fn options() -> StreamOptions {
        StreamOptions {
            max_frame_bytes: 1024,
            overflow_message: "too long".to_owned(),
            invalid_json_message: Box::new(|line| format!("not JSON: {line}")),
            on_activity: Rc::new(|| ()),
            on_failure: None,
        }
    }

    fn update(text: &str) -> Value {
        let update = json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } });
        json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "s", "update": update } })
    }

    #[test]
    fn an_answer_settles_its_request_before_the_messages_behind_it() {
        run(async {
            let fake = FakeChild::new(1);
            let order: Rc<RefCell<Vec<String>>> = Rc::default();
            let seen = order.clone();
            let connection = AcpClient::default()
                .on_session_update(move |notification| {
                    let text = notification.get("update").and_then(|update| update.get("content")?.str_prop("text"));
                    seen.borrow_mut().push(text.unwrap_or_default().to_owned());
                    Ok(())
                })
                .connect(fake.child.stdout(), fake.child.stdin(), options());
            let (answer, seen) = (connection.request("session/prompt", json!({})), order.clone());
            spawn(async move {
                let answer = answer.await.unwrap();
                seen.borrow_mut().push(stringify(&answer));
            });
            let answer = json!({ "jsonrpc": "2.0", "id": 0, "result": { "stopReason": "end_turn" } });
            drop(fake.stdout().write(format!("{}\n{answer}\n{}\n", update("before"), update("behind"))));
            settle().await;
            assert_eq!(*order.borrow(), ["before", r#"{"stopReason":"end_turn"}"#, "behind"]);
        });
    }

    #[test]
    fn checks_and_answers_what_the_agent_asks() {
        run(async {
            let fake = FakeChild::new(1);
            let written = fake.input();
            let _connection = AcpClient::default()
                .on_request("terminal/create", async |params| Ok(json!({ "terminalId": "t", "got": params })))
                .on_request("terminal/kill", async |_| Err(JsError::new("no such terminal")))
                .connect(fake.child.stdout(), fake.child.stdin(), options());
            for (id, method, params) in [
                (1, "terminal/create", json!({ "sessionId": "s", "command": "true", "args": null, "more": 1 })),
                (2, "terminal/kill", json!({ "sessionId": "s", "terminalId": "t" })),
                (3, "terminal/kill", json!({ "sessionId": "s" })),
                (4, "fs/read_text_file", json!({})),
            ] {
                drop(fake.stdout().write(format!("{}\n", json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))));
                settle().await;
            }
            let written = written.borrow();
            let answers: Vec<Value> = written.lines().map(|line| parse(line).unwrap()).collect();
            assert_eq!(answers[0]["result"], json!({ "terminalId": "t", "got": { "sessionId": "s", "command": "true", "args": [] } }));
            assert_eq!(answers[1]["error"], json!({ "code": -32603, "message": "Internal error", "data": { "details": "no such terminal" } }));
            assert_eq!(answers[2]["error"]["code"], -32602);
            let missing = json!({ "code": -32601, "message": "\"Method not found\": fs/read_text_file", "data": { "method": "fs/read_text_file" } });
            assert_eq!(answers[3]["error"], missing);
        });
    }

    #[test]
    fn closing_rejects_what_waits_and_says_why() {
        run(async {
            let fake = FakeChild::new(1);
            let connection = AcpClient::default().connect(fake.child.stdout(), fake.child.stdin(), options());
            let waiting = connection.request("session/prompt", json!({}));
            assert!(!connection.is_closed() && connection.close_reason().is_none() && connection.same(&connection.clone()));
            drop(fake.stdout().write("no json\n"));
            connection.closed().await.unwrap();
            assert_eq!(connection.close_reason().unwrap().message(), "not JSON: no json");
            assert_eq!(waiting.await.unwrap_err().message(), "not JSON: no json");
            connection.close(None);
            assert_eq!(connection.request("session/new", json!({})).await.unwrap_err().message(), "not JSON: no json");
        });
    }

    #[test]
    fn a_tool_call_needs_no_raw_input_or_output() {
        let call = |more: Value| {
            let mut update = json!({ "sessionUpdate": "tool_call", "toolCallId": "1", "title": "Read" });
            update.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            let parsed = acp_schema::session_notification().parse(&json!({ "sessionId": "s", "update": update })).unwrap();
            stringify(&parsed["update"])
        };
        // What the library makes of the same calls.
        assert_eq!(call(json!({})), r#"{"toolCallId":"1","title":"Read","sessionUpdate":"tool_call"}"#);
        assert_eq!(call(json!({ "content": null })), r#"{"toolCallId":"1","title":"Read","content":[],"sessionUpdate":"tool_call"}"#);
        assert_eq!(call(json!({ "rawInput": null })), r#"{"toolCallId":"1","title":"Read","rawInput":null,"sessionUpdate":"tool_call"}"#);
    }
}
