//! What every team command knows about its message, how it answers and what it
//! writes down with `tb_delivery::shared::turn_bookkeeping`.
//!
//! The commands only run for the App here, which takes an answer of any length
//! in one message. The original cuts answers into pieces of 4000 characters for
//! Telegram; `chunkCount` in the logs is therefore always 1.
use std::rc::Rc;

use tb_core_api::{BusDelegateInput, BusTalkResponse, DelegateToInstance, TurnInput, TurnResponse};
use tb_delivery::shared::turn_bookkeeping::{self, AuditDetail, TurnContext};
pub use tb_delivery::shared::turn_bookkeeping::{CommandMessage, OnHandleOutcome, SendMessage};
use tb_engine_api::{AdapterResponse, AdapterUsage, ApprovalHandler, EventSink, Locale};
use tb_js::json::{Map, Value};
use tb_js::promise::LocalFuture;
use tb_js::{AbortSignal, JsError, Res, time};
use tb_media::chat_queue::{ChatQueue, EnqueueOptions};
use tb_state::timeline_log::{TimelineEvent, TimelineEventType};

use crate::bus_client::delegate_to_instance;

/// `bridge.handleAuthorizedMessage`, with what the App adds to every turn.
pub type HandleAuthorizedMessage = Rc<dyn Fn(TurnInput) -> LocalFuture<'static, Res<TurnResponse>>>;

/// Answers `/btw` with the context of this conversation and leaves it as it is.
/// `None`: it has no session yet.
pub type AskAside = Rc<dyn Fn(String) -> LocalFuture<'static, Res<Option<AdapterResponse>>>>;

/// One team command: the inputs of `handle…CoreCommand` and their context.
#[derive(Clone)]
pub struct CommandContext {
    pub state_dir: String,
    pub instance_name: String,
    /// Epoch milliseconds.
    pub started_at: i64,
    pub locale: Locale,
    pub budget_usd: Option<f64>,
    pub disable_runtime_timeout: bool,
    /// `cfg.resume?.workspacePath`
    pub resume_workspace_path: Option<String>,
    pub message: CommandMessage,
    pub send_message: SendMessage,
    pub handle_authorized_message: HandleAuthorizedMessage,
    /// Only of an engine that has a native `/btw`.
    pub ask_aside: Option<AskAside>,
    /// Turns for another conversation wait for that conversation's own.
    pub chat_queue: ChatQueue,
    pub abort_signal: Option<AbortSignal>,
    pub on_approval_request: Option<ApprovalHandler>,
    pub on_engine_event: Option<EventSink>,
    pub on_handle_outcome: Option<OnHandleOutcome>,
    /// `None` uses the real peer connection.
    pub delegate_to_instance: Option<DelegateToInstance>,
}

/// `{ outcome, detail, metadata }` of a handled update.
#[derive(Default)]
pub(crate) struct Handled {
    pub outcome: &'static str,
    pub detail: Option<String>,
    pub metadata: Value,
}

impl CommandContext {
    pub(crate) async fn say(&self, text: impl Into<String>) -> Res {
        (self.send_message)(text.into()).await
    }

    pub(crate) fn stopped(&self) -> bool {
        self.abort_signal.as_ref().is_some_and(AbortSignal::is_aborted)
    }

    pub(crate) fn throw_if_aborted(&self) -> Res {
        tb_js::abort::check(self.abort_signal.as_ref())
    }

    /// A turn in the conversation of the command.
    pub(crate) fn turn(&self, text: impl Into<String>) -> TurnInput {
        TurnInput {
            chat_id: self.message.chat_id,
            chat_type: self.message.chat_type.clone(),
            message_thread_id: self.message.message_thread_id,
            conversation_key: Some(self.message.conversation_key.clone()),
            ..self.bus_turn(text)
        }
    }

    /// A turn for the Bus; the caller names its conversation.
    pub(crate) fn bus_turn(&self, text: impl Into<String>) -> TurnInput {
        TurnInput {
            user_id: self.message.user_id,
            chat_type: "bus".to_owned(),
            locale: Some(self.locale),
            text: text.into(),
            workspace_override: self.resume_workspace_path.clone(),
            disable_runtime_timeout: self.disable_runtime_timeout,
            abort_signal: self.abort_signal.clone(),
            on_approval_request: self.on_approval_request.clone(),
            on_engine_event: self.on_engine_event.clone(),
            ..TurnInput::default()
        }
    }

