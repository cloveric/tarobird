//! `CoreChannelLike` of `src/core/types.ts`.
use std::rc::Rc;

use async_trait::async_trait;
use bytes::Bytes;
use tb_js::{JsError, Res, Value};
use tb_media::message_normalizer::ChatMode;

use crate::Card;

pub use tb_engine_api::errors::RECEIPT_DEFERRED as RECEIPT_DEFERRED_ERROR;

pub fn receipt_deferred() -> JsError {
    JsError::class(&[RECEIPT_DEFERRED_ERROR], "receipt_deferred")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SendOptions {
    pub reply_to: Option<String>,
    pub reply_in_thread: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    File,
    Audio,
    Video,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::File => "file",
            Self::Audio => "audio",
            Self::Video => "video",
        }
    }
}

/// The second argument of `channel.send`. Every caller passes exactly one kind.
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant, reason = "one value per sent message, moved a few times and never kept in a list")]
pub enum SendInput {
    Text(String),
    Markdown(String),
    Card(Card),
    Post(Value),
    Widget(Value),
    /// `caption` is Markdown shown above the attachment in the same message.
    Media {
        kind: MediaKind,
        source: Bytes,
        file_name: Option<String>,
        caption: Option<String>,
    },
}

/// The id of the message that was sent.
pub type MessageId = String;

/// `prepareConversation`: a group routed to a member's own conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundConversation {
    pub conversation_id: String,
    pub workspace_path: Option<String>,
}

/// `CoreFetchedMessage`
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FetchedMessage {
    pub message_id: String,
    pub message_type: Option<String>,
    pub content: Option<String>,
    pub sender_id: Option<String>,
    pub sender_name: Option<String>,
    pub create_time: Option<String>,
}

pub struct InactiveQuestion {
    pub chat_id: String,
    pub message_id: String,
    pub request_id: String,
    pub card: Card,
}

/// One App conversation surface. The bodies given here are what a caller does
/// when the original's optional method is missing; the App connection
/// overrides all of them, test channels only what they check.
///
/// `channel.stream` is gone: the caller sends the first card and then updates
/// it with `update_card`.
#[async_trait(?Send)]
#[allow(unused_variables, reason = "the names in the default bodies are documentation")]
pub trait CoreChannel {
    async fn send(&self, to: &str, input: SendInput, options: SendOptions) -> Res<MessageId>;
    /// `runPlanRefresh` marks an update of the plan in a finished run card.
    async fn update_card(&self, message_id: &str, card: Card, run_plan_refresh: bool) -> Res;
    async fn recall_message(&self, message_id: &str) -> Res;

    /// Whether the connected Hub shows the live cards of background work.
    fn supports_scoped_run_presentation(&self) -> bool {
        true
    }
    /// Releases ordered ingress once a message has its queue or batch slot.
    fn release_message_admission(&self) {}
    /// This turn has captured its initial config or waits behind active work.
    fn mark_turn_config_ready(&self) {}
    /// A pull may already own this exact message's execution slot.
    fn owns_message_queue_slot(&self, chat_id: &str, message_id: &str) -> bool {
        false
    }
    /// The worker is retiring or draining: unstarted input must be replayed.
    fn should_defer_new_input(&self) -> bool {
        false
    }
    /// Prepares the authenticated session inside the queue.
    async fn prepare_conversation(&self, chat_id: &str) -> Res<Option<BoundConversation>> {
        Ok(None)
    }
    /// Records the terminal outcome (`DeliveryTurnOutcome`) of the current turn
    /// for the delivery receipt, even if publishing the run card failed. Null: a
    /// goal pursuit that outlives this turn owns its run card. The Hub closes the
    /// card of an input whose receipt carries an outcome, so this one carries none.
    fn record_turn_outcome(&self, outcome: Value) {}
    async fn can_steer_conversation(&self, chat_id: &str) -> Res<bool> {
        Ok(true)
    }
    /// Room stop also cancels Hub-dispatched task inputs in separate queues.
    fn stop_group_task_turns(&self, chat_id: &str, message_id: Option<&str>) -> bool {
        false
    }
    async fn conversation_workspace(&self, conversation_id: &str) -> Res<Option<String>> {
        Ok(None)
    }
    /// All folders of a multi-folder group; empty otherwise.
    async fn group_workspaces(&self, conversation_id: &str) -> Res<Vec<String>> {
        Ok(Vec::new())
    }
    /// Returns the reaction id.
    async fn add_reaction(&self, message_id: &str, emoji_type: &str) -> Res<String>;
    async fn remove_reaction(&self, message_id: &str, reaction_id: &str) -> Res;
    async fn remove_reaction_by_emoji(&self, message_id: &str, emoji_type: &str) -> Res<bool>;
    /// Stores a picture for a card of the running turn and returns its key.
    /// `None`: this channel shows pictures only as messages of their own.
    async fn upload_image(&self, body: Bytes) -> Res<Option<String>> {
        Ok(None)
    }
    async fn download_resource(&self, file_key: &str) -> Res<Bytes>;
    /// The same, but only for an attachment of this message or of the one it
    /// replies to.
    async fn download_message_resource(&self, message_id: &str, file_key: &str) -> Res<Bytes> {
        self.download_resource(file_key).await
    }
    async fn close_inactive_question(&self, input: InactiveQuestion) -> Res<bool> {
        Ok(false)
    }
    async fn fetch_message(&self, message_id: &str) -> Res<Option<FetchedMessage>> {
        Ok(None)
    }
    async fn get_chat_mode(&self, chat_id: &str) -> Res<ChatMode>;
}

pub type Channel = Rc<dyn CoreChannel>;

/// `CardActionEvent`: someone pressed something on a card.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CardActionEvent {
    pub receipt_id: Option<String>,
    pub message_id: String,
    pub chat_id: String,
    /// `operator.openId`
    pub operator_id: String,
    /// `{ tag, name?, value, option?, options?, form_value }`. The original's
    /// `raw` repeats the same action.
    pub action: Value,
}
