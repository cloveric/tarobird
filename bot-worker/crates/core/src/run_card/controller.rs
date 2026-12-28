//! The live card of one run: which state it shows, when it is updated, and
//! what an engine event or the end of the run does to it.
use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use tb_core_api::{Card, ContinuationAnchor, ManagedCard, SendOptions, SteerInputIdentity};
use tb_engine_api::{EngineStreamEvent, ResultEvent};
use tb_js::abort::ListenerGuard;
use tb_js::promise::Chain;
use tb_js::string::{len16, trim};
use tb_js::timer::{Timer, set_timeout};
use tb_js::{Promise, Res, time};
use tb_locale::host_t;
use tb_media::codex_web_citations::{CodexWebCitationOptions, render_codex_web_citations};
use tb_media::message_normalizer::BridgeChatType;
use tb_protocol::run::RunPhase as RecordPhase;
use tb_protocol::run_steer_marks::MAX_RUN_STEER_MARKS;
use tokio::time::Instant;

use super::finalize::FinalizeOptions;
use super::progress::{has_visible_progress, rendered_progress_segments, visible_progress_segments};
use super::segments::{Segment, SteerMark, Unsealed, with_segment_meta};
use super::{AnswerScope, FinishOptions, RunCardController, RunCardInput, RunFinishResult, RunPhase};
use tb_cards::card_renderer::{
    CoreRunBlock, CoreRunState, RunStatus, apply_core_engine_event, clean_card_text, initial_core_run_state, mark_stream_text_boundary, render_core_run_card,
    resolve_core_final_answer_text, stream_text_count,
};
use tb_cards::managed_card::{send_managed_card, update_managed_card};
use tb_cards::run_record::{create_run_record, record_run_event};
use tb_delivery::delivery::send_core_markdown;

/// Coalesce live updates to at most one per interval, and run every one through
/// a single serial chain so they never race. Engine events go into this without
/// waiting. The chain guarantees that the terminal update lands last (a late
/// "running" update can't revert a finished card).
///
/// Prioritize responsiveness for replies of every size. Do not extend the
/// interval to save bandwidth on long answers; slow receivers still have bounded
/// pending work, and transport failures still use retry backoff.
const THROTTLE: Duration = Duration::from_millis(100);
/// Sparse bursts (e.g. Codex stdout chunks) should not each pay a fresh 100ms
/// delay after an idle gap. Allow a short aggregation window, while continuous
/// streams retain the same maximum publication rate.
const AGGREGATION: Duration = Duration::from_millis(16);
const MAX_AUTOMATIC_RETRIES: u32 = 3;

pub(super) struct Live {
    pub state: CoreRunState,
    answer_attempt_start_block: usize,
    pub segments: Vec<Segment>,
    /// The message that shows the run now; empty while there is none.
    pub message_id: String,
    pub handle: Option<ManagedCard>,
    pub final_files: Vec<String>,
    split_pending: bool,
    pub resolved_final_text_segment: Option<usize>,

    pub unsealed: Vec<Unsealed>,
    pub unsealed_timer: Option<Timer>,
    pub unsealed_failures: u32,

    /// The assistant texts on the card as the App last confirmed it.
    pub last_published_segments: Vec<String>,

    update_timer: Option<Timer>,
    update_due_at: Option<Instant>,
    live_revision: u64,
    published_revision: Option<u64>,
    failures: u32,
    retry_at: Option<Instant>,
    last_update_at: Option<Instant>,
    /// Set the moment a terminal path (finish/fail/interrupt/idle_timeout)
    /// begins. Clearing the timers that exist RIGHT THEN is not enough: an
    /// update already waiting in the chain runs before the terminal one and
    /// would arm a fresh timer nothing can reach any more, so a stale "running"
    /// card landed after the card had been finalized. Once terminal, every
    /// scheduling entry point is a no-op; only `finalize` itself still updates.
    terminal: bool,
    /// A slow receiver may have one update in flight and one waiting. Render the
    /// latest state when the waiting one starts instead of building a backlog
    /// of obsolete frames that delays completion or wastes bandwidth.
    full_update_queued: bool,
    /// Leading edge: the very first live update fires immediately so the card
    /// shows progress without waiting a full throttle interval; the rest coalesce.
    first_live_update_done: bool,
}

pub(super) struct Controller {
    pub input: RunCardInput,
    pub live: RefCell<Live>,
    chain: Chain,
    /// Stops listening for the abort of the run when taken.
    abort_listener: RefCell<Option<ListenerGuard>>,
}

