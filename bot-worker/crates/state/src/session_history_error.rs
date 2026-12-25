use tb_js::JsError;

/// `new SessionHistoryPendingError()`: a durable history mutation has no final,
/// verified outcome yet. Test for it with `error.is("SessionHistoryPendingError")`.
pub fn session_history_pending_error() -> JsError {
    JsError::class(&["SessionHistoryPendingError"], "history_outcome_pending")
}
