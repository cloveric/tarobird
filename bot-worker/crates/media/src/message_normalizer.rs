//! An App message in the form the turn handling works with.
use tb_engine_api::{EngineOverride, NativeInputObserver};
use tb_js::string::trim;
use tb_js::{AbortController, Value, names, re};

use tb_protocol::slash_command_registry::is_taro_cub_core_slash_command;

names! {
    BridgeChatType { Private = "private", Group = "group" }
    ChatMode { P2p = "p2p", Group = "group", Topic = "topic" }
    AttachmentKind { Image = "image", File = "file", Audio = "audio", Video = "video" }
}

#[derive(Clone)]
pub struct GroupTaskTurn {
    pub id: String,
    pub member_conversation_id: String,
    pub controller: AbortController,
}

/// An attachment as the message lists it. The snake_case spellings of the
/// original belong to the Feishu SDK and are gone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResourceDescriptor {
    /// `type`; anything but an `AttachmentKind` name is skipped.
    pub kind: String,
    pub file_key: Option<String>,
    pub file_name: Option<String>,
    /// A number or its decimal text.
    pub file_size: Option<Value>,
    pub mime: Option<String>,
    pub recording: Option<bool>,
}

/// `CoreIncomingMessage`. In every optional text an empty value counts as
/// absent, except `content` and `asr_routing_text`.
#[derive(Clone, Default)]
pub struct IncomingMessage {
    /// `reviewAdmission: "native"`
    pub native_review_admission: bool,
    pub native_input: Option<NativeInputObserver>,
    pub teamwork_turn: Option<Value>,
    pub teamwork_background: bool,
    pub teamwork_controller: Option<AbortController>,
    pub bot_source: Option<Value>,
    pub agent_bus: Option<Value>,
    pub group_discussion: Option<Value>,
    pub group_schedule: Option<Value>,
    pub group_task: Option<GroupTaskTurn>,
    pub engine_override: Option<EngineOverride>,
    /// Hub-owned dispatcher ticket directory for this conversation's turns.
    pub workspace_override: Option<String>,
    pub message_id: String,
    pub chat_id: String,
    /// `p2p` or a kind of group.
    pub chat_type: String,
    pub chat_mode: Option<ChatMode>,
    pub chat_name: Option<String>,
    pub sender_id: String,
    pub sender_name: Option<String>,
    pub thread_id: Option<String>,
    pub root_id: Option<String>,
    pub reply_to_message_id: Option<String>,
    pub content: Option<String>,
    pub asr_routing_text: Option<String>,
    pub raw_content_type: Option<String>,
    pub resources: Vec<ResourceDescriptor>,
    pub mentions: Vec<Value>,
    pub mention_all: bool,
    pub mentioned_bot: bool,
    pub create_time: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NormalizedAttachment {
    pub kind: AttachmentKind,
    pub file_key: String,
    pub file_name: Option<String>,
    pub file_size: Option<f64>,
    pub mime: Option<String>,
    pub recording: Option<bool>,
    /// The message that actually carries this resource, set when a merged
    /// burst moves attachments onto a message with another id. Downloads must
    /// prefer it.
    pub source_message_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplyContext {
    pub message_id: String,
    pub text: String,
}

/// `CoreNormalizedBridgeMessage`
#[derive(Clone)]
pub struct NormalizedBridgeMessage {
    /// Internal merge marker: no one-to-one native/App message boundary remains.
    pub history_input_merged: bool,
    /// `reviewAdmission: "native"`
    pub native_review_admission: bool,
    pub native_input: Option<NativeInputObserver>,
    pub teamwork_turn: Option<Value>,
    pub teamwork_background: bool,
    pub teamwork_controller: Option<AbortController>,
    pub bot_source: Option<Value>,
    pub agent_bus: Option<Value>,
    pub group_discussion: Option<Value>,
    pub group_schedule: Option<Value>,
    pub group_task: Option<GroupTaskTurn>,
    pub engine_override: Option<EngineOverride>,
    /// Hub-owned dispatcher ticket directory for this conversation's turns.
    pub workspace_override: Option<String>,
    pub message_id: String,
    pub chat_id: String,
    pub chat_mode: Option<ChatMode>,
    pub chat_name: Option<String>,
    pub thread_id: Option<String>,
    pub reply_to_message_id: Option<String>,
    pub sender_id: String,
    pub sender_name: Option<String>,
    pub bridge_chat_id: i64,
    pub bridge_access_chat_id: i64,
    pub bridge_user_id: i64,
    pub bridge_chat_type: BridgeChatType,
    pub conversation_key: String,
    pub access_conversation_key: String,
    pub text: String,
    pub asr_routing_text: Option<String>,
    pub reply_context: Option<ReplyContext>,
    pub mentions: Vec<Value>,
    pub attachments: Vec<NormalizedAttachment>,
    /// Set by `/goal` before the message falls through to a normal engine turn,
    /// so that the run card shows the goal banner.
    pub goal_objective: Option<String>,
}

impl NormalizedBridgeMessage {
    /// `Boolean(normalized.threadId)`
    pub fn in_thread(&self) -> bool {
        self.thread_id.as_deref().is_some_and(|thread| !thread.is_empty())
    }
}

/// FNV-1a over the first UTF-16 unit of every character, as the original
/// computes it; these numbers are stored.
pub fn stable_core_numeric_id(value: &str) -> i64 {
    let mut hash: u32 = 0x811c_9dc5;
    for ch in value.chars() {
        let mut units = [0u16; 2];
        hash ^= u32::from(ch.encode_utf16(&mut units)[0]);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    i64::from(hash & 0x7fff_ffff)
}

fn present(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.is_empty())
}

/// `None` for a group message that was not meant for the Bot.
pub fn normalize_core_message(message: IncomingMessage, require_mention_in_group: bool) -> Option<NormalizedBridgeMessage> {
    let private = message.chat_type == "p2p";
    if !private && require_mention_in_group && !message.mentioned_bot && !message.mention_all && !is_taro_cub_core_slash_command(message.content.as_deref()) {
        return None;
    }
    let group_task = message.group_task.filter(|_| message.bot_source.is_some());
    let conversation_key = match &group_task {
        Some(task) => build_core_group_task_key(&message.chat_id, &task.member_conversation_id, &task.id),
        None => build_core_conversation_key(
            &message.chat_id,
            core_session_thread_id_for_message(&message.chat_type, message.thread_id.as_deref(), message.chat_mode),
        ),
    };
    let access_conversation_key = build_core_conversation_key(&message.chat_id, None);
    let attachments = normalize_core_resources(message.resources);
    let text = build_core_text(message.content.as_deref(), message.raw_content_type.as_deref(), &attachments);
    let native =
        message.native_review_admission && private && message.bot_source.is_none() && message.agent_bus.is_none() && message.group_discussion.is_none();
    Some(NormalizedBridgeMessage {
        history_input_merged: false,
        native_review_admission: native,
        native_input: message.native_input.filter(|_| native),
        teamwork_turn: message.teamwork_turn,
        teamwork_background: message.teamwork_background,
        teamwork_controller: message.teamwork_controller,
        bot_source: message.bot_source,
        agent_bus: message.agent_bus,
        group_schedule: message.group_schedule.filter(|_| message.group_discussion.is_none()),
        group_discussion: message.group_discussion,
        group_task,
        engine_override: message.engine_override,
        workspace_override: present(message.workspace_override),
        chat_mode: message.chat_mode,
        chat_name: present(message.chat_name),
        thread_id: present(message.thread_id),
        reply_to_message_id: present(message.reply_to_message_id),
        sender_name: present(message.sender_name),
        bridge_chat_id: stable_core_numeric_id(&conversation_key),
        bridge_access_chat_id: stable_core_numeric_id(&access_conversation_key),
        bridge_user_id: stable_core_numeric_id(&format!("user:{}", message.sender_id)),
        bridge_chat_type: if private { BridgeChatType::Private } else { BridgeChatType::Group },
        conversation_key,
        access_conversation_key,
        text,
        asr_routing_text: message.asr_routing_text,
        reply_context: None,
        mentions: message.mentions,
        attachments,
        goal_objective: None,
        message_id: message.message_id,
        chat_id: message.chat_id,
        sender_id: message.sender_id,
    })
}

pub fn build_core_conversation_key(chat_id: &str, thread_id: Option<&str>) -> String {
    match thread_id.filter(|thread| !thread.is_empty()) {
        Some(thread) => format!("lark:{chat_id}:{thread}"),
        None => format!("lark:{chat_id}"),
    }
}

pub fn build_core_group_task_key(conversation_id: &str, member_conversation_id: &str, task_id: &str) -> String {
    build_core_conversation_key(conversation_id, Some(&format!("group-task:{member_conversation_id}:{task_id}")))
}

pub fn core_session_thread_id_for_message<'a>(chat_type: &str, thread_id: Option<&'a str>, chat_mode: Option<ChatMode>) -> Option<&'a str> {
    // A real thread in a private chat is an explicit side conversation, so it
    // is isolated. Access control still uses the parent chat key. Groups are
    // isolated by thread only when the chat is in topic-message form.
    if chat_type == "p2p" || chat_mode.unwrap_or(ChatMode::Topic) == ChatMode::Topic { thread_id } else { None }
}

