//! `src/core/redaction.ts`
use tb_js::JsError;
use tb_state::secret_redaction::{redact_secrets, redact_secrets_in_error_detail};

pub fn redact_core_sensitive_text(value: &str) -> String {
    redact_secrets(value)
}

pub fn redact_core_error_detail(error: &JsError) -> String {
    redact_secrets_in_error_detail(error)
}
