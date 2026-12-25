/// A `/btw` in a conversation without a session gets one of these. It is asked once and never continued.
pub const SIDE_QUESTION_SESSION_PREFIX: &str = "tarobot-btw-";

/// Synthetic host IDs request a fresh engine session. Existing native bindings
/// are never renamed. Accept the old prefix for persisted queues and cron runs.
pub fn is_logical_session_id(session_id: &str) -> bool {
    session_id.starts_with("tarobot-") || session_id.starts_with("telegram-")
}
