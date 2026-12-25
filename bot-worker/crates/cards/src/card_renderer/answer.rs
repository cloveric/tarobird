//! Which text of a run is its answer, and which belongs to the process.
use std::collections::HashSet;

use tb_engine_api::Locale;
use tb_js::string::{is_space, trim, trim_end};
use tb_js::{Value, re};
use tb_media::delivery_preflight::is_core_send_tool_name;
use tb_media::shared::tool_tags::{extract_core_tool_tag_matches, parse_core_tool_tag_payload};
use tb_protocol::run::{RUN_DELIVERY_ANSWER_ELEMENT, RUN_FINAL_ANSWER_ELEMENT};

use super::run_card::{Group, stream_groups, stream_text_element_id};
use super::state::{CoreRunBlock, CoreRunState, RunStatus};
use super::text::{CleanOptions, clean_card_text, clean_card_text_with, truncate};
use super::{CORE_CARD_ANSWER_MAX, state::TextBlock};
use crate::elements::{markdown_with_id, with};

const LOW_INFORMATION_TERMINAL_TEXTS: [&str; 20] = [
    "在跑了",
    "已经在跑了",
    "正在跑",
    "还在跑",
    "任务在跑了",
    "任务正在跑",
    "处理中",
    "正在处理",
    "还在处理",
    "我在处理",
    "我正在处理",
    "正在执行",
    "执行中",
    "运行中",
    "running",
    "still running",
    "it is running",
    "it's running",
    "in progress",
    "working on it",
];
const SUBSTANTIVE_FINAL_FALLBACK_MIN_CHARS: usize = 24;

fn is_low_information(cleaned: &str) -> bool {
    let text = trim(cleaned).to_lowercase();
    let text = text.trim_end_matches(|ch| is_space(ch) || matches!(ch, '。' | '.' | '!' | '！' | '?' | '？' | '…'));
    let words = text.split(is_space).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ");
    LOW_INFORMATION_TERMINAL_TEXTS.contains(&words.as_str())
}

/// A terminal reply that carries a delivery directive is never
/// low-information, whatever its prose says. Cleaning strips send tags before
/// the lookup, so "在跑了。[send-image:…]" classified as a placeholder and the
/// promotion replaced the WHOLE result — the tag included — so the file was
/// never delivered and no ledger row existed to redeliver it.
fn carries_delivery_directive(text: &str) -> bool {
    re!(r"\[send-(?:file|image):", "u").test(text)
        || re!(r"```file:[^\n`]+\n", "u").test(text)
        || extract_core_tool_tag_matches(text)
            .iter()
            .any(|found| parse_core_tool_tag_payload(&found.payload).is_ok_and(|tag| is_core_send_tool_name(&tag.name)))
}

fn last_substantive_assistant_text(state: &CoreRunState, start: usize) -> Option<&str> {
    let blocks = state.blocks.iter().skip(start).rev().filter_map(CoreRunBlock::text);
    let substantive = |block: &&TextBlock| {
        let cleaned = block.cleaned(Locale::Zh, state.web_sources.as_ref(), false);
        cleaned.chars().count() >= SUBSTANTIVE_FINAL_FALLBACK_MIN_CHARS && !is_low_information(&clean_card_text(&cleaned, Locale::Zh))
    };
    blocks.into_iter().find(substantive).map(TextBlock::content)
}

/// The canonical final answer. A few engines occasionally finish with a bare
/// lifecycle placeholder after already streaming the useful answer; prefer that
/// earlier user-visible assistant text, but never reasoning or tool output.
fn final_answer_text<'s>(state: &'s CoreRunState, result_text: &'s str, start: usize) -> &'s str {
    if !trim(result_text).is_empty() {
        if is_low_information(&clean_card_text(result_text, Locale::Zh)) && !carries_delivery_directive(result_text) {
            return last_substantive_assistant_text(state, start).unwrap_or(result_text);
        }
        return result_text;
    }
    let mut blocks = state.blocks.iter().skip(start).rev().filter_map(CoreRunBlock::text);
    blocks.find(|block| !trim(block.content()).is_empty()).map_or("", TextBlock::content)
}

