//! Errors and replay digest of native Kimi history operations.
use tb_engine_api::HistoryRejection;
use tb_engine_kit::acp_history_replay::AcpHistoryReplay;
use tb_js::{JsError, json::ValueExt, re};

pub const KIMI_HISTORY: &str = "KimiHistoryError";

pub fn kimi_history_error(reason: HistoryRejection) -> JsError {
    JsError::class(&[KIMI_HISTORY], format!("Kimi history {reason}")).with_data(reason)
}

/// `new KimiHistoryReplay(sessionId)`
pub fn kimi_history_replay(session_id: &str) -> AcpHistoryReplay {
    AcpHistoryReplay::new(session_id, || kimi_history_error(HistoryRejection::NotReady))
}

pub fn kimi_history_rejection(error: &JsError) -> HistoryRejection {
    if error.is(KIMI_HISTORY) {
        return error.data().copied().unwrap_or(HistoryRejection::NotReady);
    }
    let details = error.get("data").and_then(|data| data.str_prop("details").map(str::to_owned)).unwrap_or_default();
    let text = format!("{} {details}", error.message());
    if re!(r"unknown session|session.*not found|no such session", "i").test(&text) {
        HistoryRejection::SourceMissing
    } else if re!(r"in use by another|busy|active turn|in.flight turn", "i").test(&text) {
        HistoryRejection::Busy
    } else if re!(r"unsupported|method not found|does not support", "i").test(&text) {
        HistoryRejection::Unsupported
    } else {
        HistoryRejection::NotReady
    }
}