/// The rest of the work runs after what the caller does next, as after the
/// `then` of a settled promise.
async fn next_tick() {
    let mut waited = false;
    std::future::poll_fn(|cx| {
        if std::mem::replace(&mut waited, true) {
            return std::task::Poll::Ready(());
        }
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    })
    .await;
}

fn is_before(now: Instant, deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|deadline| now < deadline)
}

impl RunCardInput {
    pub(super) fn managed_options(&self) -> SendOptions {
        SendOptions { reply_to: self.reply_to.clone().filter(|id| !id.is_empty()), reply_in_thread: self.reply_in_thread }
    }

    pub(super) fn reply_options(&self) -> SendOptions {
        let options = self.managed_options();
        if options.reply_to.is_some() { options } else { SendOptions::default() }
    }

    pub(super) fn initial_state(&self) -> CoreRunState {
        let chat_type = if self.group { BridgeChatType::Group } else { BridgeChatType::Private };
        initial_core_run_state(&self.conversation_key, Some(chat_type), self.group_discussion)
    }

    fn is_aborted(&self) -> bool {
        self.abort_signal.as_ref().is_some_and(|signal| signal.is_aborted())
    }
}

impl Live {
    fn apply_card_event(&mut self, event: &EngineStreamEvent) {
        let before = self.state.evicted_stream_text_count;
        apply_core_engine_event(&mut self.state, event);
        let evicted = self.state.evicted_stream_text_count - before;
        if evicted > 0 {
            // Text ids are local to the retained window. Keep old marks for receipt
            // matching even if all of their preceding text has left that window.
            for mark in &mut self.active().steer_marks {
                mark.before_text = mark.before_text.saturating_sub(evicted);
            }
        }
    }

    /// The card with the place of the live segment in the run.
    pub fn with_active_meta(&self, card: Card) -> Card {
        let index = self.segments.len() - 1;
        with_segment_meta(card, index, &self.segments[index], &self.final_files)
    }

    fn set_phase(&mut self, phase: RecordPhase) {
        if let Some(run) = &mut self.state.native_run {
            run.phase = phase;
            run.revision += 1;
            run.updated_at = time::now_ms();
        }
    }

    fn phase(&self) -> Option<RecordPhase> {
        self.state.native_run.as_ref().map(|run| run.phase)
    }

    fn clear_update_timer(&mut self) {
        self.update_timer = None;
        self.update_due_at = None;
    }

    /// The final answer of this attempt, seeded into the state.
    fn settle_answer(&mut self, text: &str) -> String {
        let scoped = if self.resolved_final_text_segment == Some(self.segments.len() - 1) {
            text.to_owned()
        } else {
            self.strip_published_text_prefix(text, None, false)
        };
        let answer = resolve_core_final_answer_text(&self.state, &scoped, self.answer_attempt_start_block);
        self.state.final_answer_block_start = self.answer_attempt_start_block;
        // Reuse the reducer so non-streaming engines (which emit no incremental
        // assistant_text) still get the final answer seeded into the block stream.
        self.apply_card_event(&EngineStreamEvent::Result(ResultEvent { text: answer.clone(), ..Default::default() }));
        answer
    }
}

impl Controller {
    pub fn start(input: RunCardInput, state: CoreRunState, message_id: String, handle: Option<ManagedCard>) -> Rc<Self> {
        let live = Live {
            state,
            answer_attempt_start_block: 0,
            segments: vec![Segment { message_id: message_id.clone(), handle: handle.clone(), ..Default::default() }],
            message_id,
            handle,
            final_files: Vec::new(),
            split_pending: false,
            resolved_final_text_segment: None,
            unsealed: Vec::new(),
            unsealed_timer: None,
            unsealed_failures: 0,
            last_published_segments: Vec::new(),
            update_timer: None,
            update_due_at: None,
            live_revision: 0,
            published_revision: None,
            failures: 0,
            retry_at: None,
            last_update_at: None,
            terminal: false,
            full_update_queued: false,
            first_live_update_done: false,
        };
        let this = Rc::new(Self { input, live: RefCell::new(live), chain: Chain::new(), abort_listener: RefCell::default() });
        if this.input.is_aborted() {
            this.stopping();
        } else if let Some(signal) = &this.input.abort_signal {
            let target = Rc::downgrade(&this);
            let guard = signal.on_abort(move |_| {
                if let Some(this) = Weak::upgrade(&target) {
                    this.stopping();
                }
            });
            *this.abort_listener.borrow_mut() = Some(guard);
        }
        this
    }