/// Resolve a terminal result against assistant text emitted in the current
/// attempt, which began with the block at `block_start_index`.
pub fn resolve_core_final_answer_text(state: &CoreRunState, result_text: &str, block_start_index: usize) -> String {
    final_answer_text(state, result_text, block_start_index).to_owned()
}

/// True when a non-final stop (`runtime_limit` / `idle_timeout` /
/// `interrupted`) has no dedicated `resultText`, so all non-empty progress text
/// blocks belong in the visible body.
fn preserves_all_progress_blocks(state: &CoreRunState) -> bool {
    trim(&state.result_text).is_empty() && matches!(state.status, RunStatus::RuntimeLimit | RunStatus::IdleTimeout | RunStatus::Interrupted)
}

pub(super) fn terminal_card_answer_text(state: &CoreRunState, locale: Locale) -> String {
    let sources = state.web_sources.as_ref();
    if preserves_all_progress_blocks(state) {
        let blocks = state.blocks.iter().filter_map(CoreRunBlock::text).map(|block| block.cleaned(locale, sources, false));
        let shown: Vec<_> = blocks.filter(|text| !text.is_empty()).collect();
        if !shown.is_empty() {
            return shown.join("\n\n");
        }
    }
    let text = final_answer_text(state, &state.result_text, state.final_answer_block_start);
    clean_card_text_with(text, locale, CleanOptions { sources, streaming: state.status == RunStatus::Running, preserve_unresolved: false })
}

/// One text of a stopped card, with the id it had while it was live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamProgress {
    pub id: Option<String>,
    pub text: String,
}

/// Retain the live positions for stopped cards with steers. Final cleanup can
/// also reveal text (such as an incomplete citation notice) that had no live
/// id.
pub fn retained_stream_progress(state: &CoreRunState, locale: Locale) -> Option<Vec<StreamProgress>> {
    if state.steer_mark_locale.is_none() || !preserves_all_progress_blocks(state) {
        return None;
    }
    let (mut elements, mut stream_index) = (Vec::new(), 0);
    for block in state.blocks.iter().filter_map(CoreRunBlock::text) {
        let live = block.parts(locale, state.web_sources.as_ref(), true);
        let settled = block.parts(locale, state.web_sources.as_ref(), false);
        for index in 0..live.len().max(settled.len()) {
            let id = live.get(index).is_some_and(|part| !part.as_str().is_empty()).then(|| {
                stream_index += 1;
                stream_text_element_id(stream_index - 1)
            });
            if let Some(part) = settled.get(index).filter(|part| !part.as_str().is_empty()) {
                elements.push(StreamProgress { id, text: part.as_str().to_owned() });
            }
        }
    }
    Some(elements)
}

/// The App keys card elements by ID. Retain a matching streamed answer when the
/// process panels fold, instead of unmounting thousands of parsed nodes and
/// showing raw Markdown while the same document is parsed again.
fn matching_stream_answer_id(state: &CoreRunState, answer: &str, locale: Locale) -> Option<String> {
    let groups = stream_groups(state, locale);
    let texts = groups.iter().filter_map(Group::text).filter(|text| !text.is_empty());
    let matched = texts.enumerate().filter(|(_, text)| answer.starts_with(text)).last();
    matched.map(|(index, _)| stream_text_element_id(index))
}

pub(super) fn terminal_card_answer_elements(state: &CoreRunState, answer: &str, locale: Locale, compact: bool) -> Vec<Value> {
    if answer.is_empty() {
        return Vec::new();
    }
    if let Some(progress) = retained_stream_progress(state, locale).filter(|progress| !progress.is_empty()) {
        return progress.into_iter().map(|part| markdown_with_id(part.text, part.id)).collect();
    }
    // Native compact cards keep the entire answer, since the journal does not
    // contain it.
    let keep_full_text = !compact || state.native_run.is_some();
    let stopped = matches!(state.status, RunStatus::Error | RunStatus::Partial | RunStatus::Interrupted | RunStatus::RuntimeLimit | RunStatus::IdleTimeout);
    let id = if !compact || stopped { matching_stream_answer_id(state, answer, locale) } else { None };
    let element = markdown_with_id(if keep_full_text { answer.to_owned() } else { truncate(answer, CORE_CARD_ANSWER_MAX) }, id);
    vec![match state.status {
        RunStatus::Done => with(element, "name", RUN_FINAL_ANSWER_ELEMENT),
        RunStatus::Delivering | RunStatus::DeliveryError => with(element, "name", RUN_DELIVERY_ANSWER_ELEMENT),
        _ => element,
    }]
}

