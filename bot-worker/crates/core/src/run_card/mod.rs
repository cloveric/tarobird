//! `createCoreRunCardController` of `src/core/message-handler.ts`: the live
//! card of one run.
//!
//! Only the App is served, which updates the whole card: the streaming of
//! single elements with its cadence, the switch to the compact card after
//! repeated failures and the size budget of an answer belong to Feishu's cards
//! and are gone.
mod controller;
mod finalize;
mod progress;
mod segments;

use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::{Channel, ContinuationAnchor, QueueCard, SteerInputIdentity};
use tb_engine_api::{EngineStreamEvent, Locale};
use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::{AbortSignal, Promise, Res};
use tb_locale::host_t;

use self::controller::{Controller, RunCardHandle};
use self::segments::{Segment, with_segment_meta};
use tb_cards::card_renderer::render_core_run_card;
use tb_cards::managed_card::{send_managed_card, update_managed_card};
use tb_cards::run_record::create_run_record;
use tb_cards::scoped_run_presentation::Foreground;
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};

/// `CoreRunFinishReason`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunFinishReason {
    /// The card was updated in place and holds the answer.
    Fit,
    /// The answer exceeds the budget of a card and must be delivered apart.
    TooBig,
    /// Updating in place kept failing, so the answer went out as a new card.
    FreshCard,
    /// No attempt to put the answer into a card succeeded: deliver it as text.
    UpdateFailed,
}

/// `CoreRunFinishResult`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunFinishResult {
    /// The full answer is visible in a card.
    pub shown: bool,
    /// The final status itself landed on a card, minimal fallback included.
    pub notice_shown: Option<bool>,
    /// Partial progress that was displayed is still on the landed card.
    pub progress_shown: Option<bool>,
    /// The part of the progress not yet confirmed on the preserved card.
    pub unpublished_progress: Option<String>,
    /// A durable backup delivery was already attempted.
    pub backup_attempted: bool,
    pub reason: RunFinishReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunPhase {
    WaitingApproval,
    WaitingAnswer,
    Working,
}

/// `finalTextScope`: what the adapter says its final text covers. `None`, when
/// it says nothing, is not the same as `Turn`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerScope {
    Turn,
    /// Only the text since the last split.
    Segment,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FinishOptions {
    pub goal_turn_ended: bool,
    pub file_message_ids: Option<Vec<String>>,
}

/// `CoreRunCardController`. The original's comments on each method apply; the
/// bodies given here are what callers do when an optional method is missing.
#[async_trait(?Send)]
#[allow(unused_variables, reason = "the names in the default bodies are documentation")]
pub trait RunCardController {
    /// Applies the event at once, in call order; the promise ends when its
    /// card update has been handed over.
    fn apply(&self, event: EngineStreamEvent) -> Promise<()>;
    /// This controller, never a newer run's, owns the fence.
    fn is_finished(&self) -> bool {
        false
    }
    fn set_phase(&self, phase: RunPhase) {}
    /// Seals the streaming reply and opens a continuation below a steer or an
    /// answered question.
    async fn split_continuation(&self, anchor: Option<ContinuationAnchor>) -> Res {
        Ok(())
    }
    async fn settle_pending_splits(&self) -> Res {
        Ok(())
    }
    async fn mark_steer(&self, input: SteerInputIdentity) -> Res {
        Ok(())
    }
    /// A repair turn must not reuse an earlier attempt's narration.
    fn begin_answer_attempt(&self);
    fn resolve_final_text(&self, text: &str, scope: Option<AnswerScope>) -> String;
    /// Shows the answer while its files and cards are still being delivered.
    async fn begin_delivery(&self, text: &str) -> Res<RunFinishResult>;
    async fn finish(&self, text: &str, options: FinishOptions) -> Res<RunFinishResult>;
    /// Keeps the answer and reports that delivering it failed.
    async fn fail_delivery(&self, text: &str, error_text: &str) -> Res<RunFinishResult>;
    /// Keeps and labels a verified partial answer.
    async fn finish_partial(&self, text: &str, error_text: &str) -> Res<RunFinishResult>;
    /// True when a partial answer was kept (`"partial"`), false for `"error"`.
    async fn fail(&self, text: &str) -> Res<bool>;
    async fn interrupt(&self, text: Option<&str>) -> Res;
    fn matches_goal(&self, run_id: &str) -> bool {
        false
    }
    fn set_goal_objective(&self, objective: &str) {}
    /// Whether the input was withdrawn; otherwise it was not admitted.
    async fn discard(&self, withdrawn: bool) -> Res {
        Ok(())
    }
    async fn idle_timeout(&self, minutes: f64) -> Res;
    async fn runtime_limit(&self, minutes: f64) -> Res;
}