    pub(super) fn enqueue_patch<T: Clone + 'static>(&self, work: impl Future<Output = Res<T>> + 'static) -> Promise<T> {
        self.chain.push(async move {
            next_tick().await;
            work.await
        })
    }

    pub(super) async fn try_update_target(&self, message_id: &str, handle: Option<&ManagedCard>, card: Card, run_plan_refresh: bool) -> bool {
        if let Some(handle) = handle {
            return update_managed_card(&self.input.channel, handle, card, run_plan_refresh).await;
        }
        !message_id.is_empty() && self.input.channel.update_card(message_id, card, run_plan_refresh).await.is_ok()
    }

    pub(super) async fn try_update(&self, card: Card, run_plan_refresh: bool) -> bool {
        let (message_id, handle) = {
            let live = self.live.borrow();
            (live.message_id.clone(), live.handle.clone())
        };
        self.try_update_target(&message_id, handle.as_ref(), card, run_plan_refresh).await
    }

    /// A transport failure says nothing about the card: the full state is sent
    /// again instead of permanently simplifying this run.
    async fn update(&self) -> bool {
        // What the card shows is noted from the SAME state it was rendered from,
        // BEFORE it is sent: deltas keep arriving meanwhile, and recording the
        // newer state would claim the App shows content it never received.
        let (card, published) = {
            let live = &mut *self.live.borrow_mut();
            let card = render_core_run_card(&mut live.state, self.input.locale);
            let published = rendered_progress_segments(&card.body, &live.state.error_text, || has_visible_progress(&live.state, self.input.locale));
            (live.with_active_meta(card), published)
        };
        let delivered = self.try_update(card, false).await;
        if delivered {
            self.live.borrow_mut().last_published_segments = published;
        }
        delivered
    }

    fn enqueue_live_update(self: &Rc<Self>) {
        {
            let mut live = self.live.borrow_mut();
            if live.terminal || live.split_pending || live.message_id.is_empty() || live.full_update_queued {
                return;
            }
            live.full_update_queued = true;
        }
        let this = self.clone();
        drop(self.enqueue_patch(async move { this.live_update().await }));
    }

    async fn live_update(self: Rc<Self>) -> Res {
        let has_unsealed = {
            let mut live = self.live.borrow_mut();
            live.full_update_queued = false;
            if live.terminal || live.split_pending || live.message_id.is_empty() || live.published_revision == Some(live.live_revision) {
                return Ok(());
            }
            !live.unsealed.is_empty()
        };
        if has_unsealed {
            self.flush_unsealed_segments(1).await?;
        }
        let revision = {
            let mut live = self.live.borrow_mut();
            let now = Instant::now();
            // A waiting update may have been queued before the in-flight write failed.
            // It must obey the same backoff as new events and automatic retries.
            let waits_for = live.retry_at.filter(|at| now < *at).or_else(|| {
                // A slow in-flight write can move the waiting update's actual start past
                // its timer. Enforce cadence here too, rather than allowing a stale timer
                // to publish another frame immediately after that waiting one.
                live.last_update_at.map(|at| at + THROTTLE).filter(|at| now < *at)
            });
            if let Some(deadline) = waits_for {
                drop(live);
                self.schedule_deadline(deadline);
                return Ok(());
            }
            live.last_update_at = Some(now);
            live.live_revision
        };
        let delivered = self.update().await;
        let retry_at = {
            let mut live = self.live.borrow_mut();
            if delivered {
                live.published_revision = Some(revision);
                live.failures = 0;
                live.retry_at = None;
                return Ok(());
            }
            live.failures += 1;
            let backoff = (250 * (1 << (live.failures - 1).min(3))).min(2000);
            let retry_at = Instant::now() + Duration::from_millis(backoff);
            live.retry_at = Some(retry_at);
            // No new CLI event is needed to repair a failed last delta. Bound the
            // automatic attempts; later events can retry, still respecting backoff.
            (live.failures <= MAX_AUTOMATIC_RETRIES).then_some(retry_at)
        };
        if let Some(retry_at) = retry_at {
            self.schedule_deadline(retry_at);
        }
        Ok(())
    }

    fn flush_update(self: &Rc<Self>) {
        let retry_at = {
            let mut live = self.live.borrow_mut();
            if let Some(timer) = live.update_timer.take() {
                timer.forget();
            }
            live.update_due_at = None;
            live.retry_at
        };
        match retry_at {
            Some(retry_at) if Instant::now() < retry_at => self.schedule_deadline(retry_at),
            _ => self.enqueue_live_update(),
        }
    }

    fn arm_update(self: &Rc<Self>, live: &mut Live, now: Instant, delay: Duration) {
        // Whole milliseconds, like the timers of the original, and never early.
        let ms = delay.as_nanos().div_ceil(1_000_000).max(1) as u64;
        let this = self.clone();
        live.update_due_at = Some(now + Duration::from_millis(ms));
        live.update_timer = Some(set_timeout(ms, move || this.flush_update()));
    }

    fn schedule_full_update(self: &Rc<Self>, urgent: bool) {
        let mut live = self.live.borrow_mut();
        if live.terminal {
            return;
        }
        if !live.first_live_update_done {
            live.first_live_update_done = true;
            drop(live);
            self.enqueue_live_update();
            return;
        }
        let now = Instant::now();
        let until = |deadline: Option<Instant>| deadline.map_or(Duration::ZERO, |deadline| deadline.saturating_duration_since(now));
        let delay = AGGREGATION.max(until(live.last_update_at.map(|at| at + THROTTLE))).max(until(live.retry_at));
        if live.update_timer.is_some() && (!urgent || !is_before(now + delay, live.update_due_at)) {
            return;
        }
        self.arm_update(&mut live, now, delay);
    }

    /// Timers can fire fractionally before a deadline. Only wait the remainder,
    /// not another aggregation or throttle interval.
    fn schedule_deadline(self: &Rc<Self>, deadline: Instant) {
        let mut live = self.live.borrow_mut();
        if !live.terminal {
            let now = Instant::now();
            self.arm_update(&mut live, now, deadline.saturating_duration_since(now));
        }
    }

    /// Phase changes are urgent: they must never push an existing deadline back.
    /// Failure backoff still applies.
    fn schedule_update(self: &Rc<Self>, urgent: bool) {
        {
            let mut live = self.live.borrow_mut();
            if live.terminal {
                return;
            }
            live.live_revision += 1;
        }
        self.schedule_full_update(urgent);
    }

    /// Enter the terminal phase: no further scheduling, and any timer armed so far
    /// is cleared. Idempotent, so a fail() after an interrupt() is still safe.
    fn cancel_scheduled_update(&self, remove_abort_listener: bool) {
        {
            let mut live = self.live.borrow_mut();
            live.terminal = true;
            live.clear_update_timer();
        }
        if remove_abort_listener {
            let guard = self.abort_listener.borrow_mut().take();
            drop(guard);
        }
    }

    pub(super) fn enqueue_finalize(self: &Rc<Self>, text: Option<String>, options: FinalizeOptions) -> Promise<RunFinishResult> {
        let this = self.clone();
        self.enqueue_patch(async move { this.finalize(text, options).await })
    }

    /// The run was asked to stop.
    fn stopping(self: &Rc<Self>) {
        let terminal = {
            let mut live = self.live.borrow_mut();
            let ended = live.state.native_run.as_ref().is_none_or(|run| run.ended_at.is_some_and(|at| at != 0));
            if ended || !matches!(live.state.status, RunStatus::Running | RunStatus::Delivering) {
                return;
            }
            live.set_phase(RecordPhase::Stopping);
            live.terminal
        };
        // Delivery seals engine deltas but is still an active turn. Publish the
        // stop request to other devices without reopening the engine stream.
        if terminal {
            drop(self.enqueue_finalize(None, FinalizeOptions::default()));
        } else {
            self.schedule_update(true);
        }
    }

    async fn split(self: Rc<Self>, anchor: Option<ContinuationAnchor>) -> Res {
        let (previous, next) = {
            let live = &mut *self.live.borrow_mut();
            if live.terminal {
                return Ok(());
            }
            live.clear_update_timer();
            let mut state = self.input.initial_state();
            state.goal_objective = live.state.goal_objective.clone().filter(|objective| !objective.is_empty());
            state.web_sources = live.state.web_sources.clone();
            let run = live.state.native_run.as_ref();
            let mut run = create_run_record(run.and_then(|run| run.model.as_deref()), run.and_then(|run| run.effort.as_deref()));
            run.phase = if self.input.is_aborted() { RecordPhase::Stopping } else { RecordPhase::Working };
            state.native_run = Some(run);
            let previous = live.freeze_active(anchor, state, self.input.locale);
            live.answer_attempt_start_block = 0;
            live.message_id = String::new();
            live.handle = None;
            live.split_pending = true;
            live.live_revision = 0;
            live.published_revision = None;
            live.first_live_update_done = false;
            live.failures = 0;
            live.retry_at = None;
            live.last_update_at = None;
            (previous, previous + 1)
        };
        let this = self.clone();
        self.enqueue_patch(async move { this.publish_split(previous, next).await }).await
    }

    async fn publish_split(self: Rc<Self>, previous: usize, next: usize) -> Res {
        self.settle_frozen_segment(previous).await?;
        let (card, rendered_revision) = {
            let live = &mut *self.live.borrow_mut();
            if live.segments[next].frozen.is_some() {
                (None, 0)
            } else if live.terminal {
                live.split_pending = false;
                return Ok(());
            } else {
                let card = render_core_run_card(&mut live.state, self.input.locale);
                (Some(live.with_active_meta(card)), live.live_revision)
            }
        };
        let Some(card) = card else {
            // Another split superseded this segment before its live card was sent;
            // publish/settle its frozen snapshot directly so intermediate content is never lost.
            return self.settle_frozen_segment(next).await;
        };
        let input = &self.input;
        let managed = send_managed_card(&input.channel, &input.chat_id, card, input.managed_options()).await?;
        let managed = managed.filter(|handle| !handle.message_id().is_empty());
        let superseded = {
            let live = &mut *self.live.borrow_mut();
            let segment = &mut live.segments[next];
            if let Some(handle) = &managed {
                segment.message_id = handle.message_id().to_owned();
                segment.handle = Some(handle.clone());
            }
            segment.frozen.is_some()
        };
        if superseded {
            // A later split froze this segment while its card creation was in flight:
            // seal it in-place with its frozen text (or recall if truly empty) instead
            // of discarding intermediate output.
            return self.settle_frozen_segment(next).await;
        }
        let newer = {
            let mut live = self.live.borrow_mut();
            if let Some(handle) = managed {
                live.message_id = handle.message_id().to_owned();
                live.handle = Some(handle);
                live.published_revision = Some(rendered_revision);
                live.last_update_at = Some(Instant::now());
                live.first_live_update_done = true;
            }
            live.split_pending = false;
            !live.terminal && !live.message_id.is_empty() && live.published_revision.is_none_or(|published| live.live_revision > published)
        };
        if newer {
            self.schedule_update(true);
        }
        Ok(())
    }

    /// Only this confirmed metadata may amend the original card after it
    /// settles. Reuse its message and status without replaying delivery.
    async fn amend_plan(self: Rc<Self>, event: EngineStreamEvent) -> Res {
        let (card, done) = {
            let live = &mut *self.live.borrow_mut();
            let amendable = matches!(live.state.status, RunStatus::Running | RunStatus::Delivering | RunStatus::Done);
            let Some(run) = live.state.native_run.as_mut().filter(|_| amendable && !self.input.is_aborted()) else { return Ok(()) };
            record_run_event(run, &event);
            live.apply_card_event(&event);
            (render_core_run_card(&mut live.state, self.input.locale), live.state.status == RunStatus::Done)
        };
        self.try_update(card, done).await;
        Ok(())
    }

    pub(super) async fn send_preserved_progress_notice(&self, partial_progress: &str, notice: Option<&str>) -> bool {
        let banner = host_t!(self.input.locale, "停止前的最后进展（非最终结果）");
        let notice = notice.filter(|notice| !notice.is_empty()).map(|notice| format!("\n\n{notice}")).unwrap_or_default();
        self.send_text(&format!("**{banner}**\n\n{partial_progress}{notice}")).await
    }

    async fn send_text(&self, text: &str) -> bool {
        send_core_markdown(&self.input.channel, &self.input.chat_id, text, self.input.managed_options()).await.is_ok()
    }

    fn visible_partial_progress(&self) -> String {
        visible_progress_segments(&self.live.borrow().state, self.input.locale).join("\n\n")
    }

    /// Finalizes a run stopped by a limit; what its card could not show goes out
    /// as text.
    async fn settle_limit(self: Rc<Self>, notice: String) -> Res {
        let result = self.enqueue_finalize(None, FinalizeOptions { fallback_notice: Some(notice.clone()), ..Default::default() }).await?;
        let delta = result.unpublished_progress.clone().unwrap_or_else(|| self.visible_partial_progress());
        if !result.backup_attempted {
            if result.progress_shown != Some(true) && !delta.is_empty() {
                self.send_preserved_progress_notice(&delta, Some(&notice)).await;
            } else if result.notice_shown != Some(true) {
                self.send_text(&notice).await;
            }
        }
        Ok(())
    }

    /// Seals the live state with `status` and shows `text` as the answer.
    fn settle_with_answer(self: &Rc<Self>, text: &str, status: RunStatus, error_text: &str) -> Promise<RunFinishResult> {
        let answer = {
            let mut live = self.live.borrow_mut();
            let answer = live.settle_answer(text);
            live.state.status = status;
            live.state.error_text = error_text.to_owned();
            live.state.footer = None;
            answer
        };
        self.cancel_scheduled_update(true);
        self.enqueue_finalize(Some(answer), FinalizeOptions::default())
    }

    /// Enters a terminal status without an answer.
    fn stop_with(&self, change: impl FnOnce(&mut CoreRunState)) {
        {
            let mut live = self.live.borrow_mut();
            change(&mut live.state);
            live.state.footer = None;
        }
        self.cancel_scheduled_update(true);
    }
}

