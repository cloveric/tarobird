//! The last update of a card.
use std::rc::Rc;

use tb_core_api::{Card, ManagedCard};
use tb_js::Res;
use tb_js::string::trim;

use super::controller::Controller;
use super::progress::{collect_card_text, rendered_progress_segments, unpublished_progress_delta, visible_progress_segments};
use super::segments::has_visible_segment_content;
use super::{RunFinishReason, RunFinishResult};
use tb_cards::card_renderer::{
    CleanOptions, RunStatus, clean_card_text_with, render_core_run_card, render_core_run_card_compact, render_core_run_card_minimal, retained_stream_progress,
};

#[derive(Default)]
pub(super) struct FinalizeOptions {
    pub fallback_notice: Option<String>,
    /// Progress that was shown may disappear.
    pub discard_progress: bool,
}

/// What a card shows, noted before it is sent.
struct Shown {
    published: Vec<String>,
    /// All its text, where it decides about a fallback.
    text: String,
}

/// The state of the run when its last update began. Another end of the run can
/// change it while a card is on its way.
struct Landing {
    partial_segments: Vec<String>,
    error_text: String,
    stopped: bool,
    preserve_progress: bool,
}

impl Landing {
    fn note(&self, card: &Card) -> Shown {
        Shown {
            published: rendered_progress_segments(&card.body, &self.error_text, || !self.partial_segments.is_empty()),
            text: collect_card_text(&card.body["body"]),
        }
    }

    fn shown(reason: RunFinishReason) -> RunFinishResult {
        RunFinishResult { shown: true, notice_shown: Some(true), progress_shown: Some(true), unpublished_progress: None, backup_attempted: false, reason }
    }
}

impl Controller {
    fn landed(&self, shown: Shown, landing: Landing, reason: RunFinishReason) -> RunFinishResult {
        let mut live = self.live.borrow_mut();
        live.last_published_segments = shown.published;
        if !landing.stopped || !landing.preserve_progress {
            return Landing::shown(reason);
        }
        // Steer boundaries are presentation offsets within the original prose.
        // Check each displayed part before deciding whether to send a fallback.
        let displayed = match retained_stream_progress(&live.state, self.input.locale) {
            Some(progress) => progress.into_iter().map(|part| trim(&part.text).to_owned()).collect(),
            None => landing.partial_segments,
        };
        let missing: Vec<String> = displayed.into_iter().filter(|segment| !shown.text.contains(segment.as_str())).collect();
        if missing.is_empty() {
            return Landing::shown(reason);
        }
        RunFinishResult { shown: false, progress_shown: Some(false), unpublished_progress: Some(missing.join("\n\n")), ..Landing::shown(reason) }
    }

    /// A new message shows the run from now on.
    fn adopt(&self, message_id: String, handle: Option<ManagedCard>) {
        let mut live = self.live.borrow_mut();
        let segment = live.active();
        segment.message_id = message_id.clone();
        segment.handle = handle.clone();
        live.message_id = message_id;
        live.handle = handle;
    }