    pub(crate) async fn run(&self, turn: TurnInput) -> Res<TurnResponse> {
        (self.handle_authorized_message)(turn).await
    }

    /// `runQueuedBridgeTurn(conversationKey, …)`
    pub(crate) async fn run_queued(&self, conversation_key: &str, turn: TurnInput) -> Res<TurnResponse> {
        let handle = self.handle_authorized_message.clone();
        let ran = self.chat_queue.enqueue(conversation_key, move || handle(turn), EnqueueOptions::default()).await?;
        // A queue that was cleared meanwhile answers `undefined`.
        ran.ok_or_else(|| JsError::type_error("Cannot read properties of undefined (reading 'text')"))
    }

    pub(crate) fn delegation(&self, target_instance: &str, prompt: impl Into<String>) -> BusDelegateInput {
        BusDelegateInput {
            from_instance: self.instance_name.clone(),
            target_instance: target_instance.to_owned(),
            prompt: prompt.into(),
            depth: 0,
            state_dir: self.state_dir.clone(),
            timeout_ms: None,
            abort_signal: self.abort_signal.clone(),
            agent_bus_member_index: None,
        }
    }

    pub(crate) fn delegate(&self, input: BusDelegateInput) -> LocalFuture<'static, Res<BusTalkResponse>> {
        match &self.delegate_to_instance {
            Some(delegate) => delegate(input),
            None => Box::pin(delegate_to_instance(input)),
        }
    }

    pub(crate) fn duration_ms(&self) -> i64 {
        time::now_ms() - self.started_at
    }

    /// `{ durationMs, command, ...rest }`
    pub(crate) fn metadata(&self, command: &str, rest: Value) -> Value {
        let mut metadata = Map::new();
        metadata.insert("durationMs".to_owned(), self.duration_ms().into());
        metadata.insert("command".to_owned(), command.into());
        if let Value::Object(rest) = rest {
            metadata.extend(rest);
        }
        Value::Object(metadata)
    }

    /// `appendUpdateHandleAuditEventBestEffort` for a command without detail.
    pub(crate) async fn handled(&self, outcome: &'static str, metadata: Value) {
        append_update_handle_audit_event_best_effort(self, Handled { outcome, detail: None, metadata }).await;
    }

    pub(crate) async fn failed(&self, detail: String, metadata: Value) {
        append_update_handle_audit_event_best_effort(self, Handled { outcome: "error", detail: Some(detail), metadata }).await;
    }

    /// `CoreTurnContext`
    fn turn_context(&self) -> TurnContext {
        TurnContext {
            send_message: self.send_message.clone(),
            instance_name: Some(self.instance_name.clone()),
            update_id: None,
            on_handle_outcome: self.on_handle_outcome.clone(),
        }
    }

    pub(crate) fn timeline_event(&self, kind: TimelineEventType) -> TimelineEvent {
        turn_bookkeeping::timeline_event(&self.turn_context(), &self.message, kind)
    }
}

pub(crate) async fn append_update_handle_audit_event_best_effort(context: &CommandContext, input: Handled) {
    let metadata = match input.metadata {
        Value::Object(metadata) => Some(metadata),
        _ => None,
    };
    let about = AuditDetail { detail: input.detail, metadata };
    turn_bookkeeping::append_update_handle_audit_event_best_effort(&context.state_dir, &context.turn_context(), &context.message, input.outcome, about).await;
}

/// `true`: the budget is used up, and the command has been answered.
pub(crate) async fn maybe_reply_with_budget_exhausted(context: &CommandContext) -> Res<bool> {
    let CommandContext { state_dir, budget_usd, locale, message, .. } = context;
    turn_bookkeeping::maybe_reply_with_budget_exhausted(state_dir, *budget_usd, *locale, &context.turn_context(), message).await
}

/// Without `usage` the turn is only counted.
pub(crate) async fn record_turn_usage_and_budget_audit(context: &CommandContext, usage: Option<&AdapterUsage>) -> Res {
    let CommandContext { state_dir, budget_usd, message, .. } = context;
    turn_bookkeeping::record_turn_usage_and_budget_audit(state_dir, *budget_usd, &context.turn_context(), message, usage).await
}
