/// Synthetic host IDs request a fresh engine session. Existing native bindings
/// are never renamed. Accept the old prefix for persisted queues and cron runs.
pub fn is_logical_session_id(session_id: &str) -> bool {
    session_id.starts_with("tarobot-") || session_id.starts_with("telegram-")
}
