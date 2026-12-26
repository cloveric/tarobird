//! A run can continue in further cards, below a message of its owner or an
//! answered question. Each card shows one segment of the run.
use std::rc::Rc;
use std::time::Duration;

use tb_core_api::{Card, ContinuationAnchor, ManagedCard, SendInput, SteerInputIdentity};
use tb_engine_api::Locale;
use tb_js::string::{trim, trim_start};
use tb_js::timer::set_timeout;
use tb_js::{Map, Res, Value, obj, re};
use tb_protocol::run::EntryKind;

use super::AnswerScope;
use super::controller::{Controller, Live};
use tb_cards::card_renderer::{
    CleanOptions, CoreRunBlock, CoreRunState, RunStatus, TextBlock, clean_card_text_with, render_core_run_card, render_core_run_card_compact,
};
use tb_cards::managed_card::send_managed_card;
use tb_cards::run_record::settle_run_questions;

const MAX_UNSEALED_RETRIES: u32 = 24;
const MAX_PRIOR_ANCHORS: usize = 64;

/// An input the owner sent while the card was live, and how many of its text
/// elements came before it.
pub(super) struct SteerMark {
    pub identity: SteerInputIdentity,
    pub before_text: usize,
}

/// What a segment said before the run went on below it.
pub(super) struct Frozen {
    keep: bool,
    raw_texts: Vec<String>,
    /// Full and compact, until one of them is the last state of the message.
    cards: Option<(Card, Card)>,
}

/// Segments are never removed: a segment's index is its id.
#[derive(Default)]
pub(super) struct Segment {
    pub anchor: Option<ContinuationAnchor>,
    pub prior_anchors: Vec<ContinuationAnchor>,
    pub steer_marks: Vec<SteerMark>,
    /// Empty until its card has been sent.
    pub message_id: String,
    pub handle: Option<ManagedCard>,
    pub frozen: Option<Frozen>,
    /// Nothing is left to send for a frozen segment.
    pub settled: bool,
}

impl Segment {
    /// The run went on below an answered question.
    pub fn follows_answer(&self) -> bool {
        self.anchor.iter().chain(&self.prior_anchors).any(|anchor| anchor.after_action_id.as_ref().is_some_and(|id| !id.is_empty()))
    }

