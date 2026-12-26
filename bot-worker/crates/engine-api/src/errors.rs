//! Errors that callers recognise by class. Build them only through these
//! functions, and test with `error.is(errors::HISTORY_BUSY)`.
use tb_js::string::trim;
use tb_js::{JsError, re};

use crate::AdapterUsage;

pub const INCOMPLETE_RESPONSE: &str = "EngineIncompleteResponseError";
pub const ANTIGRAVITY_COMMAND_INTERRUPTED: &str = "AntigravityCommandStreamInterruptedError";
pub const KIMI_PROMPT_BUSY: &str = "KimiPromptBusyError";
pub const KIMI_PROMPT_FAILURE: &str = "KimiPromptFailureError";
pub const KIMI_TURN_FAILED: &str = "KimiTurnFailedError";
/// Codex has no native history for the thread: deleted, or on another host.
pub const CODEX_THREAD_MISSING: &str = "CodexThreadMissingError";
/// The native history is still there, but Codex put it into its archive.
pub const CODEX_THREAD_ARCHIVED: &str = "CodexThreadArchivedError";
pub const CODEX_MODEL_UNAVAILABLE: &str = "CodexModelUnavailableError";
pub const EXTRA_WORKSPACES_UNSUPPORTED: &str = "ExtraWorkspacesUnsupportedError";
pub const HISTORY_BUSY: &str = "EngineHistoryBusyError";
pub const START_FAILED: &str = "EngineStartError";
pub const TURN_CANCELLED: &str = "EngineTurnCancelledError";
pub const CANCELLATION_UNCONFIRMED: &str = "EngineCancellationUnconfirmedError";
pub const STOP_TOO_LATE: &str = "EngineStopTooLateError";
pub const NATIVE_INPUT_UNSENT: &str = "EngineNativeInputUnsentError";
pub const STEERING_REJECTED: &str = "EngineSteeringRejectedError";
pub const PI_NATIVE_REJECTED: &str = "PiNativeRejectedError";
/// Thrown before any engine side effect starts when a retiring or draining
/// worker defers an unstarted input, so that its receipt rolls back cleanly and
/// the replacement worker can replay it once.
pub const RECEIPT_DEFERRED: &str = "ReceiptDeferredError";

/// Details of an `EngineIncompleteResponseError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Incomplete {
    pub reason: IncompleteReason,
    /// Set only from an engine's terminal request error, never tools or stderr.
    pub invalid_argument: bool,
    /// The native history can rewind to before an earlier input.
    pub native_rewind: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IncompleteReason {
    Placeholder,
    Interrupted,
}

impl Incomplete {
    pub const PLACEHOLDER: Self = Self { reason: IncompleteReason::Placeholder, invalid_argument: false, native_rewind: false };
    pub const INTERRUPTED: Self = Self { reason: IncompleteReason::Interrupted, invalid_argument: false, native_rewind: false };
}

pub fn incomplete(message: impl Into<String>, details: Incomplete) -> JsError {
    JsError::class(&[INCOMPLETE_RESPONSE], message).with_data(details)
}

pub fn incomplete_details(error: &JsError) -> Option<Incomplete> {
    error.is(INCOMPLETE_RESPONSE).then(|| error.data().copied().unwrap_or(Incomplete::INTERRUPTED))
}

pub fn antigravity_command_interrupted(message: impl Into<String>) -> JsError {
    JsError::class(&[ANTIGRAVITY_COMMAND_INTERRUPTED, INCOMPLETE_RESPONSE], message).with_data(Incomplete::INTERRUPTED)
}

pub fn kimi_prompt_busy(cause: Option<JsError>) -> JsError {
    let error = JsError::class(&[KIMI_PROMPT_BUSY], "Kimi did not accept the prompt because another turn is active");
    match cause {
        Some(cause) => error.with_cause(cause),
        None => error,
    }
}

/// `nativeCode` is readable with `error.get_str("nativeCode")`.
pub fn kimi_prompt_failure(native_code: &str, cause: JsError) -> JsError {
    JsError::class(&[KIMI_PROMPT_FAILURE], format!("Kimi prompt failed ({native_code}): {}", cause.message())).with("nativeCode", native_code).with_cause(cause)
}

pub fn kimi_turn_failed(cause: JsError, native_code: Option<&str>) -> JsError {
    let code = native_code.filter(|code| !code.is_empty()).map(|code| format!(" ({code})")).unwrap_or_default();
    let error = JsError::class(&[KIMI_TURN_FAILED, INCOMPLETE_RESPONSE], format!("Kimi turn failed{code}: {}", cause.message()))
        .with_data(Incomplete::INTERRUPTED)
        .with_cause(cause);
    match native_code {
        Some(code) => error.with("nativeCode", code),
        None => error,
    }
}

pub fn codex_model_unavailable(message: impl Into<String>) -> JsError {
    JsError::class(&[CODEX_MODEL_UNAVAILABLE], message)
}

