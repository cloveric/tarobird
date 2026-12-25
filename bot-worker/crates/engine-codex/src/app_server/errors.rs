//! How the app-server refuses or fails, and what each of it proves.
use tb_engine_api::HistoryRejection;
use tb_engine_api::errors::{CODEX_THREAD_ARCHIVED, CODEX_THREAD_MISSING, Incomplete, IncompleteReason, incomplete};
use tb_engine_kit::turn_retry::EngineRetryReason;
use tb_js::json::ValueExt;
use tb_js::{JsError, Value, re};

pub const NO_CODEX_THREAD: &str = "This chat has no Codex thread yet, so it has no goal";

const REQUEST_TIMEOUT: &str = "CodexAppServerRequestTimeoutError";
const THREAD_READ_TIMEOUT: &str = "ThreadReadTimeoutError";
const ACTIVE_WRITER_CONFLICT: &str = "CodexActiveWriterConflictError";
/// Without a name of its own, so it shows as a plain `Error`.
const REPLY: &[&str] = &["Error", "CodexAppServerReplyError"];

/// The child a timed out request belonged to.
struct FromGeneration(u64);

pub(super) fn request_timeout(message: String, child_generation: u64) -> JsError {
    JsError::class(&[REQUEST_TIMEOUT], message).with_data(FromGeneration(child_generation))
}

pub(super) fn thread_read_timeout(message: String, child_generation: u64) -> JsError {
    JsError::class(&[THREAD_READ_TIMEOUT, REQUEST_TIMEOUT], message).with_data(FromGeneration(child_generation))
}

/// The child generation of a timed out request.
pub(super) fn timed_out_generation(error: &JsError) -> Option<u64> {
    error.is(REQUEST_TIMEOUT).then(|| error.data::<FromGeneration>().map(|from| from.0))?
}

pub(super) fn is_thread_read_timeout(error: &JsError) -> bool {
    error.is(THREAD_READ_TIMEOUT)
}

/// How the app-server says that it has neither this thread loaded nor a rollout for it.
pub(super) fn says_thread_gone(message: &str) -> bool {
    re!("thread not found|no rollout found", "i").test(message)
}

pub(super) fn thread_missing(thread_id: &str, detail: &str) -> JsError {
    JsError::class(&[CODEX_THREAD_MISSING], format!("Codex thread {thread_id} no longer exists: {detail}")).with("threadId", thread_id)
}

/// codex-cli 0.180.0 on resuming a thread whose history was archived.
pub(super) fn says_thread_archived(message: &str) -> bool {
    re!(r"^session \S+ is archived\b", "i").test(message)
}

pub(super) fn thread_archived(thread_id: &str, detail: &str) -> JsError {
    JsError::class(&[CODEX_THREAD_ARCHIVED], format!("Codex thread {thread_id} is archived: {detail}")).with("threadId", thread_id)
}

/// The app-server answered a request, and the answer was an error. Anything else that fails a request is not an answer.
/// `code` is the native JSON-RPC error code, when the reply carried a numeric one.
pub(super) fn reply(message: &str, code: Option<f64>) -> JsError {
    let error = JsError::class(REPLY, message);
    match code {
        // A whole number is stored as one: whoever compares the code (the quota reader) expects -32603, not -32603.0.
        Some(code) if code.fract() == 0.0 && code.abs() < 9e15 => error.with("jsonRpcCode", code as i64),
        Some(code) => error.with("jsonRpcCode", code),
        None => error,
    }
}

pub(super) fn is_reply(error: &JsError) -> bool {
    error.is(REPLY[1])
}

pub(super) fn reply_code(error: &JsError) -> Option<f64> {
    is_reply(error).then(|| error.get("jsonRpcCode")?.as_f64())?
}

/// turn/steer refusals of codex-cli 0.170.0, verified against a loopback
/// provider (issue #62): the provider never received the text. Exact match
/// only; every other reply remains an uncertain outcome.
pub(super) fn is_steer_turn_refusal(error: &JsError) -> bool {
    reply_code(error) == Some(-32600.0)
        && (error.message() == "no active turn to steer" || re!(r"^expected active turn id `[^`]*` but found `[^`]*`$", "").test(error.message()))
}

/// How an app-server says that it does not have a method at all.
pub(super) fn says_method_missing(message: &str) -> bool {
    re!("unknown variant|method not found|unknown method", "i").test(message)
}

/// Why the app-server refused a fork or a revert, from its own words (codex-cli 0.170.0).
pub(super) fn history_refusal_reason(message: &str) -> HistoryRejection {
    if says_thread_gone(message) || re!("thread not loaded", "i").test(message) {
        HistoryRejection::SourceMissing
    } else if re!("turn not found", "i").test(message) {
        HistoryRejection::AnchorUnavailable
    } else if re!("in-progress turn", "i").test(message) {
        HistoryRejection::Busy
    } else if says_method_missing(message) {
        HistoryRejection::Unsupported
    } else {
        HistoryRejection::NotReady
    }
}

