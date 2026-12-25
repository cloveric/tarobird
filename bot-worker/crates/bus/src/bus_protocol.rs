//! `src/bus/bus-protocol.ts`: what one Bot sends to another, and how a refused
//! or failed talk is described.
use tb_core_api::BusTalkResponse;
use tb_js::json::ValueExt;
use tb_js::{JsError, Map, Value, json, obj, schema, z};

pub const BUS_PROTOCOL_VERSION: i64 = 1;
pub const BUS_PROTOCOL_CAPABILITIES: [&str; 2] = ["structured-errors", "retryable-errors"];

/// An error of the Bus itself. `code` is the error's code; `retryable`,
/// `fromInstance` and `protocolVersion` are properties.
pub const BUS_PROTOCOL_ERROR: &str = "BusProtocolError";

/// Input of `new BusProtocolError(...)`.
#[derive(Clone, Debug, Default)]
pub struct BusProtocolErrorInput {
    pub message: String,
    pub code: String,
    pub retryable: bool,
    pub from_instance: Option<String>,
    pub protocol_version: Option<i64>,
}

pub fn bus_protocol_error(input: BusProtocolErrorInput) -> JsError {
    let mut error = JsError::class(&[BUS_PROTOCOL_ERROR], input.message).with_code(input.code).with("retryable", input.retryable);
    if let Some(name) = input.from_instance {
        error = error.with("fromInstance", name);
    }
    if let Some(version) = input.protocol_version {
        error = error.with("protocolVersion", version);
    }
    error
}

/// `error.retryable` of a Bus error.
pub fn is_retryable(error: &JsError) -> bool {
    error.get("retryable") == Some(Value::Bool(true))
}

/// `BusTalkRequest`
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BusTalkRequest {
    pub from_instance: String,
    pub prompt: String,
    pub depth: i64,
    pub protocol_version: Option<i64>,
    pub capabilities: Option<Vec<String>>,
    pub ext: Option<Map<String, Value>>,
}

impl BusTalkRequest {
    pub fn to_value(&self) -> Value {
        obj! {
            "fromInstance": self.from_instance.as_str(), "prompt": self.prompt.as_str(), "depth": self.depth, "ext" ?: self.ext.as_ref(),
            "protocolVersion" ?: self.protocol_version, "capabilities" ?: self.capabilities.as_ref(),
        }
    }
}

fn capabilities() -> Vec<String> {
    BUS_PROTOCOL_CAPABILITIES.map(str::to_owned).to_vec()
}

fn capabilities_schema() -> z::Schema {
    z::array(z::choice(BUS_PROTOCOL_CAPABILITIES)).optional()
}

schema! {
    fn bus_talk_request_schema() = z::strict([
        ("fromInstance", z::string().min(1)),
        ("prompt", z::string()),
        ("depth", z::number().int().nonnegative()),
        ("protocolVersion", z::literal(BUS_PROTOCOL_VERSION).optional().default(BUS_PROTOCOL_VERSION)),
        ("capabilities", capabilities_schema()),
        ("ext", z::record(z::string(), z::unknown()).optional()),
    ]);
    fn bus_talk_response_schema() = z::object([
        ("success", z::boolean()),
        ("text", z::string().optional()),
        ("fromInstance", z::string().min(1).optional()),
        ("error", z::string().optional()),
        ("errorCode", z::string().min(1).optional()),
        ("retryable", z::boolean().optional()),
        ("durationMs", z::number().nonnegative().optional()),
        ("protocolVersion", z::literal(BUS_PROTOCOL_VERSION).optional().default(BUS_PROTOCOL_VERSION)),
        ("capabilities", capabilities_schema()),
    ]).passthrough();
}

pub fn create_bus_talk_request_envelope(input: BusTalkRequest) -> BusTalkRequest {
    BusTalkRequest { protocol_version: Some(BUS_PROTOCOL_VERSION), capabilities: Some(capabilities()), ..input }
}

pub fn create_bus_talk_response_envelope(input: BusTalkResponse) -> BusTalkResponse {
    BusTalkResponse { protocol_version: Some(BUS_PROTOCOL_VERSION), capabilities: Some(capabilities()), ..input }
}

/// Input of `createBusErrorResponse`.
#[derive(Clone, Debug, Default)]
pub struct BusErrorResponseInput {
    pub from_instance: Option<String>,
    pub error: String,
    pub error_code: String,
    pub retryable: bool,
    pub duration_ms: Option<f64>,
}

pub fn create_bus_error_response(input: BusErrorResponseInput) -> BusTalkResponse {
    create_bus_talk_response_envelope(BusTalkResponse {
        success: false,
        text: String::new(),
        from_instance: input.from_instance,
        error: Some(input.error),
        error_code: Some(input.error_code),
        retryable: Some(input.retryable),
        duration_ms: input.duration_ms,
        ..BusTalkResponse::default()
    })
}

/// The response as it is sent.
pub fn bus_talk_response_value(response: &BusTalkResponse) -> Value {
    obj! {
        "success": response.success, "text": response.text.as_str(), "fromInstance" ?: response.from_instance.as_deref(),
        "error" ?: response.error.as_deref(), "errorCode" ?: response.error_code.as_deref(), "retryable" ?: response.retryable,
        "durationMs" ?: response.duration_ms, "protocolVersion" ?: response.protocol_version, "capabilities" ?: response.capabilities.as_ref(),
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.str_prop(key).map(str::to_owned)
}

fn texts(value: &Value, key: &str) -> Option<Vec<String>> {
    Some(value.arr_prop(key)?.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect())
}

pub fn parse_bus_talk_request(body: &str) -> Option<BusTalkRequest> {
    let request = bus_talk_request_schema().ok(&json::parse(body).ok()?)?;
    Some(BusTalkRequest {
        from_instance: text(&request, "fromInstance")?,
        prompt: text(&request, "prompt")?,
        depth: request.i64_prop("depth")?,
        protocol_version: request.i64_prop("protocolVersion"),
        capabilities: texts(&request, "capabilities"),
        ext: request.obj_prop("ext").cloned(),
    })
}

pub fn parse_bus_talk_response(payload: &Value) -> Option<BusTalkResponse> {
    let response = bus_talk_response_schema().ok(payload)?;
    Some(BusTalkResponse {
        success: response.bool_prop("success")?,
        text: text(&response, "text").unwrap_or_default(),
        from_instance: text(&response, "fromInstance"),
        error: text(&response, "error"),
        error_code: text(&response, "errorCode"),
        retryable: response.bool_prop("retryable"),
        duration_ms: response.f64_prop("durationMs"),
        protocol_version: response.i64_prop("protocolVersion"),
        capabilities: texts(&response, "capabilities"),
    })
}