pub fn core_access_conversation_key_from_conversation_key(conversation_key: &str) -> String {
    match re!(r"^lark:([^:]+)(?::.+)?$").exec(conversation_key) {
        Some(found) => build_core_conversation_key(found.at(1), None),
        None => conversation_key.to_owned(),
    }
}

pub fn core_access_chat_id_from_conversation_key(conversation_key: &str) -> i64 {
    stable_core_numeric_id(&core_access_conversation_key_from_conversation_key(conversation_key))
}

fn normalize_core_resources(resources: Vec<ResourceDescriptor>) -> Vec<NormalizedAttachment> {
    let normalize = |resource: ResourceDescriptor| {
        let kind = AttachmentKind::from_name(&resource.kind)?;
        let file_size = resource.file_size.and_then(|size| match size {
            Value::String(text) => re!(r"^\d+$").test(trim(&text)).then(|| trim(&text).parse().ok()).flatten(),
            other => other.as_f64(),
        });
        Some(NormalizedAttachment {
            kind,
            file_key: present(resource.file_key)?,
            file_name: present(resource.file_name),
            file_size: file_size.filter(|size| size.is_finite() && *size >= 0.0),
            mime: present(resource.mime),
            recording: resource.recording,
            source_message_id: None,
        })
    };
    resources.into_iter().filter_map(normalize).collect()
}

/// App user text has no transport envelope, unlike the Feishu original; literal
/// `<lark_context>` tags are user content. `envelope` is therefore always empty.
pub struct MessageContext<'a> {
    pub envelope: &'a str,
    pub body: &'a str,
}

pub fn split_message_context(text: &str) -> MessageContext<'_> {
    MessageContext { envelope: "", body: text }
}

fn build_core_text(content: Option<&str>, raw_content_type: Option<&str>, attachments: &[NormalizedAttachment]) -> String {
    let mut parts = Vec::new();
    let body = trim(content.unwrap_or(""));
    if !body.is_empty() {
        parts.push(match raw_content_type {
            Some("merge_forward") => format!("<forwarded_lark_messages>\n{body}\n</forwarded_lark_messages>"),
            _ => body.to_owned(),
        });
    }
    if !attachments.is_empty() {
        let describe = |attachment: &NormalizedAttachment| {
            let name = attachment.file_name.as_ref().map_or_else(String::new, |name| format!(" {name}"));
            format!("[{}:{}{name}]", attachment.kind.as_str(), attachment.file_key)
        };
        parts.push(attachments.iter().map(describe).collect::<Vec<_>>().join("\n"));
    }
    parts.join("\n\n")
}
