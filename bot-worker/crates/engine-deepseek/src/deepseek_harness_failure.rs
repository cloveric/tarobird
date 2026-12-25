//! `src/codex/deepseek-harness-failure.ts`
pub use tb_engine_kit::error_classification::DEEPSEEK_INVALID_TOOL_ARGUMENTS_MESSAGE;
use tb_js::json::safe_integer;
use tb_js::{JsError, Value, re};

/// Keep vendor-defined status codes separate from arbitrary upstream messages.
const TURN_CODES: &[&str] = &[
    "ABORTED",
    "ACCOUNT_QUOTA",
    "ACCOUNT_SIGN_IN_REQUIRED",
    "ACCOUNT_TOKEN_INVALID",
    "AUTH",
    "CLIENT_UPGRADE_REQUIRED",
    "CONTENT_REFUSED",
    "CONTEXT_WINDOW_EXCEEDED",
    "DISCOVERY_FAILED",
    "DISCOVERY_UNSUPPORTED",
    "DUPLICATE_ADAPTER",
    "DUPLICATE_DIRECTORY",
    "DUPLICATE_DISCOVERY",
    "EMPTY_RESPONSE",
    "FILES_API",
    "IMAGE_OFFLOAD_REQUIRED",
    "INVALID_ADAPTER",
    "INVALID_CATALOG",
    "INVALID_CONFIG",
    "INVALID_CREDENTIAL",
    "INVALID_DIRECTORY",
    "INVALID_DISCOVERY",
    "INVALID_MODEL_CONTEXT",
    "INVALID_MODEL_INFO",
    "INVALID_MODEL_MAX_TOKENS",
    "INVALID_MODEL_REASONING",
    "INVALID_PREPARED_CALL",
    "INVALID_REPLAY_STATE",
    "INVALID_REQUEST",
    "INVALID_RESPONSE",
    "INVALID_TOOL_ARGUMENTS",
    "MALFORMED_RESPONSE",
    "MISSING_CREDENTIAL",
    "MODEL_SWITCH_COMPACTION_FAILED",
    "MODEL_UNSUPPORTED",
    "NO_ADAPTER",
    "NO_CREDENTIAL_STORE",
    "NO_DISCOVERY",
    "PI_AI_ERROR",
    "QUOTA",
    "RATE_LIMIT",
    "REGISTRATION_DISPOSED",
    "REQUEST_EXTENSION",
    "REQUEST_HEADERS",
    "SERVER",
    "STREAM_CLOSED",
    "TIMEOUT",
    "TOOL_ACTIVATION_FAILED",
    "TOOL_REGISTRY_UNAVAILABLE",
    "TRANSPORT",
    "UNKNOWN",
    "UNKNOWN_MODEL",
    "UNSTORABLE_PROVIDER_ID",
    "UNSUPPORTED_CONTENT",
    "UNSUPPORTED_OPTION",
    "UNSUPPORTED_REASONING_EFFORT",
];
const RPC_CODES: [&str; 7] = ["internal", "not_found", "bad_request", "gateway/internal", "session/agent-busy", "session/writer-held", "transport/timeout"];
const TERMINAL_STATUSES: [&str; 6] = ["error", "max-tokens", "refusal", "blocked", "interrupted", "forked"];

/// The new provider diagnostics can quote the tool name and complete argument text.
pub fn safe_deep_seek_failure_message<'a>(message: &'a str, turn_code: Option<&Value>) -> &'a str {
    if turn_code.and_then(Value::as_str) == Some("INVALID_TOOL_ARGUMENTS") {
        return DEEPSEEK_INVALID_TOOL_ARGUMENTS_MESSAGE;
    }
    if re!(r#"^(?:DeepSeek Harness agent failed: )?Tool call "[\s\S]*\r?\n\r?\nReceived arguments:\r?\n"#).test(message) {
        // An untyped notice can be sanitized without claiming a confirmed terminal status.
        return "DeepSeek Harness reported invalid model-generated tool arguments";
    }
    message
}

pub const DEEPSEEK_RUN_FAILURE: &str = "DeepSeekHarnessRunFailure";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureOrigin {
    TurnEnd,
    ReplyStream,
    AgentError,
    ResultDelivery,
    PromptRpc,
}

impl FailureOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TurnEnd => "turn-end",
            Self::ReplyStream => "reply-stream",
            Self::AgentError => "agent-error",
            Self::ResultDelivery => "result-delivery",
            Self::PromptRpc => "prompt-rpc",
        }
    }
}

/// The engine process is gone, so nothing more comes for what ran in it.
pub const EXITED_ERROR: &str = "DeepSeekHarnessExitedError";

/// The fields of a `DeepSeekHarnessRunFailure`; its code is the error's code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunFailure {
    pub origin: FailureOrigin,
    pub status: &'static str,
    pub http_status: Option<u16>,
}

#[derive(Default)]
pub struct FailureEvidence<'a> {
    pub code: Option<&'a Value>,
    pub http_status: Option<&'a Value>,
    pub cause: Option<JsError>,
}

/// `new DeepSeekHarnessRunFailure(message, origin, status, evidence)`
pub fn run_failure(message: &str, origin: FailureOrigin, status: &str, evidence: FailureEvidence) -> JsError {
    use FailureOrigin::*;
    let message = match origin {
        TurnEnd => safe_deep_seek_failure_message(message, evidence.code),
        AgentError => safe_deep_seek_failure_message(message, None),
        _ => message,
    };
    let given = evidence.code.and_then(Value::as_str);
    let (status, code, http_status) = match origin {
        TurnEnd => (
            TERMINAL_STATUSES.into_iter().find(|known| *known == status).unwrap_or("unknown"),
            given.filter(|code| TURN_CODES.contains(code) || re!(r"^HTTP_[45]\d{2}$").test(code)),
            evidence.http_status.and_then(safe_integer).filter(|status| (100..=599).contains(status)).map(|status| status as u16),
        ),
        ReplyStream | PromptRpc => (
            match (origin, status) {
                (PromptRpc, _) => "rejected",
                (_, "ended") => "ended",
                _ => "error",
            },
            given.filter(|code| RPC_CODES.contains(code)),
            None,
        ),
        ResultDelivery => ("completed", None, None),
        AgentError => ("unconfirmed", None, None),
    };
    let mut error = JsError::class(&[DEEPSEEK_RUN_FAILURE], message).with_data(RunFailure { origin, status, http_status });
    if let Some(code) = code {
        error = error.with_code(code);
    }
    if let Some(cause) = evidence.cause {
        error = error.with_cause(cause);
    }
    error.set("origin", origin.as_str());
    error.set("status", status);
    if let Some(http_status) = http_status {
        error.set("httpStatus", http_status);
    }
    error
}

/// `error instanceof DeepSeekHarnessRunFailure`
pub fn run_failure_details(error: &JsError) -> Option<RunFailure> {
    error.data::<RunFailure>().copied()
}