/// What the App holds of a controller. The work of each call goes on when the
/// caller stops waiting for it.
pub(super) struct RunCardHandle(pub Rc<Controller>);

#[async_trait(?Send)]
impl RunCardController for RunCardHandle {
    fn apply(&self, event: EngineStreamEvent) -> Promise<()> {
        let this = &self.0;
        if matches!(event, EngineStreamEvent::PlanUpdate { continuation: true, .. }) {
            let work = this.clone();
            return this.enqueue_patch(async move { work.amend_plan(event).await });
        }
        let urgent = {
            let live = &mut *this.live.borrow_mut();
            // A late engine event after the card was finalized must not mutate the
            // rendered state, nor re-arm an update that would revert the finished card.
            if live.terminal {
                return Promise::resolved(());
            }
            let previous_phase = live.phase();
            if let Some(run) = &mut live.state.native_run {
                record_run_event(run, &event);
                if this.input.is_aborted() {
                    run.phase = RecordPhase::Stopping;
                }
            }
            // A child contributes public evidence, never parent answer text, tools or
            // terminal state. The scoped presenter handles detached/background work.
            if matches!(event, EngineStreamEvent::Scoped(_)) {
                false
            } else {
                live.apply_card_event(&event);
                // Engine completion is not turn completion: files, images, continuation
                // cards, and durable delivery bookkeeping may still be pending while the
                // conversation queue remains intentionally held. Never show "Done" yet.
                if matches!(event, EngineStreamEvent::Result(_)) {
                    live.state.status = RunStatus::Delivering;
                }
                live.phase() != previous_phase
            }
        };
        // Coalesced, non-blocking: never await the live update.
        this.schedule_update(urgent);
        Promise::resolved(())
    }

