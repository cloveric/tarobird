//! Wire protocol of `pi --mode rpc`, verified against Pi 1.5.2 (rpc-types.ts and
//! recorded frames). Records are strict LF-delimited JSON; U+2028/U+2029 are
//! valid inside strings and never split a record. Parsing is tolerant: unknown
//! fields and unknown event types pass through so a newer Pi does not break us.
use std::borrow::Cow;

use serde::Serialize;
use tb_engine_kit::BoundedJsonlDecoder;
use tb_engine_kit::secret_redaction::redact_secrets;
use tb_js::json::{self, ValueExt, parse, stringify};
use tb_js::string::{head16, len16, trim, trim_start};
use tb_js::{JsError, Map, Value, obj, re};

pub use crate::pi_tree_reply::PI_TREE_NODES;
use crate::pi_tree_reply::{flat_tree, parse_deep_tree_reply};

/// `{ provider, modelId }`
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiModelRef {
    pub provider: String,
    pub model_id: String,
}

impl PiModelRef {
    pub fn new(provider: impl Into<String>, model_id: impl Into<String>) -> Self {
        Self { provider: provider.into(), model_id: model_id.into() }
    }

    pub fn to_value(&self) -> Value {
        obj! { "provider": self.provider.as_str(), "modelId": self.model_id.as_str() }
    }
}

/// A reply to a command. The data of `get_tree` is in the flat form described
/// in `pi_tree_reply`.
#[derive(Clone, Debug, PartialEq)]
pub struct PiResponseFrame {
    pub id: Option<String>,
    pub command: String,
    pub success: bool,
    /// `Null` when there is none.
    pub data: Value,
    pub error: Option<String>,
}

/// One session event as Pi sent it. `kind` is its type; an event type this
/// build does not know has the kind `unknown` and is kept so callers can log or
/// ignore it.
#[derive(Clone, Debug, PartialEq)]
pub struct PiSessionEvent {
    pub known: bool,
    pub raw: Value,
}