/// Input of `createCoreRunCardController`.
#[derive(Clone)]
pub struct RunCardInput {
    pub channel: Channel,
    pub chat_id: String,
    pub conversation_key: String,
    /// `bridgeChatType === "group"`
    pub group: bool,
    pub group_discussion: bool,
    pub teamwork_input: bool,
    /// A scheduled run has no message to reply to.
    pub reply_to: Option<String>,
    pub reply_in_thread: bool,
    pub locale: Locale,
    /// The queued card becomes the run card.
    pub existing_card: Option<QueueCard>,
    /// Shows the card as the pursuit of a goal.
    pub goal_objective: Option<String>,
    /// `false` after `/stream off`.
    pub element_stream: bool,
    pub abort_signal: Option<AbortSignal>,
    /// The Hub settles a stale foreground card with the delivery receipt.
    pub settled_by_delivery_ack: bool,
}

pub type RunCard = Rc<dyn RunCardController>;

pub(crate) fn bind_goal_stop(active: &tb_core_api::ActiveRun, card: &RunCard) {
    let card = Rc::downgrade(card);
    active.matches_goal.replace(Some(Rc::new(move |id| card.upgrade().is_some_and(|card| card.matches_goal(id)))));
}

/// Shows on `card` where its run took a steer.
pub(crate) fn marks_steers(card: &RunCard) -> tb_core_api::MarkSteer {
    let card = card.clone();
    Rc::new(move |input| {
        let card = card.clone();
        Box::pin(async move { card.mark_steer(input).await })
    })
}

/// The run card as the card of the turn that started a sub-agent.
pub struct ForegroundCard(pub RunCard);

impl ForegroundCard {
    pub fn shared(card: RunCard) -> Rc<dyn Foreground> {
        Rc::new(Self(card))
    }
}

impl Foreground for ForegroundCard {
    fn apply(&self, event: EngineStreamEvent) -> LocalFuture<'static, Res> {
        Box::pin(self.0.apply(event))
    }
    fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
}

/// Injected where tests replace it.
pub type CreateRunCard = Rc<dyn Fn(RunCardInput) -> LocalFuture<'static, Res<Option<RunCard>>>>;

/// `None`: no card could be sent and the user got a text instead, so the run
/// goes on without a live card.
pub async fn create_run_card_controller(input: RunCardInput) -> Res<Option<RunCard>> {
    let (channel, locale) = (&input.channel, input.locale);
    let mut state = input.initial_state();
    state.native_run = Some(create_run_record(None, None));
    state.goal_objective = input.goal_objective.as_deref().map(trim).filter(|objective| !objective.is_empty()).map(str::to_owned);
    // Rendered anew for each attempt.
    let mut first_card = || with_segment_meta(render_core_run_card(&mut state, locale), 0, &Segment::default(), &[]);

    // 1) Take the queued card over as the run card, in place. If that fails,
    // recall the orphan so its stale live buttons can't outlive the queue and
    // later abort the wrong run; a fresh card is sent below.
    let mut card = None;
    if let Some(existing) = &input.existing_card {
        let taken = match &existing.handle {
            Some(handle) => update_managed_card(channel, handle, first_card(), false).await.then(|| (handle.message_id().to_owned(), Some(handle.clone()))),
            None if existing.message_id.is_empty() => None,
            None => channel.update_card(&existing.message_id, first_card(), false).await.ok().map(|()| (existing.message_id.clone(), None)),
        };
        if taken.is_none() && !existing.message_id.is_empty() {
            let _ = channel.recall_message(&existing.message_id).await;
        }
        card = taken;
    }
    // 2) No reusable card (or take-over failed) → send a fresh one.
    if card.is_none() {
        let managed = send_managed_card(channel, &input.chat_id, first_card(), input.managed_options()).await?;
        card = managed.map(|handle| (handle.message_id().to_owned(), Some(handle)));
    }
    let (message_id, handle) = match card {
        Some(card) => card,
        None => {
            let sent = send_core_card_with_fallback(CardWithFallback {
                channel,
                chat_id: &input.chat_id,
                card: first_card(),
                fallback_text: &host_t!(locale, "任务处理中，可发送 /stop 停止。"),
                options: input.reply_options(),
                locale,
            })
            .await?;
            if sent.fallback {
                return Ok(None);
            }
            (sent.message_id, None)
        }
    };
    Ok(Some(Rc::new(RunCardHandle(Controller::start(input, state, message_id, handle)))))
}