    fn is_finished(&self) -> bool {
        self.0.live.borrow().terminal
    }

    fn set_phase(&self, phase: RunPhase) {
        {
            let mut live = self.0.live.borrow_mut();
            if live.terminal || live.phase().is_none_or(|phase| phase == RecordPhase::Stopping) {
                return;
            }
            live.set_phase(match phase {
                RunPhase::WaitingApproval => RecordPhase::WaitingApproval,
                RunPhase::WaitingAnswer => RecordPhase::WaitingAnswer,
                RunPhase::Working => RecordPhase::Working,
            });
        }
        self.0.schedule_update(true);
    }

    async fn split_continuation(&self, anchor: Option<ContinuationAnchor>) -> Res {
        Promise::start(self.0.clone().split(anchor)).await
    }

    /// Await any in-flight split publications and retry pending segment seals
    /// before resolving final turn text.
    async fn settle_pending_splits(&self) -> Res {
        let this = self.0.clone();
        self.0.enqueue_patch(async move { this.flush_unsealed_segments(3).await }).await
    }

    async fn mark_steer(&self, identity: SteerInputIdentity) -> Res {
        {
            let live = &mut *self.0.live.borrow_mut();
            if live.terminal {
                return Ok(());
            }
            let marks = &live.active().steer_marks;
            // Retain the earliest positions. Further inputs use the tail in sending order.
            let known = |mark: &SteerMark| mark.identity.user_id == identity.user_id && mark.identity.request_id == identity.request_id;
            if marks.len() >= MAX_RUN_STEER_MARKS || marks.iter().any(known) {
                return Ok(());
            }
            let before_text = stream_text_count(&live.state, self.0.input.locale);
            live.active().steer_marks.push(SteerMark { identity, before_text });
            mark_stream_text_boundary(&mut live.state, self.0.input.locale);
        }
        self.0.schedule_update(true);
        Ok(())
    }