/// Retryable provider failures from Codex's structured `codexErrorInfo` (0.163
/// schema). Quota, auth, policy, context, sandbox and unknown variants stay fatal.
pub fn codex_transient_retry_reason(info: &Value) -> Option<EngineRetryReason> {
    use EngineRetryReason::{Capacity, Connection, RateLimit};
    match info.as_str() {
        Some("serverOverloaded") => return Some(Capacity),
        Some("rateLimitExceeded") => return Some(RateLimit),
        Some("internalServerError") => return Some(Connection),
        Some(_) => return None,
        None => {}
    }
    let entries = info.as_object().filter(|entries| entries.len() == 1)?;
    let (kind, detail) = entries.iter().next()?;
    if !matches!(kind.as_str(), "httpConnectionFailed" | "responseStreamConnectionFailed" | "responseStreamDisconnected" | "responseTooManyFailedAttempts") {
        return None;
    }
    match detail.prop("httpStatusCode") {
        None | Some(Value::Null) => Some(Connection),
        Some(status) => match status.as_f64()? {
            429.0 => Some(RateLimit),
            529.0 => Some(Capacity),
            status if (500.0..=599.0).contains(&status) => Some(Connection),
            _ => None,
        },
    }
}

/// Codex's own `badRequest` on a failed foreground turn. In 0.170.0
/// (`core/src/session/turn.rs`, `protocol/src/error.rs` at rust-v0.170.0) a turn
/// ends with it when the provider refused an input itself: an invalid image
/// ("Invalid image in your last message") or audio the model cannot take. That
/// input stays in the thread, so later turns are refused too. A provider's plain
/// HTTP 400 arrives as `other`, context overflow as `contextWindowExceeded` and a
/// missing model as `modelNotFound`; none of them is this. Only the structured
/// code decides, never the message, stderr or tool output.
pub(super) fn input_rejection(failure: &JsError, turn: Option<&Value>, error_info: Option<&Value>, rewindable: bool) -> Option<JsError> {
    let refused = turn_status(turn) == Some("failed") && error_info.and_then(Value::as_str) == Some("badRequest");
    refused.then(|| incomplete(failure.message(), Incomplete { reason: IncompleteReason::Interrupted, invalid_argument: true, native_rewind: rewindable }))
}

pub(super) fn turn_status(turn: Option<&Value>) -> Option<&str> {
    turn?.str_prop("status")
}

pub(super) fn read_codex_error_info(error: Option<&Value>) -> Option<Value> {
    error?.prop("codexErrorInfo").filter(|info| !info.is_null()).cloned()
}

/// Another process, or this Bot's own child, owns the thread's writer lock.
pub(super) struct WriterConflict {
    pub child_generation: u64,
    pub is_own_child: bool,
}

pub(super) fn active_writer_conflict(message: String, conflict: WriterConflict) -> JsError {
    JsError::class(&[ACTIVE_WRITER_CONFLICT], message).with_data(conflict)
}

pub(super) fn writer_conflict(error: &JsError) -> Option<&WriterConflict> {
    error.is(ACTIVE_WRITER_CONFLICT).then(|| error.data())?
}

/// True when another process still owns Codex's cross-process thread writer lock.
pub(super) fn is_active_writer_conflict(error: &JsError) -> bool {
    re!("already has an active writer", "i").test(error.message())
}

pub(super) fn is_unsupported_service_tier_param(error: &JsError) -> bool {
    re!(r"(?:unknown\s+field|invalid\s+params|unexpected\s+field|unrecognized).*(?:serviceTier|service_tier)|(?:serviceTier|service_tier).*(?:unknown|invalid|unsupported)", "i")
        .test(error.message())
}

/// `error.message` of a protocol error object plus its structured code.
pub(super) fn read_error_message(value: Option<&Value>) -> Option<String> {
    let error = value.filter(|value| value.is_object())?;
    let message = tb_js::string::trim(error.str_prop("message").unwrap_or_default());
    let info = match error.prop("codexErrorInfo") {
        Some(Value::String(info)) => tb_js::string::trim(info),
        Some(Value::Object(info)) => info.keys().next().map(String::as_str).unwrap_or_default(),
        Some(Value::Array(info)) if !info.is_empty() => "0",
        _ => "",
    };
    match (message, info) {
        ("", "") => None,
        ("", info) => Some(format!("Codex error code: {info}")),
        (message, "") => Some(message.to_owned()),
        (message, info) => Some(format!("{message}\nCodex error code: {info}")),
    }
}

pub(super) const TURN_FAILED: &str = "Codex turn failed.";

pub(super) fn read_turn_error_message(turn: Option<&Value>) -> Option<String> {
    let turn = turn?;
    read_error_message(turn.prop("error")).or_else(|| (turn_status(Some(turn)) == Some("failed")).then(|| TURN_FAILED.to_owned()))
}
