//! Abort reasons with a meaning of their own, compared by identity.
use tb_js::{AbortSignal, JsError};

use crate::process_tree::KillOptions;

thread_local! {
    static APP_USER_STOP: JsError = JsError::new("Task was stopped by user");
    static TEAMWORK_STOP: JsError = JsError::new("Teamwork input was stopped");
}

/// An in-process marker set only by an authorized App user-stop action.
/// Shutdown, timeouts and Feishu/Telegram retain their existing grace period.
pub fn app_user_stop_reason() -> JsError {
    APP_USER_STOP.with(Clone::clone)
}

/// Scoped cancellation must not fall back to killing a shared process.
pub fn teamwork_stop_reason() -> JsError {
    TEAMWORK_STOP.with(Clone::clone)
}

pub fn is_app_user_stop(signal: Option<&AbortSignal>) -> bool {
    stopped_for(signal, &app_user_stop_reason())
}

pub fn is_teamwork_stop(signal: Option<&AbortSignal>) -> bool {
    stopped_for(signal, &teamwork_stop_reason())
}

fn stopped_for(signal: Option<&AbortSignal>, reason: &JsError) -> bool {
    signal.is_some_and(|signal| signal.is_aborted() && signal.reason().is_some_and(|actual| actual.same(reason)))
}

pub const APP_STOP_PROCESS_GRACE_MS: u64 = 650;

/// Keep native CLI cleanup bounded after an explicit App stop. The process-tree
/// helper still attempts SIGTERM first and checks PID identity before SIGKILL.
pub fn app_stop_kill_options(signal: Option<&AbortSignal>) -> Option<KillOptions> {
    is_app_user_stop(signal).then(|| KillOptions::grace(APP_STOP_PROCESS_GRACE_MS))
}
