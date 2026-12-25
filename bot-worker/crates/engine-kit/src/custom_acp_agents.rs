//! `src/runtime/custom-acp-agents.ts`: agents the owner added, and what every
//! ACP reply is checked for. Probing an agent and writing the file are the
//! Hub's work and not here.
use tb_js::json::{ValueExt, safe_integer};
use tb_js::string::{head16, trim};
use tb_js::{JsError, Res, Value, json, obj, z};
use tb_protocol::custom_agents::{custom_agent_arg_schema, custom_agent_capabilities_schema, custom_agent_id_schema, custom_agent_path_schema};

use crate::paths::HOST;
use crate::text_decoder::Utf8Decoder;

pub const CUSTOM_AGENTS_READ: &str = "CustomAgentsReadError";

/// `new CustomAgentsReadError()`
pub fn custom_agents_read_error() -> JsError {
    JsError::class(&[CUSTOM_AGENTS_READ], "custom_agents_unavailable")
}

tb_js::schema! {
    pub fn stored_custom_agent_schema() = z::strict([
        ("id", custom_agent_id_schema()),
        ("name", z::string().trim().min(1).max(80)),
        ("protocol", z::literal("acp-stdio")),
        ("executable", custom_agent_path_schema()),
        ("args", z::array(custom_agent_arg_schema()).max(32)),
        ("cwd", z::string().trim().max(4096).optional()),
        ("verifiedAt", z::number().int().nonnegative().nullable()),
        ("capabilities", custom_agent_capabilities_schema().nullable()),
    ]);
    pub fn stored_custom_agents_file_schema() = z::strict([
        ("version", z::literal(1)),
        ("agents", z::array(stored_custom_agent_schema()).max(64)),
        ("receipt", z::strict([
            ("requestId", z::string()), ("revision", z::string()), ("fingerprint", z::string().optional()),
        ]).nullable().default(Value::Null)),
    ]);
}

/// The parts of a stored agent an adapter starts it with.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredCustomAgent {
    pub id: String,
    pub name: String,
    pub executable: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub verified_at: Option<i64>,
    /// `CustomAgentCapabilities`
    pub capabilities: Option<Value>,
}

impl StoredCustomAgent {
    fn of(row: &Value) -> Option<Self> {
        let text = |key: &str| row.str_prop(key).map(str::to_owned);
        Some(Self {
            id: text("id")?,
            name: text("name")?,
            executable: text("executable")?,
            args: row.arr_prop("args")?.iter().filter_map(|arg| arg.as_str().map(str::to_owned)).collect(),
            cwd: text("cwd"),
            verified_at: row.get("verifiedAt").and_then(safe_integer),
            capabilities: row.get("capabilities").filter(|value| !value.is_null()).cloned(),
        })
    }
}

pub fn custom_agents_file(host_dir: &str) -> String {
    HOST.join(&[host_dir, "custom-agents.json"])
}

/// The checked file (`{ version, agents, receipt }`), empty when there is none.
pub fn read_custom_agents_file(host_dir: &str) -> Res<Value> {
    let raw = match std::fs::read(custom_agents_file(host_dir)) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(json!({ "version": 1, "agents": [], "receipt": null })),
        Err(_) => return Err(custom_agents_read_error()),
    };
    let parsed = tb_js::json::parse(&String::from_utf8_lossy(&raw)).ok();
    parsed.and_then(|value| stored_custom_agents_file_schema().ok(&value)).ok_or_else(custom_agents_read_error)
}

pub fn read_custom_agent_by_id(host_dir: &str, agent_id: &str) -> Res<Option<StoredCustomAgent>> {
    let stored = read_custom_agents_file(host_dir)?;
    let row = stored.arr_prop("agents").and_then(|agents| agents.iter().find(|agent| agent.str_prop("id") == Some(agent_id)));
    Ok(row.and_then(StoredCustomAgent::of))
}

pub const SUPPORTED_ACP_PROTOCOL_VERSION: i64 = 1;

/// Lines of JSON from any pieces of output, also when a character is split
/// between two of them. Blank lines are left out, the others trimmed.
#[derive(Default)]
pub struct Utf8LineDecoder {
    decoder: Utf8Decoder,
    buffer: String,
}