    fn begin_answer_attempt(&self) {
        let mut live = self.0.live.borrow_mut();
        if let Some(CoreRunBlock::Text(last)) = live.state.blocks.last_mut() {
            last.streaming = false;
        }
        live.answer_attempt_start_block = live.state.blocks.len();
    }

    /// Recovery creates a new adapter turn; the card retains sources from all
    /// attempts in this run. Resolve before callers clean or split the answer.
    fn resolve_final_text(&self, text: &str, scope: Option<AnswerScope>) -> String {
        let mut live = self.0.live.borrow_mut();
        live.resolved_final_text_segment = Some(live.segments.len() - 1);
        // Whole-turn adapters can replay the draft's file directives. Once
        // Teamwork has an answer, only the continuation can deliver new files.
        let answered = self.0.input.teamwork_input && live.active().follows_answer();
        let stripped = live.strip_published_text_prefix(text, scope, !answered);
        if scope != Some(AnswerScope::Segment) {
            live.retire_retained_creates(&stripped);
        }
        let answer = resolve_core_final_answer_text(&live.state, &stripped, live.answer_attempt_start_block);
        let options = CodexWebCitationOptions { sources: live.state.web_sources.as_ref(), preserve_unresolved: true, ..Default::default() };
        render_codex_web_citations(&answer, self.0.input.locale, options)
    }

