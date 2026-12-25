use tb_js::warn;

use crate::audit_log::{AuditEvent, append_audit_event};

/// `label` names the event in the log line when it cannot be written; the
/// usual one is "audit event".
pub async fn append_audit_event_best_effort(state_dir: &str, event: AuditEvent, label: &str) {
    if let Err(error) = append_audit_event(state_dir, event).await {
        warn!("Failed to persist {label}: {}", error.message());
    }
}
