//! What the host may say about a problem: short, on one line, and never with a
//! launch token.
use tb_js::re;
use tb_js::string::{tail16, trim};

pub(super) fn redact_startup_credentials(value: &str) -> String {
    re!(r"([?&]token=)[^&#\s]+", "gi").replace_all(value, "$1[REDACTED]")
}

pub(super) fn clean_diagnostic(value: &str) -> String {
    let line = re!(r"\s+", "g").replace_all(&redact_startup_credentials(value), " ");
    tail16(trim(&line), 1_000).to_owned()
}

/// `formatDiagnosticError`, of the error's message.
pub(super) fn diagnostic_text(message: &str) -> String {
    let text = clean_diagnostic(message);
    if text.is_empty() { "unknown error".into() } else { text }
}