    async fn begin_delivery(&self, text: &str) -> Res<RunFinishResult> {
        let answer = {
            let mut live = self.0.live.borrow_mut();
            let answer = live.settle_answer(text);
            live.state.status = RunStatus::Delivering;
            answer
        };
        self.0.cancel_scheduled_update(false);
        self.0.enqueue_finalize(Some(answer), FinalizeOptions::default()).await
    }

    async fn finish(&self, text: &str, options: FinishOptions) -> Res<RunFinishResult> {
        let answer = {
            let mut live = self.0.live.borrow_mut();
            live.final_files = options.file_message_ids.unwrap_or_default();
            let answer = live.settle_answer(text);
            live.state.goal_turn_ended |= options.goal_turn_ended;
            answer
        };
        self.0.cancel_scheduled_update(true);
        self.0.enqueue_finalize(Some(answer), FinalizeOptions::default()).await
    }

    async fn fail_delivery(&self, text: &str, error_text: &str) -> Res<RunFinishResult> {
        self.0.settle_with_answer(text, RunStatus::DeliveryError, error_text).await
    }

    async fn finish_partial(&self, text: &str, error_text: &str) -> Res<RunFinishResult> {
        self.0.settle_with_answer(text, RunStatus::Partial, error_text).await
    }

    async fn fail(&self, text: &str) -> Res<bool> {
        // "partial" must mean "part of the ANSWER already arrived": only when the
        // latest text block landed AFTER the last tool event was the engine
        // already writing its reply when it died (text→crash with no tools also
        // qualifies). Text that only PRECEDES the last tool call is pre-tool
        // narration ("let me check…") — a crash there is a plain error, not a
        // partial answer the operator can trust.
        let locale = self.0.input.locale;
        let partial = {
            let live = self.0.live.borrow();
            let closing = live.state.blocks.iter().rev().map_while(CoreRunBlock::text);
            closing.into_iter().any(|block| !trim(&clean_card_text(block.content(), locale)).is_empty())
        };
        self.0.stop_with(|state| {
            state.status = if partial { RunStatus::Partial } else { RunStatus::Error };
            state.error_text = text.to_owned();
        });
        let (this, text) = (self.0.clone(), text.to_owned());
        Promise::start(async move {
            let notice = Some(text.clone()).filter(|text| !text.is_empty());
            let result = this.enqueue_finalize(None, FinalizeOptions { fallback_notice: notice, ..Default::default() }).await?;
            let delta = result.unpublished_progress.clone().unwrap_or_else(|| this.visible_partial_progress());
            let notice_shown = result.notice_shown == Some(true);
            if !result.backup_attempted {
                if result.progress_shown != Some(true) && !delta.is_empty() {
                    let notice = (!notice_shown || len16(trim(&text)) > 400).then_some(text.as_str());
                    this.send_preserved_progress_notice(&delta, notice).await;
                } else if !notice_shown && !text.is_empty() {
                    this.send_text(&text).await;
                }
            }
            Ok(partial)
        })
        .await
    }