    fn settle(&mut self) {
        self.settled = true;
        if let Some(frozen) = &mut self.frozen {
            frozen.cards = None;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Seal {
    /// The message gets the frozen card.
    Update,
    /// The frozen card still has to be sent.
    Create,
    /// Nothing to keep: the message goes away.
    Recall,
}

/// A frozen segment whose last state has not reached the App yet.
#[derive(Clone, Copy)]
pub(super) struct Unsealed {
    segment: usize,
    seal: Seal,
}

fn serialize_anchor(anchor: &ContinuationAnchor) -> Map<String, Value> {
    let filled = |id: &Option<String>| id.clone().filter(|id| !id.is_empty());
    let client_msg = anchor.after_client_msg.as_ref();
    let anchor = obj! {
        "afterMessageId" ?: filled(&anchor.after_message_id),
        "afterActionId" ?: filled(&anchor.after_action_id),
        "afterClientMsg" ?: client_msg.map(|(user_id, request_id)| obj! { "userId": user_id.clone(), "requestId": request_id.clone() }),
    };
    match anchor {
        Value::Object(fields) => fields,
        _ => Map::new(),
    }
}

pub(super) fn with_segment_meta(mut card: Card, index: usize, segment: &Segment, final_files: &[String]) -> Card {
    let Value::Object(body) = &mut card.body else { return card };
    let mut meta = Map::new();
    meta.insert("index".into(), index.into());
    if !final_files.is_empty() && segment.follows_answer() {
        meta.insert("fileMessageIds".into(), final_files.into());
    }
    meta.extend(segment.anchor.iter().flat_map(serialize_anchor));
    let prior: Vec<Value> = segment.prior_anchors.iter().map(serialize_anchor).filter(|anchor| !anchor.is_empty()).map(Value::Object).collect();
    if !prior.is_empty() {
        meta.insert("priorAnchors".into(), prior[prior.len().saturating_sub(MAX_PRIOR_ANCHORS)..].into());
    }
    body.insert("appRunSegment".into(), Value::Object(meta));
    if !segment.steer_marks.is_empty() {
        let marks = segment.steer_marks.iter().map(|mark| {
            obj! {
                "requestId": mark.identity.request_id.clone(),
                "userId": mark.identity.user_id.clone(),
                "targetId": mark.identity.target_id.clone(),
                "beforeText": mark.before_text,
            }
        });
        body.insert("appSteerMarks".into(), marks.collect());
    }
    card
}

fn is_ask_tool_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("AskUserQuestion") || re!("^request_user_input", "i").test(name)
}

pub(super) fn has_visible_segment_content(state: &CoreRunState, locale: Locale) -> bool {
    let sources = state.web_sources.as_ref();
    let shows_text = |text: &str| {
        let options = CleanOptions { sources, streaming: false, preserve_unresolved: false };
        !trim(&clean_card_text_with(text, locale, options)).is_empty()
    };
    state.blocks.iter().any(|block| match block {
        CoreRunBlock::Text(text) => !trim(&text.cleaned(locale, sources, false)).is_empty(),
        CoreRunBlock::Tool(tool) => !is_ask_tool_name(tool.tool_name()),
    }) || !trim(&state.reasoning.content).is_empty()
        || state.plan.is_some()
        || state.native_run.as_ref().is_some_and(|run| {
            run.entries().iter().any(|entry| match entry.kind {
                EntryKind::Question => false,
                EntryKind::Tool => !is_ask_tool_name(entry.name.as_deref().unwrap_or("")),
                EntryKind::Thinking => !trim(entry.text.as_deref().unwrap_or("")).is_empty(),
                EntryKind::Text if entry.name.as_deref().is_none_or(str::is_empty) => shows_text(entry.text.as_deref().unwrap_or("")),
                _ => true,
            })
        })
}

impl Live {
    pub fn active(&mut self) -> &mut Segment {
        let last = self.segments.len() - 1;
        &mut self.segments[last]
    }

    /// Texts published before the last split, in the order of the segments, and
    /// only of earlier frozen segments whose message exists.
    pub fn published_raw_texts(&self) -> impl Iterator<Item = &str> {
        let earlier = self.segments[..self.segments.len() - 1].iter().filter(|segment| !segment.message_id.is_empty());
        earlier.filter_map(|segment| segment.frozen.as_ref()).filter(|frozen| frozen.keep).flat_map(|frozen| frozen.raw_texts.iter().map(String::as_str))
    }

    pub fn strip_published_text_prefix(&mut self, text: &str, scope: Option<AnswerScope>, preserve_directives: bool) -> String {
        // When an adapter explicitly scopes its final text to the post-split
        // segment (e.g. OMP message_end after live steer adoption), never strip
        // anything even if the new reply legitimately repeats an earlier heading.
        if scope == Some(AnswerScope::Segment) || text.is_empty() {
            return text.to_owned();
        }
        let published: Vec<&str> = self.published_raw_texts().filter(|text| !trim(text).is_empty()).collect();
        if published.is_empty() {
            return text.to_owned();
        }
        let blocks: Vec<&str> = self.state.blocks.iter().filter_map(CoreRunBlock::text).map(TextBlock::content).collect();
        let streamed = blocks.concat();
        let (current, last_current) = (trim(&streamed), trim(blocks.last().copied().unwrap_or("")));
        // If final text matches what this continuation segment already streamed,
        // never strip anything even if this segment legitimately repeats an earlier phrase.
        if !current.is_empty() && trim(text) == current {
            return text.to_owned();
        }
        let continues_streamed = |text: &str| !current.is_empty() && (text.starts_with(current) || !last_current.is_empty() && text.starts_with(last_current));
        let mut remaining = text;
        let mut all_newline_or_end_boundaries = true;
        for segment in published {
            let after = remaining.strip_prefix(segment).or_else(|| trim_start(remaining).strip_prefix(trim(segment)));
            let Some(after) = after else { return text.to_owned() };
            let is_line_or_end = after.is_empty() || after.starts_with('\n') || after.starts_with("\r\n");
            // Never cut inside a word or mid-sentence unless the remainder aligns
            // with what this continuation segment actually streamed.
            if !is_line_or_end && !continues_streamed(trim_start(after)) {
                return text.to_owned();
            }
            all_newline_or_end_boundaries &= is_line_or_end;
            remaining = after;
        }
        let stripped_prefix = &text[..text.len() - remaining.len()];
        if preserve_directives && re!(r"\[send-(?:file|image):|```file:|<tool\b").test(stripped_prefix) {
            self.resolved_final_text_segment = None;
            return text.to_owned();
        }
        let candidate = trim_start(remaining);
        // Empty: exact replay of already-published pre-split text with no new
        // continuation content. Without continuation deltas, strip only when
        // every prior segment ended on a line break (or explicit full-turn scope).
        let strip = candidate.is_empty()
            || if current.is_empty() { scope == Some(AnswerScope::Turn) || all_newline_or_end_boundaries } else { continues_streamed(trim(candidate)) };
        if strip { candidate } else { text }.to_owned()
    }

    /// When an earlier frozen segment still failed to create on the Hub and its
    /// content is preserved inside this cumulative final answer, retire the
    /// deferred creation retry so late recovery will not duplicate it.
    pub fn retire_retained_creates(&mut self, answer: &str) {
        let segments = &mut self.segments;
        self.unsealed.retain(|item| {
            let segment = &mut segments[item.segment];
            let Some(frozen) = segment.frozen.as_ref().filter(|frozen| !frozen.raw_texts.is_empty()) else { return true };
            if item.seal != Seal::Create || !segment.message_id.is_empty() || !frozen.raw_texts.iter().all(|raw| answer.contains(trim(raw))) {
                return true;
            }
            segment.settle();
            false
        });
    }

    /// Freezes the live segment and makes a new, empty one the live one.
    /// Returns the index of the frozen one.
    pub fn freeze_active(&mut self, anchor: Option<ContinuationAnchor>, next: CoreRunState, locale: Locale) -> usize {
        let index = self.segments.len() - 1;
        let mut old = std::mem::replace(&mut self.state, next);
        let keep = has_visible_segment_content(&old, locale);
        let (mut raw_texts, mut cards) = (Vec::new(), None);
        // Without a steer the split follows a question, whose call would keep spinning on the closed card.
        let follows_question = anchor.as_ref().is_none_or(|anchor| anchor.after_action_id.as_ref().is_some_and(|id| !id.is_empty()));
        let asked = old.native_run.as_mut().filter(|_| follows_question).map(settle_run_questions).unwrap_or_default();
        if keep {
            let texts = old.blocks.iter().filter_map(CoreRunBlock::text).map(TextBlock::content);
            raw_texts.extend(texts.filter(|text| !trim(text).is_empty()).map(str::to_owned));
            for block in &mut old.blocks {
                match block {
                    CoreRunBlock::Text(text) => text.streaming = false,
                    CoreRunBlock::Tool(tool) => tool.finish_if_among(&asked),
                }
            }
            old.reasoning.active = false;
            old.status = RunStatus::Done;
            old.footer = None;
            let segment = &self.segments[index];
            let full = render_core_run_card(&mut old, locale);
            let compact = render_core_run_card_compact(&mut old, locale);
            // A frozen card has finished streaming, but the turn continues below.
            // Do not advertise a final outcome on this intermediate segment.
            let frozen = |card| {
                let mut card = with_segment_meta(card, index, segment, &self.final_files);
                if let Some(meta) = card.body.get_mut("appRunSegment").and_then(Value::as_object_mut) {
                    meta.insert("continued".into(), true.into());
                }
                card
            };
            cards = Some((frozen(full), frozen(compact)));
        }
        self.segments[index].frozen = Some(Frozen { keep, raw_texts, cards });
        let prior_anchors = self.segments.iter().skip(1).filter_map(|segment| segment.anchor.clone()).collect();
        self.segments.push(Segment { anchor, prior_anchors, ..Default::default() });
        index
    }
}

impl Controller {
    /// True when nothing is left to do for the segment.
    async fn seal_segment_once(&self, item: &Unsealed) -> Res<bool> {
        let index = item.segment;
        let (message_id, handle, cards) = {
            let mut live = self.live.borrow_mut();
            let segment = &mut live.segments[index];
            if segment.settled {
                return Ok(true);
            }
            if item.seal == Seal::Create && !segment.message_id.is_empty() {
                segment.settle();
                return Ok(true);
            }
            (segment.message_id.clone(), segment.handle.clone(), segment.frozen.as_ref().and_then(|frozen| frozen.cards.clone()))
        };
        let sealed = match (item.seal, cards) {
            (Seal::Recall, _) => self.input.channel.recall_message(&message_id).await.is_ok(),
            (Seal::Update, Some((full, compact))) => {
                self.try_update_target(&message_id, handle.as_ref(), full, false).await
                    || self.try_update_target(&message_id, handle.as_ref(), compact, false).await
            }
            (Seal::Create, Some((full, _))) => match self.send_fresh_card(full).await? {
                Some((message_id, handle)) => {
                    let mut live = self.live.borrow_mut();
                    live.segments[index].message_id = message_id;
                    live.segments[index].handle = handle;
                    true
                }
                None => false,
            },
            // The cards of a segment that is not settled are never dropped.
            (_, None) => true,
        };
        if sealed {
            self.live.borrow_mut().segments[index].settle();
        }
        Ok(sealed)
    }

    /// Sends a card as a new message, not as an update of one: as managed card,
    /// or once more as a plain one. It is also the last resort when every
    /// update in place is rejected, which keeps the finished answer in a card
    /// instead of spilling to plain text.
    pub(super) async fn send_fresh_card(&self, card: Card) -> Res<Option<(String, Option<ManagedCard>)>> {
        let input = &self.input;
        if let Some(managed) = send_managed_card(&input.channel, &input.chat_id, card.clone(), input.managed_options()).await? {
            return Ok(Some((managed.message_id().to_owned(), Some(managed))));
        }
        let sent = input.channel.send(&input.chat_id, SendInput::Card(card), input.reply_options()).await;
        Ok(sent.ok().map(|message_id| (message_id, None)))
    }

    pub(super) async fn flush_unsealed_segments(&self, max_attempts: usize) -> Res {
        for attempt in 0..max_attempts {
            if self.live.borrow().unsealed.is_empty() {
                break;
            }
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(if attempt == 1 { 100 } else { 250 })).await;
            }
            // A cumulative answer may retire earlier creates during the send.
            // Segment ids are stable, positions in the retry queue are not.
            let pending = self.live.borrow().unsealed.clone();
            for item in pending {
                if self.seal_segment_once(&item).await? {
                    let mut live = self.live.borrow_mut();
                    live.unsealed.retain(|known| known.segment != item.segment);
                    live.unsealed_failures = 0;
                }
            }
        }
        Ok(())
    }

