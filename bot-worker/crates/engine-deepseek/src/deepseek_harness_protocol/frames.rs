//! What the harness sends and answers, as the adapter reads it.
use std::rc::Rc;

use indexmap::IndexMap;
use tb_js::json::ValueExt;
use tb_js::{JsError, Map, Promise, Res, Value, obj, z};

use crate::deepseek_assistant_stream::DeepSeekAssistantPrefix;

/// Projection values of a session by name. A value is never changed, only
/// replaced, so copies of the table share them.
pub type Values = IndexMap<String, Rc<Value>>;

pub fn values_of(record: &Map<String, Value>) -> Values {
    record.iter().map(|(key, value)| (key.clone(), Rc::new(value.clone()))).collect()
}

#[derive(Clone, Debug)]
pub struct Projections {
    pub as_of_seq: f64,
    pub values: Rc<Values>,
}

/// A `server-request`. What streams in large numbers is typed and shares its
/// contents with the transport; everything else is the payload as it is.
#[derive(Clone, Debug)]
pub struct ServerRequest {
    pub rpc_id: Rc<str>,
    pub payload: Payload,
}

#[derive(Clone, Debug)]
pub enum Payload {
    /// `session/event`; `record.event` is the event.
    Event {
        session_id: Rc<str>,
        record: Rc<Value>,
    },
    /// `session/assistant-stream`
    AssistantPrefix {
        session_id: Rc<str>,
        prefix: DeepSeekAssistantPrefix,
    },
    /// `session/projection`
    Projection {
        session_id: Rc<str>,
        key: String,
        value: Rc<Value>,
        seq: f64,
    },
    Other(Rc<Value>),
}

impl ServerRequest {
    pub fn new(rpc_id: &str, payload: Value) -> Self {
        Self { rpc_id: rpc_id.into(), payload: Payload::from_value(payload) }
    }
}

impl Payload {
    /// A payload the typed forms cannot hold exactly stays as it is; the reader
    /// then decides what a malformed one means.
    pub fn from_value(payload: Value) -> Self {
        let session_id = payload.str_prop("sessionId").map(Rc::<str>::from);
        match (payload.str_prop("type"), session_id) {
            (Some("session/event"), Some(session_id)) => Self::Event { session_id, record: Rc::new(payload) },
            (Some("session/assistant-stream"), Some(session_id)) => match payload.prop("prefix").and_then(DeepSeekAssistantPrefix::from_value) {
                Some(prefix) => Self::AssistantPrefix { session_id, prefix },
                None => Self::Other(Rc::new(payload)),
            },
            (Some("session/projection"), Some(session_id)) => match (payload.str_prop("key"), payload.f64_prop("seq")) {
                (Some(key), Some(seq)) => {
                    let value = Rc::new(payload.prop("value").cloned().unwrap_or_default());
                    Self::Projection { session_id, key: key.to_owned(), value, seq }
                }
                _ => Self::Other(Rc::new(payload)),
            },
            _ => Self::Other(Rc::new(payload)),
        }
    }

    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Event { session_id, .. } | Self::AssistantPrefix { session_id, .. } | Self::Projection { session_id, .. } => Some(session_id),
            Self::Other(payload) => payload.str_prop("sessionId"),
        }
    }
}

/// `recordValue(record)?.event` when that is an object.
pub fn event_of(record: &Value) -> Option<&Map<String, Value>> {
    record.obj_prop("event")
}

/// The answer to `session.history`.
#[derive(Clone, Debug, Default)]
pub struct HistoryPage {
    /// Records with an `event`.
    pub events: Vec<Rc<Value>>,
    pub has_more: bool,
    pub projections: Option<HistoryProjections>,
}

#[derive(Clone, Debug)]
pub struct HistoryProjections {
    pub as_of_seq: Option<f64>,
    pub values: Rc<Values>,
}

