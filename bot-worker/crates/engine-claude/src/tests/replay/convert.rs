//! The adapter's answers as the original's objects.
use tb_engine_api::errors::{IncompleteReason, incomplete_details};
use tb_engine_api::*;
use tb_engine_kit::turn_retry::{RetryMode, engine_retry_receipt};
use tb_js::{JsError, Map, Value, json, json::stringify};

pub fn object(entries: impl IntoIterator<Item = (&'static str, Option<Value>)>) -> Value {
    Value::Object(entries.into_iter().filter_map(|(key, value)| Some((key.to_owned(), value?))).collect::<Map<String, Value>>())
}

/// A value that serialises to the original's object.
pub fn plain<T: serde::Serialize>(value: &T) -> Value {
    serde_json::from_str(&stringify(value)).unwrap()
}

pub fn some<T: serde::Serialize>(value: &Option<T>) -> Option<Value> {
    value.as_ref().map(plain)
}

pub fn flag(value: bool) -> Option<Value> {
    value.then_some(Value::Bool(true))
}

pub fn error(error: &JsError) -> Value {
    let incomplete = incomplete_details(error);
    let reason = match incomplete {
        Some(details) => Some(if details.reason == IncompleteReason::Placeholder { "placeholder" } else { "interrupted" }.to_owned()),
        None => error.get_str("reason"),
    };
    let retry = engine_retry_receipt(error).map(|retry| {
        object([
            ("sessionId", Some(json!(retry.session_id))),
            ("mode", Some(json!(if retry.mode == RetryMode::Input { "input" } else { "continue" }))),
            ("reason", Some(json!(retry.reason.as_str()))),
            ("unfinishedWork", flag(retry.unfinished_work)),
            ("retryAfterMs", some(&retry.retry_after_ms)),
            ("usage", some(&retry.usage)),
        ])
    });
    json!({ "$error": object([
        ("name", Some(json!(error.name()))),
        ("message", Some(json!(error.message()))),
        ("code", error.code().map(|code| json!(code))),
        ("reason", reason.map(Value::String)),
        ("nativeRewind", flag(incomplete.is_some_and(|details| details.native_rewind))),
        ("requestRejection", incomplete.is_some_and(|details| details.invalid_argument).then(|| json!("invalid-argument"))),
        ("retry", retry),
    ]) })
}

pub fn response(response: &AdapterResponse) -> Value {
    object([
        ("text", Some(json!(response.text))),
        ("finalTextScope", response.segment.then(|| json!("segment"))),
        ("sessionId", some(&response.session_id)),
        ("usage", some(&response.usage)),
        ("nativeGoal", response.native_goal.clone()),
    ])
}

pub fn quota(result: &QuotaResult) -> Value {
    object([("revision", Some(json!(result.revision))), ("snapshot", Some(result.snapshot.clone())), ("proof", result.proof.clone())])
}

pub fn history_state(state: &HistoryState) -> Value {
    object([
        ("fork", state.fork.map(|(whole, anchored)| json!({ "whole": whole, "anchored": anchored }))),
        ("rewind", state.rewind.map(Value::Bool)),
        ("head", Some(json!(state.head))),
        ("blocked", some(&state.blocked)),
    ])
}

pub fn history_result(result: &HistoryResult) -> Value {
    match result {
        HistoryResult::Applied { session_id, head, boundary, excluded_input_ids } => object([
            ("outcome", Some(json!("applied"))),
            ("sessionId", Some(json!(session_id))),
            ("head", Some(json!(head))),
            ("boundary", Some(plain(boundary))),
            ("excludedInputIds", some(excluded_input_ids)),
        ]),
        HistoryResult::Rejected { reason, detail } => object([("outcome", Some(json!("rejected"))), ("reason", Some(plain(reason))), ("detail", some(detail))]),
        HistoryResult::Unknown { detail, candidate_session_id } => {
            object([("outcome", Some(json!("unknown"))), ("detail", some(detail)), ("candidateSessionId", some(candidate_session_id))])
        }
    }
}

pub fn speed(state: &ObservedSpeed) -> Value {
    object([
        ("live", Some(json!(state.live))),
        ("model", some(&state.model)),
        ("configured", state.configured.map(|tier| json!(tier.as_str()))),
        ("effective", state.effective.map(|tier| json!(tier.as_str()))),
        ("effectiveStatus", some(&state.effective_status)),
        ("reason", some(&state.reason)),
        ("reasonCode", some(&state.reason_code)),
        ("fastModeState", state.fast_mode_state_on.map(|on| json!(if on { "on" } else { "off" }))),
        ("fastModeDisabledReason", some(&state.fast_mode_disabled_reason)),
        ("fastModeEnabled", some(&state.fast_mode_enabled)),
        ("fastModeActive", some(&state.fast_mode_active)),
        ("fastModeSupported", some(&state.fast_mode_supported)),
        ("busy", some(&state.busy)),
    ])
}

pub fn restart(outcome: RestartOutcome) -> Value {
    json!({ "outcome": outcome.as_str() })
}