    pub(super) fn schedule_unsealed_retry(self: &Rc<Self>) {
        let mut live = self.live.borrow_mut();
        if live.unsealed.is_empty() || live.unsealed_timer.is_some() || live.unsealed_failures >= MAX_UNSEALED_RETRIES {
            return;
        }
        live.unsealed_failures += 1;
        let delay = (150 * (1 << (live.unsealed_failures - 1).min(4))).min(2000);
        let this = self.clone();
        live.unsealed_timer = Some(set_timeout(delay, move || {
            if let Some(timer) = this.live.borrow_mut().unsealed_timer.take() {
                timer.forget();
            }
            let work = this.clone();
            drop(this.enqueue_patch(async move {
                work.flush_unsealed_segments(1).await?;
                work.schedule_unsealed_retry();
                Ok(())
            }));
        }));
    }

    /// Brings a frozen segment to its last state, now or in a later retry.
    pub(super) async fn settle_frozen_segment(self: &Rc<Self>, index: usize) -> Res {
        let item = {
            let mut live = self.live.borrow_mut();
            if live.unsealed.iter().any(|item| item.segment == index) {
                return Ok(());
            }
            let segment = &mut live.segments[index];
            let Some(frozen) = segment.frozen.as_ref().filter(|_| !segment.settled) else { return Ok(()) };
            let seal = match (frozen.keep, segment.message_id.is_empty()) {
                (true, false) => Seal::Update,
                (true, true) => Seal::Create,
                (false, false) => Seal::Recall,
                (false, true) => {
                    segment.settle();
                    return Ok(());
                }
            };
            Unsealed { segment: index, seal }
        };
        if !self.seal_segment_once(&item).await? {
            let mut live = self.live.borrow_mut();
            if !live.unsealed.iter().any(|known| known.segment == index) {
                live.unsealed.push(item);
                drop(live);
                self.schedule_unsealed_retry();
            }
        }
        Ok(())
    }
}
