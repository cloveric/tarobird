//! Whether a failed turn may be sent again.
use std::rc::Rc;

use tb_engine_api::{AdapterUsage, Locale};
use tb_js::{AbortSignal, JsError, Promise, re};

use crate::error_classification::{Failure, FailureCategory, classify_failure};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineRetryReason {
    Capacity,
    Connection,
    RateLimit,
}

impl EngineRetryReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Capacity => "capacity",
            Self::Connection => "connection",
            Self::RateLimit => "rate-limit",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryMode {
    /// Rejected before execution.
    Input,
    /// Terminal failure with retained native context.
    Continue,
}

pub type ReconcileTools = Rc<dyn Fn(Vec<String>, Option<AbortSignal>, Option<Locale>) -> Promise<()>>;

#[derive(Clone)]
pub struct EngineRetryReceipt {
    /// Native session containing this request; never an inferred or replacement session.
    pub session_id: String,
    pub mode: RetryMode,
    pub reason: EngineRetryReason,
    /// Foreground ended, but native child work is not confirmed terminal. The
    /// host records usage/context and withholds continuation for this receipt.
    pub unfinished_work: bool,
    /// Read-only, same-turn reconciliation of observed tools. Only the adapter
    /// can publish terminal tool events; this never authorizes replay or input.
    pub reconcile_tools: Option<ReconcileTools>,
    /// Release the adapter's recovery lease even when the bridge rejects it.
    pub release_tools: Option<Rc<dyn Fn()>>,
    pub retry_after_ms: Option<u64>,
    pub usage: Option<AdapterUsage>,
}

pub const ENGINE_RETRYABLE: &str = "EngineRetryableError";

/// Only adapters with proof that the foreground turn ended or was never admitted
/// may construct this error. A dead socket, timeout or matching log line alone
/// does not prove that remote work stopped.
pub fn engine_retryable_error(message: impl Into<String>, retry: EngineRetryReceipt, cause: Option<JsError>) -> JsError {
    let error = JsError::class(&[ENGINE_RETRYABLE], message).with_data(retry);
    match cause {
        Some(cause) => error.with_cause(cause),
        None => error,
    }
}

/// `error.retry` of an `EngineRetryableError`.
pub fn engine_retry_receipt(error: &JsError) -> Option<&EngineRetryReceipt> {
    error.data()
}

/// Classify only the provider failure, excluding historic subprocess diagnostics.
/// The caller still supplies the native admission/termination proof.
pub fn engine_retry_reason<'a>(error: impl Into<Failure<'a>>) -> Option<EngineRetryReason> {
    let message = match error.into() {
        Failure::Error(error) => error.message().to_owned(),
        Failure::Text(text) => text.to_owned(),
        // `String(error)` of an object, list or number names no failure.
        Failure::Value(_) => String::new(),
    };
    let text = message.split("\n\n[engine diagnostics]").next().unwrap_or_default();
    match classify_failure(&JsError::new(text)) {
        FailureCategory::EngineRateLimit => return Some(EngineRetryReason::RateLimit),
        FailureCategory::EngineBackend => {
            let capacity = re!("capacity|overload|529", "i").test(text);
            return Some(if capacity { EngineRetryReason::Capacity } else { EngineRetryReason::Connection });
        }
        FailureCategory::Unknown | FailureCategory::EngineCli => {}
        _ => return None,
    }
    re!(r"\b(?:502|503|504)\b|\b(?:ECONNRESET|ECONNREFUSED|ETIMEDOUT|ENETUNREACH|EHOSTUNREACH|EAI_AGAIN)\b|stream disconnected before completion|connection reset|network (?:error|unavailable)|fetch failed|error (?:sending|decoding) (?:request|response)", "i")
        .test(text)
        .then_some(EngineRetryReason::Connection)
}