impl Utf8LineDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let text = self.decoder.write(chunk);
        self.buffer.push_str(&text);
        let Some(end) = self.buffer.rfind('\n') else { return Vec::new() };
        let rest = self.buffer.split_off(end + 1);
        lines_of(&std::mem::replace(&mut self.buffer, rest))
    }

    /// The last line, when the output did not end with a line break.
    pub fn flush(&mut self) -> Vec<String> {
        let rest = self.decoder.end();
        self.buffer.push_str(&rest);
        lines_of(&std::mem::take(&mut self.buffer))
    }
}

fn lines_of(text: &str) -> Vec<String> {
    text.split('\n').map(trim).filter(|line| !line.is_empty()).map(str::to_owned).collect()
}

/// JSON-RPC 2.0 §5: a response has `jsonrpc: "2.0"` and either a `result` or a
/// well-formed `error` (`{ code: integer, message: string }`), never both and
/// never neither.
pub fn is_valid_acp_json_rpc_response(parsed: &Value) -> bool {
    if parsed.str_prop("jsonrpc") != Some("2.0") {
        return false;
    }
    match (parsed.get("result"), parsed.get("error")) {
        (Some(_), None) => true,
        (None, Some(error)) => {
            let code = error.f64_prop("code");
            code.is_some_and(|code| code.fract() == 0.0) && error.str_prop("message").is_some()
        }
        _ => false,
    }
}

/// `CustomAgentCapabilities` from an `initialize` result, `None` for another
/// protocol version. Fails when the agent describes itself in a way the schema
/// does not accept.
pub fn parse_acp_initialize_capabilities(result: &Value) -> Res<Option<Value>> {
    if result.f64_prop("protocolVersion") != Some(SUPPORTED_ACP_PROTOCOL_VERSION as f64) {
        return Ok(None);
    }
    let nothing = Value::Null;
    let part = |value: &Value, key: &str| value.get(key).filter(|value| value.is_object()).cloned().unwrap_or(Value::Null);
    let caps = result.get("agentCapabilities").filter(|caps| caps.is_object()).unwrap_or(&nothing);
    let (session, prompt, permission, info) =
        (part(caps, "sessionCapabilities"), part(caps, "promptCapabilities"), part(caps, "permissionCapabilities"), part(result, "agentInfo"));
    let on = |value: &Value, key: &str| value.bool_prop(key) == Some(true);
    let named = |value: &Value, key: &str| value.str_prop(key).map(trim).map(str::to_owned);

    let mut models = Vec::new();
    for item in caps.arr_prop("models").or_else(|| result.arr_prop("models")).into_iter().flatten() {
        let (id, label) = match item {
            Value::String(id) => (Some(trim(id).to_owned()), None),
            other => (named(other, "id").or_else(|| named(other, "modelId")), named(other, "label").or_else(|| named(other, "name"))),
        };
        if let Some(id) = id.filter(|id| !id.is_empty()) {
            models.push(obj! { "id": id, "label" ?: label.filter(|label| !label.is_empty()) });
        }
        if models.len() >= 128 {
            break;
        }
    }
    let about = |key: &str, max: usize| named(&info, key).filter(|text| !text.is_empty()).map(|text| head16(&text, max).to_owned());
    let lists = session.get("list").is_some_and(|list| *list == true || list.is_object() || list.is_array());
    let capabilities = obj! {
        "protocolVersion": SUPPORTED_ACP_PROTOCOL_VERSION,
        "agentName" ?: about("name", 128),
        "agentTitle" ?: about("title", 128),
        "agentVersion" ?: about("version", 64),
        "loadSession": on(caps, "loadSession"),
        "listSessions": lists,
        "toolApprovals": on(caps, "toolApprovals") || on(&permission, "requestPermission"),
        "modelSelection": on(caps, "modelSelection") || !models.is_empty(),
        "models": models,
        "imagePrompt": on(&prompt, "image"),
        "audioPrompt": on(&prompt, "audio"),
        "embeddedContext": on(&prompt, "embeddedContext"),
    };
    custom_agent_capabilities_schema().parse(&capabilities).map(Some)
}