/// The text blocks that the process panel of a finished card shows, with their
/// index; the answer itself is above the panel. `None` for a text that is all
/// answer.
pub(super) struct ProcessTexts {
    all_in_body: bool,
    answer_blocks: HashSet<usize>,
    final_block: Option<usize>,
}

impl ProcessTexts {
    pub fn new(state: &CoreRunState, answer: &str, locale: Locale) -> Self {
        let all_in_body = preserves_all_progress_blocks(state);
        let answer_blocks = if all_in_body { HashSet::new() } else { answer_closing_blocks(state, answer, locale) };
        let final_block = if all_in_body || !answer_blocks.is_empty() { None } else { find_final_answer_block(state, answer, locale) };
        Self { all_in_body, answer_blocks, final_block }
    }

    pub fn visible(&self, state: &CoreRunState, index: usize, block: &TextBlock, answer: &str, locale: Locale) -> Option<String> {
        if self.all_in_body || self.answer_blocks.contains(&index) {
            return None;
        }
        let text = block.cleaned(locale, state.web_sources.as_ref(), false);
        // The streamed block can be only a prefix of resultText when the
        // terminal result arrives after the last card patch. Strip that overlap
        // from the final text block while preserving narration that preceded
        // it.
        let text = match (self.final_block == Some(index)).then(|| final_answer_overlap(&text, answer)) {
            Some(overlap) if overlap > 0 => trim(&text[..text.len() - overlap]),
            _ => &*text,
        };
        (!text.is_empty()).then(|| truncate(text, 400))
    }
}

/// The text blocks the answer ends with, whole. An engine may give every
/// sentence of the turn as its reply (Kimi joins the sentence before the tools
/// and the text after them), so the answer can be more than the closing block.
/// Read from the end, paragraph by paragraph, and stop at the first block the
/// answer does not end with: a sentence the answer does not contain stays in
/// the process. Empty when the closing block is not complete in the answer
/// (streamed in part); `find_final_answer_block` handles that case.
fn answer_closing_blocks(state: &CoreRunState, answer: &str, locale: Locale) -> HashSet<usize> {
    let (mut covered, mut rest) = (HashSet::new(), answer);
    for (index, block) in state.blocks.iter().enumerate().rev() {
        let Some(block) = block.text() else { continue };
        if rest.is_empty() {
            break;
        }
        let text = block.cleaned(locale, state.web_sources.as_ref(), false);
        if text.is_empty() {
            continue;
        }
        match rest.strip_suffix(&*text) {
            Some(before) if before.is_empty() || before.ends_with(is_space) => {
                covered.insert(index);
                rest = trim_end(before);
            }
            _ => break,
        }
    }
    covered
}

fn find_final_answer_block(state: &CoreRunState, answer: &str, locale: Locale) -> Option<usize> {
    state
        .blocks
        .iter()
        .rposition(|block| block.text().is_some_and(|block| final_answer_overlap(&block.cleaned(locale, state.web_sources.as_ref(), false), answer) > 0))
}

/// How many bytes at the end of `text` are the beginning of `answer`.
fn final_answer_overlap(text: &str, answer: &str) -> usize {
    if text.is_empty() || answer.is_empty() {
        return 0;
    }
    if answer.starts_with(text) {
        return text.len();
    }
    // Short incidental word matches are common in narration. Exact answers are
    // safe at any length; partial overlaps need enough signal: 24 UTF-16 units.
    let mut units = 0;
    let shortest = answer.char_indices().find_map(|(at, ch)| {
        units += ch.len_utf16();
        (units >= 24).then_some(at + ch.len_utf8())
    });
    let shortest = shortest.unwrap_or(answer.len());
    let longest = answer.len().min(text.len());
    let ends = (shortest..=longest).rev().filter(|end| answer.is_char_boundary(*end));
    ends.into_iter().find(|end| text.ends_with(&answer[..*end])).unwrap_or(0)
}