impl HistoryPage {
    pub fn from_value(answer: Value) -> Self {
        let projections = answer.obj_prop("projections").and_then(|projections| {
            let values = projections.get("values")?.as_object()?;
            Some(HistoryProjections { as_of_seq: projections.get("asOfSeq").and_then(Value::as_f64), values: Rc::new(values_of(values)) })
        });
        let has_more = answer.prop("hasMore").is_some_and(ValueExt::truthy);
        let events = match answer {
            Value::Object(mut answer) => match answer.shift_remove("events") {
                Some(Value::Array(events)) => events.into_iter().map(Rc::new).collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        Self { events, has_more, projections }
    }
}

/// The harness's answer to a reply: `{ accepted, reason? }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub accepted: bool,
    pub reason: Option<String>,
}

impl Receipt {
    pub fn accepted() -> Self {
        Self { accepted: true, reason: None }
    }
}

/// The error half of a reply to the harness.
#[derive(Clone, Debug)]
pub struct ReplyError {
    pub code: String,
    pub message: String,
    pub details: Option<Value>,
}

impl ReplyError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_owned(), message: message.into(), details: None }
    }

    pub(super) fn to_value(&self) -> Value {
        obj! { "code": self.code, "message": self.message, "details" ?: self.details.clone() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconnectReason {
    Transport,
    HostRestart,
}

pub type FrameHandler = Rc<dyn Fn(ServerRequest) -> Promise<()>>;

#[derive(Clone)]
pub struct ProtocolHandlers {
    pub on_mux_frame: FrameHandler,
    pub on_host_frame: FrameHandler,
    pub on_disconnect: Option<Rc<dyn Fn(JsError) -> Promise<()>>>,
    pub on_reconnect: Option<Rc<dyn Fn(ReconnectReason) -> Promise<()>>>,
}

pub const RPC_ERROR: &str = "DeepSeekHarnessRpcError";

/// Refused by the harness itself: `code` is the error's code.
pub struct RpcFailure {
    pub method: Option<String>,
    pub details: Option<Value>,
}

/// `new DeepSeekHarnessRpcError({ code, message, details }, method)`
pub fn rpc_error(code: &str, message: &str, details: Option<Value>, method: Option<&str>) -> JsError {
    let error = JsError::class(&["DeepSeekHarnessRpcError", "Error"], message).with_code(code);
    let error = match method {
        Some(method) => error.with("method", method),
        None => error,
    };
    error.with_data(RpcFailure { method: method.map(str::to_owned), details })
}

pub(super) struct HttpFailure {
    pub path: String,
    pub status: u16,
}

pub(super) fn http_error(path: &str, status: u16) -> JsError {
    JsError::class(&["Error", "DeepSeekHttpError"], format!("DeepSeek Harness transport failure for {path}: HTTP {status}"))
        .with_data(HttpFailure { path: path.to_owned(), status })
}

pub(super) struct TransportFailure {
    pub status: u16,
}

pub(super) fn transport_error(path: &str, status: u16) -> JsError {
    JsError::class(&["DeepSeekHarnessTransportError", "Error"], format!("DeepSeek Harness transport failure for {path}: HTTP {status}"))
        .with("path", path)
        .with("statusCode", status)
        .with_data(TransportFailure { status })
}

tb_js::schema! {
    fn rpc_error_schema() = z::object([("code", z::string()), ("message", z::string()), ("details", z::unknown().optional())]).passthrough();

    fn server_response_schema() = z::object([
        ("type", z::literal("server-response")),
        ("rpcId", z::string().min(1)),
        ("result", z::tagged("ok", [
            z::object([("ok", z::literal(true)), ("value", z::unknown().optional())]).passthrough(),
            z::object([("ok", z::literal(false)), ("error", rpc_error_schema())]).passthrough(),
        ])),
    ]).passthrough();

    fn server_request_schema() = z::object([
        ("type", z::literal("server-request")),
        ("rpcId", z::string().min(1)),
        ("method", z::string().min(1)),
        ("payload", z::object([("type", z::string().min(1))]).passthrough()),
    ]).passthrough().refine_with(&[], "server-request method must match payload.type", |message| {
        message.prop("method") == message.prop("payload").and_then(|payload| payload.prop("type"))
    });

    fn receipt_schema() = z::tagged("accepted", [
        z::object([("accepted", z::literal(true))]).passthrough(),
        z::object([("accepted", z::literal(false)), ("reason", z::choice(["not-pending", "bad-response"]))]).passthrough(),
    ]);

    fn remote_message_schema() = z::tagged("type", [
        z::strict([("type", z::literal("item")), ("streamId", z::string().min(1)), ("value", z::unknown().optional())]),
        z::strict([
            ("type", z::literal("error")), ("streamId", z::string().min(1)),
            ("error", z::strict([("code", z::string()), ("message", z::string()), ("details", z::record(z::string(), z::unknown()))])),
        ]),
        z::strict([("type", z::literal("end")), ("streamId", z::string().min(1))]),
    ]);
}

/// Passes `value` on when it plainly is right. The schema copies what it reads,
/// so it only decides the rest and explains a failure.
fn checked(value: Value, plain: impl Fn(&Value) -> bool, schema: z::Schema) -> Res<Value> {
    if plain(&value) { Ok(value) } else { schema.parse(&value) }
}

fn has_text(value: &Value, key: &str) -> bool {
    value.str_prop(key).is_some_and(|text| !text.is_empty())
}

fn take(value: &mut Value, key: &str) -> Option<Value> {
    value.as_object_mut()?.shift_remove(key)
}

pub(super) fn text_of(value: Option<Value>) -> String {
    match value {
        Some(Value::String(text)) => text,
        _ => String::new(),
    }
}

pub(super) struct ServerResponse {
    pub rpc_id: String,
    pub result: Result<Value, (String, String, Option<Value>)>,
}

pub(super) fn server_response(value: Value) -> Res<ServerResponse> {
    let plain = |value: &Value| {
        let succeeded = value.prop("result").and_then(|result| result.bool_prop("ok")) == Some(true);
        succeeded && value.str_prop("type") == Some("server-response") && has_text(value, "rpcId")
    };
    let mut response = checked(value, plain, server_response_schema())?;
    let rpc_id = text_of(take(&mut response, "rpcId"));
    let mut result = take(&mut response, "result").unwrap_or_default();
    let result = if result.bool_prop("ok") == Some(true) {
        Ok(take(&mut result, "value").unwrap_or_default())
    } else {
        let mut error = take(&mut result, "error").unwrap_or_default();
        Err((text_of(take(&mut error, "code")), text_of(take(&mut error, "message")), take(&mut error, "details")))
    };
    Ok(ServerResponse { rpc_id, result })
}

pub(super) fn receipt(value: Value) -> Res<Receipt> {
    let value = receipt_schema().parse(&value)?;
    let accepted = value.bool_prop("accepted") == Some(true);
    Ok(Receipt { accepted, reason: value.str_prop("reason").filter(|_| !accepted).map(str::to_owned) })
}

pub(super) fn server_request(value: Value) -> Res<ServerRequest> {
    let plain = |value: &Value| {
        let method = value.str_prop("method").filter(|method| !method.is_empty());
        let kind = value.prop("payload").and_then(|payload| payload.str_prop("type"));
        method.is_some() && method == kind && value.str_prop("type") == Some("server-request") && has_text(value, "rpcId")
    };
    let mut message = checked(value, plain, server_request_schema())?;
    let payload = take(&mut message, "payload").unwrap_or_default();
    Ok(ServerRequest::new(&text_of(take(&mut message, "rpcId")), payload))
}

pub(super) enum RemoteMessage {
    Item(Value),
    Error { code: String, message: String, details: Option<Value> },
    End,
}

pub(super) fn remote_message(value: Value) -> Res<(String, RemoteMessage)> {
    let plain = |value: &Value| {
        let known = value.as_object().is_some_and(|frame| frame.keys().all(|key| matches!(key.as_str(), "type" | "streamId" | "value")));
        known && value.str_prop("type") == Some("item") && has_text(value, "streamId")
    };
    let mut frame = checked(value, plain, remote_message_schema())?;
    let stream_id = text_of(take(&mut frame, "streamId"));
    let message = match frame.str_prop("type") {
        Some("item") => RemoteMessage::Item(take(&mut frame, "value").unwrap_or_default()),
        Some("error") => {
            let mut error = take(&mut frame, "error").unwrap_or_default();
            RemoteMessage::Error {
                code: text_of(take(&mut error, "code")),
                message: text_of(take(&mut error, "message")),
                details: take(&mut error, "details"),
            }
        }
        _ => RemoteMessage::End,
    };
    Ok((stream_id, message))
}

pub(super) fn required_string(value: Option<&Value>, label: &str) -> Res<String> {
    match value.and_then(Value::as_str) {
        Some(text) if !text.is_empty() => Ok(text.to_owned()),
        _ => Err(JsError::new(format!("DeepSeek Harness {label} is missing"))),
    }
}

pub(super) fn finite_number(value: Option<&Value>, label: &str) -> Res<f64> {
    value.and_then(Value::as_f64).filter(|number| number.is_finite()).ok_or_else(|| JsError::new(format!("DeepSeek Harness {label} is missing")))
}

pub(super) fn parse_remote_projection(value: Option<&Value>, session_id: &str) -> Res<Projections> {
    let Some(values) = value.and_then(|projection| projection.obj_prop("values")) else {
        return Err(JsError::new(format!("DeepSeek Harness projection baseline for {session_id} is malformed")));
    };
    let as_of_seq = finite_number(value.and_then(|projection| projection.prop("asOfSeq")), &format!("projection baseline sequence for {session_id}"))?;
    Ok(Projections { as_of_seq, values: Rc::new(values_of(values)) })
}