impl PiSessionEvent {
    pub fn kind(&self) -> &str {
        if self.known { self.raw.str_prop("type").unwrap_or("unknown") } else { "unknown" }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiExtensionUiRequest {
    pub id: String,
    pub timeout: Option<f64>,
    pub method: PiUiMethod,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PiUiMethod {
    Select {
        title: String,
        options: Vec<String>,
    },
    Confirm {
        title: String,
        message: String,
    },
    Input {
        title: String,
        placeholder: Option<String>,
    },
    Editor {
        title: String,
        prefill: Option<String>,
    },
    /// `kind`: info, warning or error.
    Notify {
        message: String,
        kind: Option<String>,
    },
    SetStatus {
        key: String,
        text: Option<String>,
    },
    /// `placement`: aboveEditor or belowEditor.
    SetWidget {
        key: String,
        lines: Option<Vec<String>>,
        placement: Option<String>,
    },
    SetTitle {
        title: String,
    },
    SetEditorText {
        text: String,
    },
}

/// `{"type":"extension_ui_response","id":…,"value":…}`
#[derive(Clone, Debug, PartialEq)]
pub struct PiExtensionUiResponse {
    pub id: String,
    pub answer: PiUiAnswer,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PiUiAnswer {
    Value(String),
    Confirmed(bool),
    Cancelled,
}

impl PiExtensionUiResponse {
    pub fn cancelled(id: &str) -> Self {
        Self { id: id.to_owned(), answer: PiUiAnswer::Cancelled }
    }

    pub fn to_value(&self) -> Value {
        let mut record = obj! { "type": "extension_ui_response", "id": self.id.as_str() };
        let (key, value) = match &self.answer {
            PiUiAnswer::Value(value) => ("value", Value::from(value.as_str())),
            PiUiAnswer::Confirmed(confirmed) => ("confirmed", Value::from(*confirmed)),
            PiUiAnswer::Cancelled => ("cancelled", Value::from(true)),
        };
        record[key] = value;
        record
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PiFrame {
    Response(PiResponseFrame),
    Event(PiSessionEvent),
    ExtensionUi(PiExtensionUiRequest),
    /// `json` or `shape`
    Invalid(&'static str),
}

fn is_message(value: Option<&Value>) -> bool {
    value.is_some_and(|value| value.str_prop("role").is_some())
}

fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    value?.as_array()?.iter().map(|item| item.as_str().map(str::to_owned)).collect()
}

/// `undefined` and `null` are fine; anything else has to fit.
fn optional(value: Option<&Value>, check: impl Fn(&Value) -> bool) -> bool {
    value.is_none_or(|value| value.is_null() || check(value))
}

/// Whether the event has the fields this build reads; `None` for a type it
/// does not know.
fn check_event(kind: &str, frame: &Value) -> Option<bool> {
    let string = |key: &str| frame.str_prop(key).is_some();
    let boolean = |key: &str| frame.bool_prop(key).is_some();
    let number = |key: &str| frame.f64_prop(key).is_some();
    let string_array = |key: &str| frame.arr_prop(key).is_some_and(|items| items.iter().all(Value::is_string));
    let typed = |key: &str| frame.prop(key).is_some_and(|value| value.str_prop("type").is_some());
    Some(match kind {
        "agent_start" | "turn_start" | "summarization_retry_finished" => true,
        "agent_end" => frame.arr_prop("messages").is_some() && boolean("willRetry"),
        "agent_settled" => boolean("aborted"),
        "turn_end" => is_message(frame.prop("message")) && frame.arr_prop("toolResults").is_some(),
        "message_start" | "message_end" => is_message(frame.prop("message")),
        "message_update" => typed("assistantMessageEvent"),
        "tool_execution_start" | "tool_execution_update" => string("toolCallId") && string("toolName"),
        "tool_execution_end" => string("toolCallId") && string("toolName") && boolean("isError"),
        "queue_update" => string_array("steering") && string_array("followUp"),
        "entry_appended" => typed("entry"),
        "session_info_changed" => optional(frame.prop("name"), Value::is_string),
        "thinking_level_changed" => string("level"),
        "compaction_start" => string("reason"),
        "compaction_end" => string("reason") && boolean("aborted") && boolean("willRetry"),
        "auto_retry_start" => number("attempt") && number("maxAttempts") && number("delayMs") && string("errorMessage"),
        "auto_retry_end" => boolean("success") && number("attempt"),
        "summarization_retry_scheduled" => number("attempt") && number("maxAttempts") && number("delayMs"),
        "summarization_retry_attempt_start" => string("source"),
        "bash_execution_update" => string("delta"),
        "extension_error" => string("extensionPath") && string("event") && string("error"),
        _ => return None,
    })
}

fn narrow_extension_ui(frame: &Value) -> Option<PiExtensionUiRequest> {
    let id = frame.str_prop("id").filter(|id| !id.is_empty())?;
    let method = frame.str_prop("method")?;
    let timeout_ok = optional(frame.prop("timeout"), Value::is_number);
    let text = |key: &str| frame.str_prop(key).map(str::to_owned);
    let text_or_none = |key: &str| optional(frame.prop(key), Value::is_string).then(|| text(key));
    let method = match method {
        "select" if timeout_ok => PiUiMethod::Select { title: text("title")?, options: strings(frame.prop("options"))? },
        "confirm" if timeout_ok => PiUiMethod::Confirm { title: text("title")?, message: text_or_none("message")?.unwrap_or_default() },
        "input" if timeout_ok => PiUiMethod::Input { title: text("title")?, placeholder: text_or_none("placeholder")? },
        "editor" => PiUiMethod::Editor { title: text("title")?, prefill: text_or_none("prefill")? },
        "notify" => PiUiMethod::Notify { message: text("message")?, kind: text("notifyType") },
        "setStatus" => PiUiMethod::SetStatus { key: text("statusKey")?, text: text_or_none("statusText")? },
        "setWidget" => {
            let lines = match frame.prop("widgetLines").filter(|lines| !lines.is_null()) {
                Some(lines) => Some(strings(Some(lines))?),
                None => None,
            };
            PiUiMethod::SetWidget { key: text("widgetKey")?, lines, placement: text("widgetPlacement") }
        }
        "setTitle" => PiUiMethod::SetTitle { title: text("title")? },
        "set_editor_text" => PiUiMethod::SetEditorText { text: text("text")? },
        _ => return None,
    };
    Some(PiExtensionUiRequest { id: id.to_owned(), timeout: frame.f64_prop("timeout"), method })
}

/// Classify one stdout record. Never fails.
pub fn parse_pi_frame(line: &str) -> PiFrame {
    let parsed = match parse(line) {
        Ok(parsed) => parsed,
        // A long session nests deeper than the JSON reader goes.
        Err(_) => match parse_deep_tree_reply(line) {
            Some(parsed) => parsed,
            None => return PiFrame::Invalid("json"),
        },
    };
    let Some(kind) = parsed.str_prop("type") else { return PiFrame::Invalid("shape") };
    match kind {
        "response" => {
            let (Some(command), Some(success)) = (parsed.str_prop("command"), parsed.bool_prop("success")) else { return PiFrame::Invalid("shape") };
            if !optional(parsed.prop("id"), Value::is_string) || !optional(parsed.prop("error"), Value::is_string) {
                return PiFrame::Invalid("shape");
            }
            let (command, id) = (command.to_owned(), parsed.str_prop("id").map(str::to_owned));
            let error = parsed.str_prop("error").map(str::to_owned);
            let data = match parsed {
                Value::Object(mut frame) => frame.shift_remove("data").unwrap_or_default(),
                _ => Value::Null,
            };
            let data = if command == "get_tree" && success { flat_tree(data) } else { data };
            PiFrame::Response(PiResponseFrame { id, command, success, data, error })
        }
        "extension_ui_request" => narrow_extension_ui(&parsed).map_or(PiFrame::Invalid("shape"), PiFrame::ExtensionUi),
        _ => match check_event(kind, &parsed) {
            Some(false) => PiFrame::Invalid("shape"),
            known => PiFrame::Event(PiSessionEvent { known: known.is_some(), raw: parsed }),
        },
    }
}

pub const PI_FRAME_TOO_LARGE: &str = "PiFrameTooLargeError";

/// `get_messages` and `get_entries` return whole transcripts, inline images included.
pub const PI_MAX_FRAME_BYTES: usize = 256 * 1024 * 1024;

pub fn pi_jsonl_decoder(max_frame_bytes: usize) -> BoundedJsonlDecoder {
    BoundedJsonlDecoder::new(max_frame_bytes, move || {
        JsError::class(&[PI_FRAME_TOO_LARGE], format!("Pi RPC record exceeds {max_frame_bytes} bytes")).with("limitBytes", max_frame_bytes)
    })
}

/// Cut to at most `units` UTF-16 code units without ending inside a surrogate
/// pair. Lengths here are budgets in code units (file names, RPC fields);
/// counting characters instead would let a name of astral characters grow to
/// twice the units and four bytes each.
pub fn pi_clip(value: &str, units: usize) -> &str {
    head16(value, units)
}

pub fn encode_pi_record(record: &Value) -> String {
    let mut line = stringify(record);
    line.push('\n');
    line
}

/// With no usable model Pi 1.5.2 reports a placeholder object instead of omitting the field.
pub fn is_pi_placeholder_model(model: Option<&Value>) -> bool {
    let field = |key| model.and_then(|model| model.str_prop(key)).unwrap_or("");
    let (provider, id) = (field("provider"), field("id"));
    provider.is_empty() || id.is_empty() || (provider == "unknown" && id == "unknown")
}

pub fn to_pi_model_ref(model: Option<&Value>) -> Option<PiModelRef> {
    if is_pi_placeholder_model(model) {
        return None;
    }
    let model = model?;
    Some(PiModelRef::new(model.str_prop("provider")?, model.str_prop("id")?))
}

/// Two known models that are the same one.
pub fn same_pi_model(a: Option<&PiModelRef>, b: Option<&PiModelRef>) -> bool {
    a.is_some() && a == b
}

/// `PiErrorKind`: `no-model`, `auth`, `model-unavailable`, `busy`,
/// `compacting` or `other`.
pub type PiErrorKind = &'static str;

/// Pi reuses "Model not found" for an unknown model and for a provider without credentials.
pub fn classify_pi_error(message: &str) -> PiErrorKind {
    // "No API key found for the selected model" is the no-model case; with a provider or model named it is that provider's sign-in.
    if re!(r"^No API key found for the selected model|No models? available|No model selected", "i").test(message) {
        "no-model"
    } else if re!(r"Authentication failed for|No API key (?:found )?for ", "i").test(message) {
        "auth"
    } else if re!(r"^Model not found: ", "i").test(message) {
        "model-unavailable"
    } else if re!(r"already processing", "i").test(message) {
        "busy"
    } else if re!(r"compaction is in progress", "i").test(message) {
        "compacting"
    } else {
        "other"
    }
}

/// `stripVTControlCharacters` of Node 24
fn strip_vt_control_characters(text: &str) -> Cow<'_, str> {
    if !text.contains(['\u{1b}', '\u{9b}']) {
        return text.into();
    }
    let ansi = re!(r"(?:\x1B\][\s\S]*?(?:\x07|\x1B\x5C|\x9C))|[\x1B\x9B][[\]()#;?]*(?:\d{1,4}(?:[;:]\d{0,4})*)?[\dA-PR-TZcf-nq-uy=><~]", "g");
    ansi.replace_all(text, "").into()
}

/// Plain App presentation of terminal-styled extension output. Keep ordinary
/// text, paths, tabs/newlines and emoji joiners; remove terminal and bidi controls.
pub fn pi_display_text(message: &str) -> String {
    let removed = |ch: char| {
        matches!(ch, '\0'..='\x08' | '\x0b' | '\x0c' | '\x0e'..='\x1f' | '\x7f'..='\u{9f}'
            | '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    strip_vt_control_characters(message).replace(removed, "")
}

macro_rules! token {
    () => {
        r#"[^\s"'`()<>|]"#
    };
}
macro_rules! separator {
    () => {
        r"[\\/]"
    };
}
/// More words of the same path: whitespace, then a word that still contains a separator.
macro_rules! continuation {
    () => {
        concat!(r"(?:[ \t]+", token!(), "*", separator!(), token!(), "*)*")
    };
}
/// Not preceded by a word character, ":" or "/": that would be a URL, a ratio such as 3/4, or the middle of a path.
macro_rules! lead {
    () => {
        r"(?<![\w:/\\.])"
    };
}

fn last_segment(value: &str) -> String {
    // A path that ends at an account directory would leave the account name as its last segment.
    if re!(r"^(?:file:[\\/]{2,3})?(?:[A-Za-z]:)?[\\/](?:users|home)[\\/][^\\/]+[\\/]?$", "i").test(value) {
        return "…".to_owned();
    }
    let separators = ['\\', '/'];
    let name = value.trim_end_matches(separators).rsplit(separators).next().unwrap_or("");
    if name.is_empty() { "…".to_owned() } else { format!("…/{name}") }
}

fn reduce_paths(line: &str) -> String {
    // A quoted path may contain spaces; reduce everything inside the quotes. At least two separators:
    // a quoted slash command such as '/login x' is not a path.
    let quoted = re!(r#"(['"`])((?:file:[\\/]{2,3}|[A-Za-z]:[\\/]|\\\\|\/|(?:\.\.[\\/])+)[^'"`\n]*[\\/][^'"`\n]*)\1"#, "g");
    let mut result = quoted.replace_all_with(line, |found| format!("{0}{1}{0}", found.at(1), last_segment(found.at(2))));
    let patterns = [
        // file: URLs.
        re!(concat!("file:", separator!(), "{2,3}", token!(), "+", continuation!()), "gi"),
        // Windows drive and UNC paths: the root alone is enough to recognise them.
        re!(concat!(lead!(), "(?:[A-Za-z]:", separator!(), r"|\\\\)", token!(), "*", continuation!()), "g"),
        // POSIX absolute paths with at least two segments (a lone "/word" is a slash command or a top-level name).
        re!(concat!(lead!(), "/", token!(), "+", separator!(), token!(), "*", continuation!()), "g"),
        // Relative paths that climb out of the working directory.
        re!(concat!(lead!(), r"(?:\.\.", separator!(), ")+", token!(), "*", continuation!()), "g"),
    ];
    for pattern in patterns {
        result = pattern.replace_all_with(&result, |found| last_segment(found.at(0)));
    }
    result
}

pub const PI_ERROR_TEXT_LIMIT: usize = 600;

/// Native error text can embed absolute local paths (Pi's bundled docs, the
/// owner's home directory) and terminal-only advice ("Use /login"). Paths are
/// reduced to their last segment, lines that are only a path or terminal advice
/// are dropped, and the result is bounded.
///
/// An unquoted path that contains spaces has no reliable end. Following words
/// are taken as part of it while they still contain a separator, so directory
/// names go; over-reduction is the safe side.
pub fn sanitize_pi_error_text(message: &str, limit: usize) -> String {
    let text = redact_secrets(&pi_display_text(message)).replace("\r\n", "\n").replace('\r', "\n");
    let text = re!(r"[ \t]*Run '\/login[^'\n]*' to re-authenticate\.?", "gi").replace_all(&text, "");
    let advice = [
        re!(r"^See:?$", "i"),
        re!(r"^Use \/login\b", "i"),
        re!(r"^Run '\/login", "i"),
        re!(r#"^Hint: Start without extensions using ["']pi -ne["']\.?$"#, "i"),
    ];
    let lines: Vec<String> = text
        .split('\n')
        .map(trim)
        .filter(|line| !line.is_empty() && !advice.iter().any(|pattern| pattern.test(line)))
        .map(reduce_paths)
        // A line that was nothing but a path (a docs reference) carries no meaning once reduced.
        .filter(|line| !re!(r"^…(?:\/[^\s]*)?$").test(line))
        .collect();
    let text = one_line(&lines.join(" "));
    if len16(&text) > limit { format!("{}…", pi_clip(&text, limit - 1)) } else { text }
}

/// `text.replace(/\s+/g, " ").trim()`
pub(crate) fn one_line(text: &str) -> String {
    text.split(tb_js::string::is_space).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ")
}

/// A model request that Pi reports as failed: an assistant message with
/// `stopReason: "error"`. Pi's providers word it as `<Label> API error (<status>): <body>`,
/// `<status>: <body>` or an SDK's `<status> <message>`; the body is usually the
/// provider's JSON error (pi-ai `utils/error-body.js`), cut at 4000 characters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PiProviderFailure {
    /// HTTP status, from Pi's own label or a status field of the parsed body; never from numbers in prose.
    pub status: Option<u16>,
    /// The provider's own short code or error type (`model_not_found`), from the parsed body.
    pub code: Option<String>,
    /// The provider's `message`, only when the body parsed as JSON: its own words, with
    /// long key-shaped strings masked, at most 200 characters.
    pub reason: Option<String>,
    /// The text reads as a lost connection (for classification only; it is not shown).
    pub connection: bool,
}

impl PiProviderFailure {
    pub fn to_value(&self) -> Value {
        obj! {
            "status" ?: self.status,
            "code" ?: self.code.as_deref(),
            "reason" ?: self.reason.as_deref(),
            "connection" ?: self.connection.then_some(true),
        }
    }
}

const REASON_LIMIT: usize = 200;

fn http_status(value: Option<&Value>) -> Option<u16> {
    let number = match value? {
        Value::String(text) => status_text(text)?.into(),
        number => number.as_f64()?,
    };
    (number.fract() == 0.0 && (400.0..=599.0).contains(&number)).then_some(number as u16)
}

fn status_text(text: &str) -> Option<u16> {
    (text.len() == 3 && text.bytes().all(|digit| digit.is_ascii_digit())).then(|| text.parse().ok())?
}

/// `message`, code and status of `{error: {...}}` or a flat error object (OpenAI, Anthropic, Google).
fn provider_error_fields(record: &Map<String, Value>) -> PiProviderFailure {
    let code = |key: &str| {
        let field = record.get(key)?.as_str()?;
        (re!(r"^[A-Za-z][A-Za-z0-9_]{0,63}$").test(field) && field != "error").then(|| field.to_owned())
    };
    let status = ["status", "statusCode", "code"].into_iter().find_map(|key| http_status(record.get(key)));
    if let Some(inner) = record.get("error").and_then(Value::as_object).map(provider_error_fields)
        && inner.reason.is_some()
    {
        return PiProviderFailure { code: inner.code.or_else(|| code("code")).or_else(|| code("type")), status: inner.status.or(status), ..inner };
    }
    let message = record.get("message").and_then(Value::as_str).filter(|message| !trim(message).is_empty());
    PiProviderFailure { status, code: code("code").or_else(|| code("type")).or_else(|| code("status")), reason: message.map(str::to_owned), connection: false }
}

/// A key-shaped string: a word of key characters (letters, digits, `+ / = _ -`, dots between)
/// with a stretch of at least 24 characters between `-` and `.` that mixes upper case, lower
/// case and digits, or is at least 32 hex digits. Model names (`deepseek-ai/DeepSeek-V3`)
/// have no stretch that long.
fn is_key_shaped(word: &str) -> bool {
    word.split(['-', '.']).any(|part| {
        let has = |check: fn(&u8) -> bool| part.as_bytes().iter().any(check);
        part.len() >= 24
            && ((has(u8::is_ascii_lowercase) && has(u8::is_ascii_uppercase) && has(u8::is_ascii_digit))
                || (part.len() >= 32 && part.bytes().all(|byte| byte.is_ascii_hexdigit())))
    })
}

/// The provider's message as shown: control characters removed, key-shaped strings masked, at most 200 characters.
fn provider_reason(message: &str) -> String {
    // A word of key characters; dots only between them, so a sentence's full stop stays.
    let text = re!(r"[A-Za-z0-9+/=_-]+(?:\.[A-Za-z0-9+/=_-]+)*", "g")
        .replace_all_with(&one_line(&pi_display_text(message)), |word| if is_key_shaped(word.at(0)) { "[redacted]".to_owned() } else { word.at(0).to_owned() });
    if text.chars().count() > REASON_LIMIT { text.chars().take(REASON_LIMIT - 1).chain(['…']).collect() } else { text }
}

/// The provider's status, code and message, read from what Pi reported.
pub fn pi_provider_failure(raw: &str) -> PiProviderFailure {
    let head = re!(r"^\s*(?:[^\n(]{1,80}\((\d{3})\)\s*:\s*|(\d{3})(?::\s*|\s+))").exec(raw);
    let mut status = head.as_ref().and_then(|head| head.get(1).or_else(|| head.get(2))).and_then(status_text).filter(|status| (400..=599).contains(status));
    let rest = head.filter(|_| status.is_some()).map_or(raw, |head| &raw[head.end()..]);
    // Only a body that is one JSON document is read; anything else is not shown at all.
    let mut fields = PiProviderFailure::default();
    if trim_start(rest).starts_with('{')
        && let Ok(Value::Object(body)) = json::parse(rest)
    {
        fields = provider_error_fields(&body);
    }
    status = status.or(fields.status);
    let connection = re!(
        r"\b(?:ECONNRESET|ECONNREFUSED|ETIMEDOUT|ENETUNREACH|EHOSTUNREACH|EAI_AGAIN|ENOTFOUND)\b|connection (?:error|reset|refused|closed)|fetch failed|socket hang up|network (?:error|unavailable)|stream disconnected",
        "i"
    );
    PiProviderFailure {
        status,
        code: fields.code,
        reason: fields.reason.map(|message| provider_reason(&message)).filter(|reason| !reason.is_empty()),
        connection: status.is_none() && connection.test(raw),
    }
}

/// How TaroBird serves a command of Pi's terminal UI (`PiBuiltinRoute`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiBuiltinRoute {
    /// Native RPC command.
    Rpc,
    /// Native, through the bridge extension.
    Bridge,
    /// TaroBird implements the equivalent.
    Host,
    /// Needs a terminal or is presentation only, so it is declined with an explanation.
    Terminal,
}

/// Commands the Pi terminal UI handles itself. They are not session commands:
/// sent through `prompt` they would reach the model as prose.
pub const PI_TUI_BUILTIN_COMMANDS: [(&str, PiBuiltinRoute); 27] = {
    use PiBuiltinRoute::{Bridge, Host, Rpc, Terminal};
    [
        ("settings", Host),
        ("model", Rpc),
        ("thinking", Rpc),
        ("scoped-models", Host),
        ("login", Terminal),
        ("logout", Terminal),
        ("new", Host),
        ("resume", Host),
        ("name", Rpc),
        ("session", Rpc),
        ("tree", Bridge),
        ("fork", Rpc),
        ("clone", Rpc),
        ("compact", Rpc),
        ("import", Host),
        ("export", Rpc),
        ("share", Terminal),
        ("bug", Terminal),
        ("copy", Rpc),
        ("trust", Host),
        ("reload", Bridge),
        ("hotkeys", Terminal),
        ("changelog", Terminal),
        ("quit", Host),
        ("debug", Terminal),
        ("arminsayshi", Terminal),
        ("dementedelves", Terminal),
    ]
};

pub fn pi_builtin_route(name: &str) -> Option<PiBuiltinRoute> {
    PI_TUI_BUILTIN_COMMANDS.iter().find(|(command, _)| *command == name).map(|(_, route)| *route)
}

/// The name and arguments of a command.
///
/// Split "/name rest" the way Pi does (agent-session.ts:2270): the name ends at
/// the first space character only. "/model\nfoo" is prose to Pi, not a command.
pub fn parse_pi_slash_command(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('/').filter(|rest| !rest.starts_with('/'))?;
    let (name, args) = rest.split_once(' ').unwrap_or((rest, ""));
    if name.is_empty() || name.contains(|ch: char| matches!(ch, '\\' | '/') || tb_js::string::is_space(ch)) {
        return None;
    }
    Some((name, trim(args)))
}
