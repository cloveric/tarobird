//! What a run has produced so far, and how engine events change it.
use std::cell::{OnceCell, RefCell};
use std::collections::HashSet;
use std::ops::Range;
use std::ptr;
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, Locale, ToolProgress, ToolResult, ToolUse};
use tb_js::string::{byte_at16, len16, tail16, trim};
use tb_js::{Value, obj};
use tb_media::codex_web_citations::{CodexWebSources, add_codex_web_sources};
use tb_media::message_normalizer::BridgeChatType;

use super::text::{CleanOptions, clean_card_text_with, truncate};
use super::tools::summarize_tool_input;
use crate::run_record::RunRecord;

const REASONING_MAX: usize = 1500;
pub(super) const TOOL_OUTPUT_MAX: usize = 1200;
const MAX_BLOCKS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    Running,
    Delivering,
    Done,
    Partial,
    Error,
    DeliveryError,
    Interrupted,
    IdleTimeout,
    RuntimeLimit,
}

impl RunStatus {
    pub const ALL: [Self; 9] = [
        Self::Running,
        Self::Delivering,
        Self::Done,
        Self::Partial,
        Self::Error,
        Self::DeliveryError,
        Self::Interrupted,
        Self::IdleTimeout,
        Self::RuntimeLimit,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Delivering => "delivering",
            Self::Done => "done",
            Self::Partial => "partial",
            Self::Error => "error",
            Self::DeliveryError => "delivery_error",
            Self::Interrupted => "interrupted",
            Self::IdleTimeout => "idle_timeout",
            Self::RuntimeLimit => "runtime_limit",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Footer {
    Thinking,
    Compacting,
    Checkpointing,
    ToolRunning,
    Streaming,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Done,
    Error,
}

#[derive(Clone, Debug)]
pub struct CoreToolEntry {
    pub(super) tool_use_id: Option<String>,
    pub(super) tool_name: String,
    pub(super) tool_input: Option<Value>,
    pub(super) status: ToolStatus,
    pub(super) output: Option<String>,
    /// The one-line summary, kept because every render shows it again.
    summary: OnceCell<String>,
}

impl CoreToolEntry {
    fn new(tool: &ToolUse) -> Self {
        Self {
            tool_use_id: tool.tool_use_id.clone().filter(|id| !id.is_empty()),
            tool_name: tool.tool_name.clone(),
            tool_input: tool.tool_input.clone(),
            status: ToolStatus::Running,
            output: None,
            summary: OnceCell::new(),
        }
    }

    pub fn tool_name(&self) -> &str {
        &self.tool_name
    }

    pub fn status(&self) -> ToolStatus {
        self.status
    }

    /// Ends the call when it is one of these and still runs.
    pub fn finish_if_among(&mut self, calls: &HashSet<String>) {
        if self.status == ToolStatus::Running && self.tool_use_id.as_ref().is_some_and(|id| calls.contains(id)) {
            self.status = ToolStatus::Done;
        }
    }

    pub(super) fn summary(&self) -> &str {
        self.summary.get_or_init(|| summarize_tool_input(&self.tool_name, self.tool_input.as_ref()))
    }
}

#[derive(Clone, Debug)]
struct Cleaned {
    locale: Locale,
    sources: Option<CodexWebSources>,
    text: Rc<str>,
}

/// Assistant text as the engine wrote it. The cleaned form is kept until the
/// content or the known sources change: a long turn shows its older blocks
/// again on every render.
#[derive(Clone, Debug)]
pub struct TextBlock {
    content: String,
    pub streaming: bool,
    /// Where accepted inputs split the cleaned text, in UTF-16 units.
    steer_breaks: Vec<usize>,
    live: RefCell<Option<Cleaned>>,
    settled: RefCell<Option<Cleaned>>,
}

impl TextBlock {
    pub fn new(content: impl Into<String>, streaming: bool) -> Self {
        Self { content: content.into(), streaming, steer_breaks: Vec::new(), live: RefCell::default(), settled: RefCell::default() }
    }

    pub fn content(&self) -> &str {
        &self.content
    }

    pub fn push(&mut self, text: &str) {
        self.content.push_str(text);
        *self.live.get_mut() = None;
        *self.settled.get_mut() = None;
    }

    /// `cleanCardText(block.content, locale, { streaming, sources })`
    pub fn cleaned(&self, locale: Locale, sources: Option<&CodexWebSources>, streaming: bool) -> Rc<str> {
        // Lists are replaced, never changed, so the same list has one address.
        let same = |known: Option<&CodexWebSources>| match (known, sources) {
            (None, None) => true,
            (Some(known), Some(sources)) => ptr::eq(known.entries(), sources.entries()),
            _ => false,
        };
        let slot = if streaming { &self.live } else { &self.settled };
        if let Some(known) = slot.borrow().as_ref().filter(|known| known.locale == locale && same(known.sources.as_ref())) {
            return known.text.clone();
        }
        let text: Rc<str> = clean_card_text_with(&self.content, locale, CleanOptions { sources, streaming, preserve_unresolved: false }).into();
        *slot.borrow_mut() = Some(Cleaned { locale, sources: sources.cloned(), text: text.clone() });
        text
    }

    /// The cleaned text in the parts between accepted inputs. Cleans the
    /// complete block before splitting: a directive or citation can span the
    /// arrival of a steer and must never become visible as two raw pieces.
    pub(super) fn parts(&self, locale: Locale, sources: Option<&CodexWebSources>, streaming: bool) -> Vec<TextPart> {
        let text = self.cleaned(locale, sources, streaming);
        let (mut parts, mut start) = (Vec::with_capacity(self.steer_breaks.len() + 1), 0);
        if !self.steer_breaks.is_empty() {
            let length = len16(&text);
            for end in self.steer_breaks.iter().take_while(|end| **end < length) {
                let end = byte_at16(&text, *end).max(start);
                parts.push(TextPart { text: text.clone(), range: start..end });
                start = end;
            }
        }
        parts.push(TextPart { range: start..text.len(), text });
        parts
    }
}

pub(super) struct TextPart {
    text: Rc<str>,
    range: Range<usize>,
}

impl TextPart {
    pub fn as_str(&self) -> &str {
        &self.text[self.range.clone()]
    }
}

#[derive(Clone, Debug)]
pub enum CoreRunBlock {
    Text(TextBlock),
    Tool(CoreToolEntry),
}

impl CoreRunBlock {
    pub fn text(&self) -> Option<&TextBlock> {
        match self {
            Self::Text(text) => Some(text),
            Self::Tool(_) => None,
        }
    }

    pub fn tool(&self) -> Option<&CoreToolEntry> {
        match self {
            Self::Tool(tool) => Some(tool),
            Self::Text(_) => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Reasoning {
    pub content: String,
    pub active: bool,
}

#[derive(Clone, Debug)]
pub struct CoreRunState {
    /// Exact source IDs from this run only; never share across conversations.
    pub web_sources: Option<CodexWebSources>,
    pub native_run: Option<RunRecord>,
    pub conversation_key: String,
    pub bridge_chat_type: Option<BridgeChatType>,
    pub group_discussion: bool,
    pub status: RunStatus,
    pub blocks: Vec<CoreRunBlock>,
    /// Locale used to measure the visible text around steers in this segment.
    pub steer_mark_locale: Option<Locale>,
    /// Number of visible stream elements removed by the bounded block window.
    pub evicted_stream_text_count: usize,
    pub reasoning: Reasoning,
    /// Latest TodoWrite/Codex plan (the `{ todos: [...] }` input); rendered as
    /// the plan panel.
    pub plan: Option<Value>,
    pub footer: Option<Footer>,
    pub result_text: String,
    /// First text/tool block eligible to replace a low-information terminal
    /// result.
    pub final_answer_block_start: usize,
    pub error_text: String,
    pub idle_timeout_minutes: Option<f64>,
    pub runtime_limit_minutes: Option<f64>,
    /// When set, this run is an autonomous `/goal` pursuit; rendered as a 🎯
    /// banner so the card visibly signals "goal mode engaged" (parity with the
    /// Codex thread-goal card). Claude/Antigravity `/goal` runs as a normal
    /// engine turn, so without this the card is indistinguishable from any
    /// other reply.
    pub goal_objective: Option<String>,
    /// A native goal turn ended; this does not assert that its condition was
    /// met.
    pub goal_turn_ended: bool,
}

pub fn initial_core_run_state(conversation_key: &str, bridge_chat_type: Option<BridgeChatType>, group_discussion: bool) -> CoreRunState {
    CoreRunState {
        web_sources: None,
        native_run: None,
        conversation_key: conversation_key.to_owned(),
        bridge_chat_type,
        group_discussion,
        status: RunStatus::Running,
        blocks: Vec::new(),
        steer_mark_locale: None,
        evicted_stream_text_count: 0,
        reasoning: Reasoning::default(),
        plan: None,
        footer: Some(Footer::Thinking),
        result_text: String::new(),
        final_answer_block_start: 0,
        error_text: String::new(),
        idle_timeout_minutes: None,
        runtime_limit_minutes: None,
        goal_objective: None,
        goal_turn_ended: false,
    }
}

/// Changes the state in place; the original returns a new one. `native_run` is
/// recorded separately, by `record_run_event`.
///
/// `delta` of `Thinking` and `ToolProgress` is false only where the engine
/// says `delta: false`, which begins a new paragraph; an engine that leaves it
/// out continues the text, so its adapter sets true.
pub fn apply_core_engine_event(state: &mut CoreRunState, event: &EngineStreamEvent) {
    match event {
        EngineStreamEvent::EngineRetry { .. } => {
            state.close_streaming_text();
            state.reasoning.active = false;
            state.footer = Some(Footer::Thinking);
        }
        EngineStreamEvent::Thinking(event) => {
            let mut content = std::mem::take(&mut state.reasoning.content);
            if !event.delta && !content.is_empty() {
                content.push_str("\n\n");
            }
            content.push_str(&event.text);
            state.reasoning = Reasoning { content: truncate(&content, REASONING_MAX), active: true };
            state.footer = Some(Footer::Thinking);
        }
        EngineStreamEvent::AssistantText(event) => {
            state.reasoning.active = false;
            state.footer = Some(Footer::Streaming);
            state.append_assistant_text(&event.text, event.delta);
        }
        EngineStreamEvent::PlanUpdate { todos, .. } => state.plan = Some(obj! { "todos": todos }),
        EngineStreamEvent::PermissionRequest(tool) => {
            if tool.tool_name == "AskUserQuestion" {
                // AskUserQuestion is surfaced as its own interactive choice
                // card and is already represented by the assistant tool_use
                // block (which resolves via tool_result). Skip the duplicate
                // permission_request block, which carries no toolUseId and
                // would otherwise spin "running" forever.
                state.reasoning.active = false;
            } else {
                state.start_tool(tool, true);
            }
        }
        EngineStreamEvent::ToolUse(tool) => {
            if tool.tool_name == "TodoWrite" {
                // The plan/checklist is meta-state shown as the dedicated plan
                // panel — not a block. Keeping it out of the block stream means
                // repeated plan updates never accumulate stale blocks and never
                // close (chop) the streaming answer text.
                state.plan = tool.tool_input.clone();
            } else {
                state.start_tool(tool, false);
            }
        }
        // A TodoWrite/plan is meta-state (state.plan), never a block, so its
        // result has nothing to complete. Ignore it outright — otherwise an
        // id-less plan result (some Codex payloads omit the id) would complete
        // the "most recent running tool" and wrongly mark an unrelated,
        // still-running tool as done.
        EngineStreamEvent::ToolResult(event) if event.tool_name.as_deref() == Some("TodoWrite") => {}
        EngineStreamEvent::ToolResult(event) => {
            state.apply_tool_result(event);
            state.web_sources = add_codex_web_sources(state.web_sources.as_ref(), event.sources.as_deref());
        }
        EngineStreamEvent::ToolProgress(event) => {
            if state.apply_tool_progress(event) {
                state.reasoning.active = false;
                state.footer = Some(Footer::ToolRunning);
            }
        }
        EngineStreamEvent::Result(event) => state.finalize_with_result(&event.text),
        EngineStreamEvent::ContextCompaction { status, checkpoint, .. } => {
            if status == "started" {
                state.footer = Some(if *checkpoint == Some(true) { Footer::Checkpointing } else { Footer::Compacting });
            } else if matches!(state.footer, Some(Footer::Compacting | Footer::Checkpointing)) {
                state.footer = Some(Footer::Thinking);
            }
        }
        // Scoped work is recorded separately and never alters the foreground
        // card. Background tasks and questions have cards of their own; the run
        // card used to ALSO echo a 650-char "后台任务" preview of a
        // notification, which truncated real content and read as a stray
        // section (removed on operator request).
        EngineStreamEvent::Scoped(_)
        | EngineStreamEvent::BackgroundTaskStarted { .. }
        | EngineStreamEvent::BackgroundTaskFinished { .. }
        | EngineStreamEvent::UserInputRequest { .. }
        | EngineStreamEvent::TaskNotification(_)
        | EngineStreamEvent::BackgroundReviewWait { .. }
        | EngineStreamEvent::NativeInputWait { .. }
        | EngineStreamEvent::SubagentActivity { .. }
        | EngineStreamEvent::Session { .. }
        | EngineStreamEvent::HistoryAnchor { .. } => {}
    }
}

impl CoreRunState {
    fn close_streaming_text(&mut self) {
        for block in &mut self.blocks {
            if let CoreRunBlock::Text(text) = block {
                text.streaming = false;
            }
        }
    }

    fn push_block(&mut self, block: CoreRunBlock) {
        self.blocks.push(block);
        let excess = self.blocks.len().saturating_sub(MAX_BLOCKS);
        if excess == 0 {
            return;
        }
        for block in self.blocks.drain(..excess) {
            if let (Some(locale), CoreRunBlock::Text(text)) = (self.steer_mark_locale, block) {
                let parts = text.parts(locale, self.web_sources.as_ref(), true);
                self.evicted_stream_text_count += parts.iter().filter(|part| !part.as_str().is_empty()).count();
            }
        }
    }

    fn append_assistant_text(&mut self, text: &str, delta: bool) {
        if text.is_empty() {
            return;
        }
        match self.blocks.last_mut() {
            Some(CoreRunBlock::Text(last)) if last.streaming => {
                // Token fragments (Codex app-server, Claude partials)
                // concatenate with no separator so the model's own
                // spacing/newlines survive. Complete messages (legacy Claude,
                // Codex process) are paragraphs of their own.
                if !delta {
                    last.push("\n\n");
                }
                last.push(text);
            }
            _ => self.push_block(CoreRunBlock::Text(TextBlock::new(text, true))),
        }
    }

    fn start_tool(&mut self, tool: &ToolUse, permission: bool) {
        self.reasoning.active = false;
        let id = tool.tool_use_id.as_ref().filter(|id| !id.is_empty());
        let mut known = false;
        if let Some(id) = id {
            for block in &mut self.blocks {
                let CoreRunBlock::Tool(entry) = block else { continue };
                if entry.tool_use_id.as_ref() != Some(id) {
                    continue;
                }
                // Native tools can request approval before or after their start
                // event. The approval has its own action card; it is not
                // another running tool. Exact IDs also preserve distinct
                // concurrent calls of the same name.
                known = true;
                if !permission {
                    entry.tool_name.clone_from(&tool.tool_name);
                    if tool.tool_input.is_some() {
                        entry.tool_input.clone_from(&tool.tool_input);
                    }
                    entry.summary = OnceCell::new();
                }
            }
        }
        if !known {
            self.close_streaming_text();
            self.push_block(CoreRunBlock::Tool(CoreToolEntry::new(tool)));
            self.footer = Some(Footer::ToolRunning);
        }
    }

    fn tool_with_id(&mut self, id: &str) -> Option<&mut CoreToolEntry> {
        self.blocks.iter_mut().find_map(|block| match block {
            CoreRunBlock::Tool(tool) if tool.tool_use_id.as_deref() == Some(id) => Some(tool),
            _ => None,
        })
    }

    fn apply_tool_result(&mut self, event: &ToolResult) {
        let target = match &event.tool_use_id {
            // An id was given but no block carries it — the originating
            // tool_use was not rendered as a block (e.g. a TodoWrite/plan
            // update). Do NOT fall back to the last running tool, or this
            // result would wrongly finish an unrelated tool.
            Some(id) => self.tool_with_id(id),
            // No id — attach to the most recent still-running tool.
            None => self.blocks.iter_mut().rev().find_map(|block| match block {
                CoreRunBlock::Tool(tool) if tool.status == ToolStatus::Running => Some(tool),
                _ => None,
            }),
        };
        if let Some(tool) = target {
            tool.status = if event.is_error == Some(true) { ToolStatus::Error } else { ToolStatus::Done };
            if event.output.is_some() {
                tool.output.clone_from(&event.output);
            }
        }
    }

    /// Whether a running tool took the text.
    fn apply_tool_progress(&mut self, event: &ToolProgress) -> bool {
        if event.text.is_empty() {
            return false;
        }
        let Some(tool) = self.tool_with_id(&event.tool_use_id).filter(|tool| tool.status == ToolStatus::Running) else { return false };
        let output = tool.output.get_or_insert_default();
        if !output.is_empty() {
            output.push_str(if event.delta { "\n" } else { "\n\n" });
        }
        output.push_str(&event.text);
        if output.len() > TOOL_OUTPUT_MAX && len16(output) > TOOL_OUTPUT_MAX {
            *output = format!("…\n{}", tail16(output, TOOL_OUTPUT_MAX - 2));
        }
        true
    }

    fn finalize_with_result(&mut self, text: &str) {
        self.close_streaming_text();
        let has_text = self.blocks.iter().filter_map(CoreRunBlock::text).any(|block| !trim(block.content()).is_empty());
        // Non-streaming engines (e.g. Codex process) emit only the final result
        // with no incremental assistant_text. Seed a text block so the answer
        // still shows.
        if !has_text && !trim(text).is_empty() {
            self.push_block(CoreRunBlock::Text(TextBlock::new(text, false)));
        }
        self.status = RunStatus::Done;
        self.reasoning.active = false;
        self.footer = None;
        self.result_text = text.to_owned();
    }
}

/// Separate rendered text at an accepted input while keeping the model's
/// original text intact for final answers, retries, and citation cleanup.
pub fn mark_stream_text_boundary(state: &mut CoreRunState, locale: Locale) {
    state.steer_mark_locale = Some(locale);
    let Some(CoreRunBlock::Text(last)) = state.blocks.last_mut() else { return };
    if !last.streaming {
        return;
    }
    let offset = len16(&last.cleaned(locale, state.web_sources.as_ref(), true));
    if offset > last.steer_breaks.last().copied().unwrap_or(0) {
        last.steer_breaks.push(offset);
    }
}