/// `reason` is `engine` or `cli_version`.
pub fn extra_workspaces_unsupported(reason: &'static str) -> JsError {
    let message = if reason == "engine" {
        "This engine cannot use the extra project folders of this group."
    } else {
        "This engine CLI version cannot use the extra project folders of this group. Update the CLI and try again."
    };
    JsError::class(&[EXTRA_WORKSPACES_UNSUPPORTED], message).with("reason", reason)
}

pub fn history_busy() -> JsError {
    JsError::class(&[HISTORY_BUSY], "Native conversation history operation is still in progress")
}

/// The engine's program is gone, ended or stayed silent before it could take a
/// message. `reason` is `missing`, `failed` or `silent`, `detail` the program,
/// its own words or the seconds waited.
pub fn start_failed(message: impl Into<String>, engine_name: &str, reason: &'static str, detail: impl Into<String>) -> JsError {
    JsError::class(&[START_FAILED], message).with("engineName", engine_name).with("reason", reason).with("detail", detail.into())
}

/// What a program wrote last about its failure, without the stack that follows it.
pub fn last_error_line(stderr: &str) -> String {
    let plain = re!(r"\x1b\[[0-9;]*m", "g").replace_all(stderr, "");
    let lines: Vec<&str> = plain.lines().map(trim).filter(|line| !line.is_empty()).collect();
    let told = lines.iter().rfind(|line| re!(r"^(?:\[cause\]: )?(?:[A-Za-z]*Error|error|fatal|panic)\b", "i").test(line));
    let line = told.or(lines.last()).copied().unwrap_or_default();
    line.strip_prefix("[cause]: ").unwrap_or(line).to_owned()
}

pub fn turn_cancelled(message: impl Into<String>) -> JsError {
    JsError::class(&[TURN_CANCELLED], message)
}

/// `reason` is `merged`, `runtime-deadline` or `tool-recovery`.
pub fn cancellation_unconfirmed(cause: Option<JsError>, reason: Option<&'static str>) -> JsError {
    let mut error = JsError::class(&[CANCELLATION_UNCONFIRMED], "Engine cancellation could not be confirmed");
    if let Some(reason) = reason {
        error = error.with("reason", reason);
    }
    match cause {
        Some(cause) => error.with_cause(cause),
        None => error,
    }
}

pub fn stop_too_late() -> JsError {
    JsError::class(&[STOP_TOO_LATE], "Engine turn finished before the stop request arrived")
}

/// `reason` is `not_admitted` or `withdrawn`.
pub fn native_input_unsent(reason: &'static str) -> JsError {
    JsError::class(&[NATIVE_INPUT_UNSENT], format!("Native input was not sent: {reason}")).with("reason", reason)
}

/// `reason` is `queued`, `stale`, `not_ready` or `unsupported`.
pub fn steering_rejected(reason: &'static str) -> JsError {
    JsError::class(&[STEERING_REJECTED], format!("Engine steering rejected: {reason}")).with("reason", reason)
}

/// The requested value is not offered by the Pi session. `reason` is
/// `model-unavailable`, `thinking-unsupported`, `not-found` or `invalid`.
pub fn pi_native_rejected(message: impl Into<String>, reason: &'static str, allowed: Option<Vec<String>>) -> JsError {
    let error = JsError::class(&[PI_NATIVE_REJECTED], message).with("reason", reason);
    match allowed {
        Some(allowed) => error.with("allowed", allowed),
        None => error,
    }
}

const FAILED_TURN_USAGE: &str = "@@tarobird.failedTurnUsage";

/// Remembers what a failed turn still cost, on the error itself.
pub fn with_failed_turn_usage(error: JsError, usage: Option<&AdapterUsage>) -> JsError {
    if let Some(usage) = usage {
        let billed = usage.input_tokens > 0 || usage.output_tokens > 0 || usage.cached_tokens.unwrap_or(0) > 0 || usage.cost_usd.unwrap_or(0.0) > 0.0;
        if billed && let Ok(value) = serde_json::to_value(usage) {
            return error.with_own_property(FAILED_TURN_USAGE, value);
        }
    }
    error
}

pub fn failed_turn_usage(error: &JsError) -> Option<AdapterUsage> {
    let mut current = Some(error);
    for _ in 0..5 {
        let error = current?;
        if let Some(usage) = error.get(FAILED_TURN_USAGE) {
            return serde_json::from_value(usage).ok();
        }
        current = error.cause();
    }
    None
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_on_shared_process_errors_belongs_to_each_turn() {
        let cause = JsError::new("closed");
        let original = JsError::type_error("fixture exit").with_code("EPIPE").with_cause(cause.clone()).with("detail", "fixture");
        let errors = [Some(12), Some(33), None].map(|count| {
            with_failed_turn_usage(original.clone(), count.map(|input_tokens| AdapterUsage { input_tokens, ..Default::default() }).as_ref())
        });
        for error in &errors {
            assert!(error.is("TypeError") && error.has_code("EPIPE") && error.cause().unwrap().same(&cause));
            assert_eq!(error.get_str("detail").as_deref(), Some("fixture"));
        }
        assert_eq!(errors.map(|error| failed_turn_usage(&error).map(|usage| usage.input_tokens)), [Some(12), Some(33), None]);
        assert!(failed_turn_usage(&original).is_none());
    }
}
