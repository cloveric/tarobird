//! `src/core/turn-termination.ts`
use tb_engine_api::errors::{CANCELLATION_UNCONFIRMED, STOP_TOO_LATE, TURN_CANCELLED};
use tb_engine_kit::engine_recovery::RECOVERY_TIMEOUT;
use tb_js::{AbortSignal, JsError, number, re};

/// Minutes are whole numbers; `f64` holds whatever an engine writes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CoreTurnTermination {
    Interrupted,
    IdleTimeout { minutes: f64 },
    RuntimeLimit { minutes: f64 },
    Error,
}

/// Classify why an engine turn ended in error so the run card can show the
/// right terminal marker: user/stop interruption, an idle-timeout auto-stop
/// (the adapter kills a turn that goes silent for N minutes), a configured
/// elapsed runtime-limit stop, or a real error.
pub fn classify_core_turn_termination(error: &JsError, signal: Option<&AbortSignal>) -> CoreTurnTermination {
    if [CANCELLATION_UNCONFIRMED, STOP_TOO_LATE, RECOVERY_TIMEOUT].into_iter().any(|class| error.is(class)) {
        return CoreTurnTermination::Error;
    }
    if error.is(TURN_CANCELLED) {
        return CoreTurnTermination::Interrupted;
    }
    let text = error.message().to_lowercase();
    // The number has only digits and at most one dot.
    let rounded = |digits: &str| number::round(digits.parse().unwrap_or(0.0));
    if let Some(idle) = re!(r"inactive after (\d+(?:\.\d+)?)\s*minute").exec(&text) {
        return CoreTurnTermination::IdleTimeout { minutes: rounded(idle.at(1)) };
    }
    if !re!(r"waiting for (?:office|document)_(?:render|convert|recalculate);", "i").test(&text)
        && let Some(limit) = re!(r"\b(?:turn|swarm) timed out after\s+(\d+(?:\.\d+)?)\s*minute").exec(&text)
    {
        return CoreTurnTermination::RuntimeLimit { minutes: rounded(limit.at(1)) };
    }
    // "stopped by user" / "task was stopped" are our adapters' explicit user-stop
    // messages. A bare "aborted" also appears in engine-INTERNAL AbortErrors (e.g.
    // reconnect exhaustion), so it only counts as a user interruption when the
    // caller's abort signal actually fired.
    if signal.is_some_and(AbortSignal::is_aborted) || re!(r"\b(stopped by user|task was stopped)\b").test(&text) {
        return CoreTurnTermination::Interrupted;
    }
    CoreTurnTermination::Error
}