    /// Terminal update: guarantee the card leaves the "running" state and the
    /// answer is not lost. Try the full card, then the compact card, and as a
    /// last resort deliver the text directly so a failed update never swallows it.
    /// The result says whether the full answer is visible in the rendered card.
    /// When it is not (the card fell back to the tiny terminal card), the caller
    /// delivers the answer as a separate text message so nothing is lost.
    ///
    /// An answer of any length fits into a card of the App.
    pub(super) async fn finalize(self: Rc<Self>, text: Option<String>, options: FinalizeOptions) -> Res<RunFinishResult> {
        let (channel, locale) = (&self.input.channel, self.input.locale);
        let text = text.filter(|text| !text.is_empty());
        if !self.live.borrow().unsealed.is_empty() {
            self.flush_unsealed_segments(3).await?;
            self.schedule_unsealed_retry();
        }
        if self.is_empty_continuation(text.as_deref()) {
            let message_id = self.live.borrow().message_id.clone();
            if !message_id.is_empty() {
                let _ = channel.recall_message(&message_id).await;
            }
            let mut live = self.live.borrow_mut();
            live.message_id = String::new();
            live.handle = None;
            return Ok(RunFinishResult { notice_shown: None, progress_shown: None, ..Landing::shown(RunFinishReason::Fit) });
        }
        let (landing, guards_published, message_id) = {
            let live = self.live.borrow();
            let stopped =
                matches!(live.state.status, RunStatus::RuntimeLimit | RunStatus::IdleTimeout | RunStatus::Interrupted | RunStatus::Error | RunStatus::Partial);
            let landing = Landing {
                partial_segments: visible_progress_segments(&live.state, locale),
                error_text: live.state.error_text.clone(),
                stopped,
                preserve_progress: !options.discard_progress,
            };
            let guards_published = stopped && landing.preserve_progress && !live.last_published_segments.is_empty();
            (landing, guards_published, live.message_id.clone())
        };
        let stopped = landing.stopped;
        let full_card = {
            let live = &mut *self.live.borrow_mut();
            let card = render_core_run_card(&mut live.state, locale);
            live.with_active_meta(card)
        };
        let full = landing.note(&full_card);
        if message_id.is_empty() {
            return Ok(match self.send_fresh_card(full_card).await? {
                Some((message_id, handle)) => {
                    self.adopt(message_id, handle);
                    self.landed(full, landing, RunFinishReason::Fit)
                }
                None => RunFinishResult {
                    shown: false,
                    notice_shown: None,
                    progress_shown: None,
                    unpublished_progress: None,
                    backup_attempted: false,
                    reason: RunFinishReason::UpdateFailed,
                },
            });
        }
        let preserves_published =
            |shown: &Shown| !guards_published || self.live.borrow().last_published_segments.iter().all(|segment| shown.text.contains(segment.as_str()));
        let full_preserves_published = preserves_published(&full);
        if full_preserves_published && self.try_update(full_card.clone(), false).await {
            return Ok(self.landed(full, landing, RunFinishReason::Fit));
        }
        let compact_card = {
            let live = &mut *self.live.borrow_mut();
            let card = render_core_run_card_compact(&mut live.state, locale);
            live.with_active_meta(card)
        };
        let compact = landing.note(&compact_card);
        if preserves_published(&compact) && self.try_update(compact_card.clone(), false).await {
            return Ok(self.landed(compact, landing, RunFinishReason::Fit));
        }
        // Every in-place update was rejected (or skipped because compact would drop already-published
        // progress). When the card preserves all published progress, a fresh SEND can land
        // where an update in place couldn't.
        if (text.is_some() || stopped) && full_preserves_published {
            let stale_message_id = self.live.borrow().message_id.clone();
            let card = self.live.borrow().with_active_meta(full_card);
            if let Some((message_id, handle)) = self.send_fresh_card(card).await? {
                if !stale_message_id.is_empty() {
                    let _ = channel.recall_message(&stale_message_id).await;
                }
                // Future updates target the fresh card.
                self.adopt(message_id, handle);
                return Ok(self.landed(full, landing, RunFinishReason::FreshCard));
            }
        }
        let partial_progress = landing.partial_segments.join("\n\n");
        let unpublished_progress = unpublished_progress_delta(&partial_progress, &self.live.borrow().last_published_segments.join("\n\n"));
        if guards_published {
            // Never destructively overwrite already-displayed progress on the existing card with a
            // lossy compact or body-stripping minimal card before a durable copy exists.
            let kept = RunFinishResult {
                shown: false,
                notice_shown: Some(false),
                progress_shown: Some(unpublished_progress.is_empty()),
                unpublished_progress: Some(unpublished_progress),
                backup_attempted: false,
                reason: RunFinishReason::UpdateFailed,
            };
            if self.input.settled_by_delivery_ack {
                // Hub `acknowledgeDelivery` atomically settles this card in-place (preserving its
                // published progress and nativeRunPlan while setting terminal phase + runOutcome), so
                // keep the card body intact and only emit any unpublished delta + stop notice.
                return Ok(kept);
            }
            // Without Hub delivery-ACK settlement (e.g. cron/card-action), persist a durable
            // backup copy BEFORE allowing a lossy compact or minimal card to overwrite the card body.
            if !self.send_preserved_progress_notice(&partial_progress, options.fallback_notice.as_deref()).await {
                return Ok(RunFinishResult { backup_attempted: true, ..kept });
            }
            let settled = self.try_update(compact_card, false).await || self.try_update(self.minimal_card(), false).await;
            let reason = if settled { RunFinishReason::Fit } else { RunFinishReason::UpdateFailed };
            return Ok(RunFinishResult { backup_attempted: true, ..Landing::shown(reason) });
        }
        // Here either no progress was yet published on the card (safe to overwrite
        // with minimal) or this is a normal `done` delivery whose caller sends the
        // full answer as text.
        let minimal_landed = self.try_update(self.minimal_card(), false).await;
        let notice_shown = stopped && minimal_landed;
        let progress_shown = !landing.preserve_progress || partial_progress.is_empty();
        let shown = text.is_none() && notice_shown && progress_shown;
        Ok(RunFinishResult {
            shown,
            notice_shown: Some(notice_shown),
            progress_shown: Some(progress_shown),
            unpublished_progress: Some(if minimal_landed { partial_progress } else { unpublished_progress }),
            backup_attempted: false,
            reason: if shown { RunFinishReason::Fit } else { RunFinishReason::UpdateFailed },
        })
    }

    fn minimal_card(&self) -> Card {
        render_core_run_card_minimal(&mut self.live.borrow_mut().state, self.input.locale)
    }

    /// The run ended without anything to show below its last split.
    fn is_empty_continuation(&self, text: Option<&str>) -> bool {
        let live = self.live.borrow();
        let sources = live.state.web_sources.as_ref();
        let options = CleanOptions { sources, streaming: false, preserve_unresolved: false };
        live.published_raw_texts().next().is_some()
            // The card is the proof for separate file-only publications on retry.
            && live.final_files.is_empty()
            && live.state.status == RunStatus::Done
            && !has_visible_segment_content(&live.state, self.input.locale)
            && text.is_none_or(|text| trim(&clean_card_text_with(text, self.input.locale, options)).is_empty())
    }
}
