#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationLogScope {
    pub message_thread_id: Option<i64>,
    pub conversation_key: String,
}

pub fn get_conversation_key(chat_id: i64, message_thread_id: Option<i64>) -> String {
    match message_thread_id {
        Some(thread) => format!("chat:{chat_id}:topic:{thread}"),
        None => format!("chat:{chat_id}"),
    }
}

pub fn get_normalized_conversation_key(chat_id: i64, message_thread_id: Option<i64>, conversation_key: Option<&str>) -> String {
    conversation_key.map_or_else(|| get_conversation_key(chat_id, message_thread_id), str::to_owned)
}

pub fn get_conversation_log_scope(chat_id: i64, message_thread_id: Option<i64>, conversation_key: Option<&str>) -> ConversationLogScope {
    ConversationLogScope { message_thread_id, conversation_key: get_normalized_conversation_key(chat_id, message_thread_id, conversation_key) }
}

/// Each side is (chat id, message thread id).
pub fn is_same_conversation(left: (i64, Option<i64>), right: (i64, Option<i64>)) -> bool {
    left == right
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_chats_topics_and_explicit_conversations() {
        assert_eq!(get_conversation_key(-100, Some(7)), "chat:-100:topic:7");
        assert_eq!(get_normalized_conversation_key(5, None, None), "chat:5");
        assert_eq!(get_normalized_conversation_key(5, None, Some("lark:x")), "lark:x");
        assert_eq!(get_conversation_log_scope(5, Some(0), None).conversation_key, "chat:5:topic:0");
        assert!(!is_same_conversation((1, None), (1, Some(0))));
    }
}
