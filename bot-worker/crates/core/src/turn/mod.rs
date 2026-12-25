//! `runNormalizedCoreMessage` of `src/core/message-handler.ts`: a message whose
//! turn has come, from its access check to the delivered answer.
//!
//! - `admission`: access, session and workspace, commands, and the cleanup
//!   that every admitted turn ends with
//! - `prepare` and `media`: downloads, videos, transcripts, archives
//! - `engine_turn`: run card, prompt, first engine call and its recovery
//! - `events` and `waits`: what arrives while the engine works
//! - `goal`: saved goals before a turn and Claude's native goal during it
//! - `repair`: follow-up turns for claimed or rejected attachments
//! - `deliver`: ledger, final card, files, usage and workflow
//! - `failure`: what a turn that fails, stops or is deferred leaves behind
//!
//! The channel is always the App. Left out with their Feishu/Lark conditions:
//! reactions (`reactionSettings` is never set here), continuation cards and
//! overflow documents (the App shows an answer of any length in its card, so
//! `splitCoreAnswerIntoCardChunks` never returns more than one part), and the
//! `CCTB_LARK_*` names of the turn's environment.
mod admission;
mod deliver;
mod engine_turn;
mod events;
mod failure;
mod goal;
mod media;
mod prepare;
mod repair;
mod waits;

#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_core_api::{ActiveRun, Bridge, Channel, SendInput, ServiceRuntime};
use tb_delivery::delivery::reply_to_message;
use tb_engine_api::Locale;
use tb_js::promise::LocalFuture;
use tb_js::{AbortSignal, Promise, Res, Value, obj};
use tb_media::message_normalizer::NormalizedBridgeMessage;
use tb_media::video_input::{PreparedVideoInput, VideoInputOptions, prepare_video_input};
use tb_state::file_workflow_store::FileWorkflowOutcome;
use tb_state::timeline_log::TimelineEventType;

use crate::card_actions::{ApprovalInput, RequestApproval, request_core_approval};
use crate::run_card::{CreateRunCard, create_run_card_controller};
use crate::shared_turn::defer_core_queued_turn;
use tb_cards::timeline::{CoreTimelineInput, append_core_timeline_event};
use tb_config::instance_config::InstanceConfig;

use admission::EngineWorkspace;

/// What a message's turn needs besides the message. The App never sets
/// `reactionSettings`.
#[derive(Clone)]
pub struct TurnContext {
    pub channel: Channel,
    pub bridge: Bridge,
    pub runtime: ServiceRuntime,
    pub state_dir: String,
    pub instance_name: Option<String>,
    pub require_mention_in_group: Option<bool>,
    pub workspace_override: Option<String>,
}

pub type PrepareVideoInput = Rc<dyn Fn(String, VideoInputOptions) -> LocalFuture<'static, Res<PreparedVideoInput>>>;

/// Parts of a turn that tests replace. `prepare_video_input` is
/// `runtime.prepareVideoInput` of the original, which only tests set.
#[derive(Clone, Default)]
pub struct TurnHooks {
    pub create_run_card: Option<CreateRunCard>,
    pub request_approval: Option<RequestApproval>,
    pub prepare_video_input: Option<PrepareVideoInput>,
}

impl TurnHooks {
    fn create_run_card(&self) -> CreateRunCard {
        self.create_run_card.clone().unwrap_or_else(|| Rc::new(|input| Box::pin(create_run_card_controller(input))))
    }
    fn request_approval(&self) -> RequestApproval {
        self.request_approval.clone().unwrap_or_else(|| Rc::new(|input: ApprovalInput| Box::pin(request_core_approval(input))))
    }
    fn prepare_video_input(&self) -> PrepareVideoInput {
        let real = || -> PrepareVideoInput { Rc::new(|path, options| Box::pin(async move { prepare_video_input(&path, &options).await })) };
        self.prepare_video_input.clone().unwrap_or_else(real)
    }
}

pub async fn run_normalized_core_message(input: &TurnContext, normalized: &NormalizedBridgeMessage) -> Res<bool> {
    run_normalized_core_message_with(input, normalized, TurnHooks::default()).await
}

/// The turn is a promise of its own: a caller that stops waiting does not take
/// it down in the middle of a delivery, and its cleanup always runs.
pub async fn run_normalized_core_message_with(input: &TurnContext, normalized: &NormalizedBridgeMessage, hooks: TurnHooks) -> Res<bool> {
    Promise::start(admission::run(input.clone(), normalized.clone(), hooks)).await
}

/// An entry of the timeline log under construction.
#[derive(Default)]
struct Entry(CoreTimelineInput);

impl Entry {
    fn outcome(outcome: &str) -> Self {
        Self(CoreTimelineInput { outcome: Some(outcome.to_owned()), ..CoreTimelineInput::default() })
    }
    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.0.detail = Some(detail.into());
        self
    }
    fn metadata(mut self, metadata: Value) -> Self {
        if let Value::Object(metadata) = metadata {
            self.0.metadata = metadata;
        }
        self
    }
}

/// The recovery task of the message, settled once at the end of the turn.
struct Workflow {
    record_id: RefCell<Option<String>>,
    outcome: Cell<FileWorkflowOutcome>,
}

impl Default for Workflow {
    fn default() -> Self {
        Self { record_id: RefCell::default(), outcome: Cell::new(FileWorkflowOutcome::NotStarted) }
    }
}

/// A turn that reached the preparation of its request: what all later steps
/// and the callbacks of the engine share.
struct Turn {
    input: TurnContext,
    hooks: TurnHooks,
    /// `/goal` may have changed its text and objective.
    normalized: NormalizedBridgeMessage,
    cfg: InstanceConfig,
    locale: Locale,
    teamwork_input: bool,
    /// The message's own text without mentions, as it arrived.
    command_text: String,
    workspace: Rc<EngineWorkspace>,
    workflow: Rc<Workflow>,
    run: Rc<ActiveRun>,
    signal: AbortSignal,
}

/// `recordTurnOutcome({ outcome })`
fn record_outcome(channel: &Channel, outcome: &str) {
    channel.record_turn_outcome(obj! { "outcome": outcome });
}

impl TurnContext {
    async fn timeline(&self, normalized: &NormalizedBridgeMessage, kind: TimelineEventType, entry: Entry) {
        append_core_timeline_event(&self.state_dir, normalized, kind, entry.0).await;
    }

    /// Gives an input that has not started back to its receipt when the worker
    /// is retiring.
    async fn defer_new_input(&self, normalized: &NormalizedBridgeMessage) -> Res {
        if self.channel.should_defer_new_input() { Err(defer_core_queued_turn(self, normalized).await) } else { Ok(()) }
    }

    /// Answers the message with a plain text.
    async fn reply_text(&self, normalized: &NormalizedBridgeMessage, text: String) -> Res {
        self.channel.send(&normalized.chat_id, SendInput::Text(text), reply_to_message(normalized)).await.map(|_| ())
    }
}

impl Turn {
    async fn timeline(&self, kind: TimelineEventType, entry: Entry) {
        self.input.timeline(&self.normalized, kind, entry).await;
    }
    fn record_outcome(&self, outcome: &str) {
        record_outcome(&self.input.channel, outcome);
    }
    async fn reply_text(&self, text: String) -> Res {
        self.input.reply_text(&self.normalized, text).await
    }
}