    async fn interrupt(&self, text: Option<&str>) -> Res {
        let text = text.filter(|text| !text.is_empty()).map(str::to_owned);
        self.0.stop_with(|state| {
            state.status = RunStatus::Interrupted;
            if let Some(text) = &text {
                state.result_text = text.clone();
            }
        });
        let this = self.0.clone();
        Promise::start(async move {
            let stopped = host_t!(this.input.locale, "已停止。");
            let stop_notice = text.clone().unwrap_or_else(|| stopped.clone());
            let options = FinalizeOptions { fallback_notice: Some(stop_notice.clone()), ..Default::default() };
            let result = this.enqueue_finalize(text.clone(), options).await?;
            let delta = result.unpublished_progress.clone().unwrap_or_else(|| this.visible_partial_progress());
            let notice_shown = result.notice_shown == Some(true);
            if !result.backup_attempted {
                if result.progress_shown != Some(true) && !delta.is_empty() {
                    let notice = text.or((!notice_shown).then_some(stopped));
                    this.send_preserved_progress_notice(&delta, notice.as_deref()).await;
                } else if !notice_shown {
                    this.send_text(&stop_notice).await;
                } else if let Some(text) = text.filter(|_| !result.shown) {
                    this.send_text(&text).await;
                }
            }
            Ok(())
        })
        .await
    }

    fn matches_goal(&self, run_id: &str) -> bool {
        let live = self.0.live.borrow();
        matches!(live.state.status, RunStatus::Running | RunStatus::Delivering)
            && live.state.goal_objective.as_ref().is_some_and(|text| !text.trim().is_empty())
            && live.state.native_run.as_ref().is_some_and(|run| run.id == run_id && run.ended_at.is_none() && run.phase != RecordPhase::Stopping)
    }

    fn set_goal_objective(&self, objective: &str) {
        {
            let mut live = self.0.live.borrow_mut();
            if live.terminal {
                return;
            }
            live.state.goal_objective = Some(objective.to_owned());
        }
        self.0.schedule_update(true);
    }

    async fn discard(&self, withdrawn: bool) -> Res {
        let locale = self.0.input.locale;
        self.0.stop_with(|state| {
            state.status = RunStatus::Interrupted;
            state.error_text = host_t!(locale, if withdrawn { "消息已撤回。" } else { "消息未发送。" });
        });
        let this = self.0.clone();
        let work = async move {
            this.clone().finalize(None, FinalizeOptions { discard_progress: true, ..Default::default() }).await?;
            let message_id = this.live.borrow().message_id.clone();
            if message_id.is_empty() { Ok(()) } else { this.input.channel.recall_message(&message_id).await }
        };
        self.0.enqueue_patch(work).await
    }

    async fn idle_timeout(&self, minutes: f64) -> Res {
        self.0.stop_with(|state| {
            state.status = RunStatus::IdleTimeout;
            state.idle_timeout_minutes = Some(minutes);
        });
        let notice =
            host_t!(self.0.input.locale, "{0} 分钟无响应，任务已自动终止。原会话和已完成工作已保留，请先核对已完成步骤，再在本对话继续剩余工作。", minutes);
        Promise::start(self.0.clone().settle_limit(notice)).await
    }

    async fn runtime_limit(&self, minutes: f64) -> Res {
        self.0.stop_with(|state| {
            state.status = RunStatus::RuntimeLimit;
            state.runtime_limit_minutes = Some(minutes);
        });
        let key = if self.0.visible_partial_progress().is_empty() {
            "本轮达到 {0} 分钟运行上限已自动停止（非崩溃）。原会话已保留；请在本对话发送消息继续处理剩余工作。"
        } else {
            "本轮达到 {0} 分钟运行上限已自动停止（非崩溃）。以上仅是停止前的最后进展，并非最终结果，其中提到的下一步并未继续执行。原会话和已完成工作已保留；请先核对已完成步骤，再在本对话发送消息继续剩余工作，无需盲目重跑已完成操作。"
        };
        Promise::start(self.0.clone().settle_limit(host_t!(self.0.input.locale, key, minutes))).await
    }
}
