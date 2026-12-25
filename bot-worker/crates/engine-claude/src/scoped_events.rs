//! `src/codex/claude-scoped-events.ts`
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use indexmap::IndexSet;
use tb_engine_api::{EngineStreamEvent, EventSink, Origin, ResultEvent, RunScope, ScopeKind, Scoped, ScopedEvent, TextEvent, ToolResult, ToolUse, same_sink};
use tb_js::json::ValueExt;
use tb_js::string::{head16, len16};
use tb_js::{Promise, Value, hash};

use crate::text::{claude_tool_evidence, flatten_claude_tool_result_content, is_explicit_background_tool_input};
use crate::visible_text::{PartialText, sanitize};

const MAX_SCOPES: usize = 128;
const MAX_DEPTH: usize = 8;
const MAX_PARTIAL: usize = 65536;

#[derive(Clone)]
pub struct ClaudeScopeOwner {
    pub emit: EventSink,
    pub turn_id: Option<u64>,
    pub origin: Origin,
    pub input_owner_key: Option<String>,
}

/// `a === b` for two handlers that may be missing.
pub fn same_sinks(a: Option<&EventSink>, b: Option<&EventSink>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => same_sink(a, b),
        _ => false,
    }
}

struct Partial {
    thinking: bool,
    text: PartialText,
    units: usize,
}

#[derive(Default)]
struct Stream {
    message_id: Option<String>,
    block_index: Option<i64>,
    blocks: BTreeMap<i64, Partial>,
    seen_frames: IndexSet<String>,
}

pub struct ClaudeScope {
    pub scope: RunScope,
    root_scope: Option<RunScope>,
    pub owner: ClaudeScopeOwner,
    task_id: RefCell<Option<String>>,
    background: Cell<bool>,
    launched_detached: Cell<bool>,
    closed: Cell<bool>,
    tools: RefCell<IndexSet<String>>,
    stream: RefCell<Stream>,
    deliveries: Deliveries,
}

impl ClaudeScope {
    pub fn closed(&self) -> bool {
        self.closed.get()
    }
}

/// Events whose receiver has not finished yet.
#[derive(Clone, Default)]
struct Deliveries(Rc<RefCell<BTreeMap<u64, Promise<()>>>>);

impl Deliveries {
    fn all(&self) -> Vec<Promise<()>> {
        self.0.borrow().values().cloned().collect()
    }
}

fn all(deliveries: Vec<Promise<()>>) -> Promise<()> {
    if deliveries.iter().all(Promise::is_settled) {
        return Promise::resolved(());
    }
    Promise::start(async move {
        for delivery in deliveries {
            let _ = delivery.await;
        }
        Ok(())
    })
}

pub type ScopeRef = Rc<ClaudeScope>;

#[derive(Default)]
struct Registry {
    scopes: Vec<ScopeRef>,
    delegates: HashMap<String, Vec<ScopeRef>>,
    retired_call_ids: IndexSet<String>,
    child_tool_ids: IndexSet<String>,
    delivery_sequence: u64,
}

/// Ownership is registered at tool start. Native child IDs never select a new
/// turn's callback, session, permission handler or tool executor.
#[derive(Default)]
pub struct ClaudeScopedEvents {
    registry: RefCell<Registry>,
    in_flight: Deliveries,
}

#[derive(Default)]
struct Create<'a> {
    label: Option<&'a str>,
    parent: Option<&'a ScopeRef>,
    call_id: Option<&'a str>,
    background: bool,
    task_id: Option<&'a str>,
}

fn trim_set(set: &mut IndexSet<String>, limit: usize) {
    while set.len() > limit {
        set.shift_remove_index(0);
    }
}

fn scope_status(status: &str) -> ScopedEvent {
    ScopedEvent::ScopeStatus { status: status.to_owned(), text: None }
}

fn same_scope(a: &ScopeRef, b: &ScopeRef) -> bool {
    Rc::ptr_eq(a, b)
}

impl ClaudeScopedEvents {
    pub fn new() -> Self {
        Self::default()
    }

    fn create(&self, owner: ClaudeScopeOwner, kind: ScopeKind, input: Create<'_>) -> Option<ScopeRef> {
        let state = {
            let mut registry = self.registry.borrow_mut();
            if owner.origin != Origin::Bound || registry.scopes.len() >= MAX_SCOPES {
                return None;
            }
            let mut depth = 0;
            let mut id = input.parent.and_then(|parent| parent.scope.parent_id.as_deref());
            while let Some(current) = id {
                depth += 1;
                if depth > MAX_DEPTH {
                    break;
                }
                id = registry.scopes.iter().find(|scope| scope.scope.id == current).and_then(|scope| scope.scope.parent_id.as_deref());
            }
            if depth >= MAX_DEPTH {
                return None;
            }
            let text = |value: Option<&str>| value.filter(|value| !value.is_empty()).map(|value| head16(value, 512).to_owned());
            let parent = input.parent;
            let state = Rc::new(ClaudeScope {
                scope: RunScope {
                    id: hash::uuid(),
                    kind,
                    parent_id: parent.map(|parent| parent.scope.id.clone()),
                    parent_call_id: text(input.call_id),
                    label: text(input.label),
                },
                root_scope: parent.filter(|_| !input.background).map(|parent| parent.root_scope.as_ref().unwrap_or(&parent.scope).clone()),
                owner,
                task_id: RefCell::new(input.task_id.map(str::to_owned)),
                background: Cell::new(input.background || parent.is_some_and(|parent| parent.background.get())),
                launched_detached: Cell::new(input.background),
                closed: Cell::new(false),
                tools: RefCell::default(),
                stream: RefCell::default(),
                deliveries: Deliveries::default(),
            });
            registry.scopes.push(state.clone());
            state
        };
        self.emit(&state, scope_status("running"));
        Some(state)
    }

    pub fn register_delegate(&self, call_id: &str, name: &str, input: Option<&Value>, owner: &ClaudeScopeOwner, parent: Option<&ScopeRef>) -> Option<ScopeRef> {
        if !matches!(name, "Agent" | "Task") || call_id.is_empty() || len16(call_id) > 512 || parent.is_some_and(|parent| parent.closed()) {
            return None;
        }
        let parent_id = parent.map(|parent| parent.scope.id.as_str());
        {
            let registry = self.registry.borrow();
            if registry.retired_call_ids.contains(call_id) {
                return None;
            }
            let candidates = registry.delegates.get(call_id);
            let existing = candidates.into_iter().flatten().find(|scope| {
                same_sink(&scope.owner.emit, &owner.emit) && scope.owner.turn_id == owner.turn_id && scope.scope.parent_id.as_deref() == parent_id
            });
            if let Some(existing) = existing {
                return Some(existing.clone());
            }
        }
        let label = input.and_then(|input| input.str_prop("description")).unwrap_or(name);
        let background = is_explicit_background_tool_input(input);
        let state =
            self.create(owner.clone(), ScopeKind::Subagent, Create { label: Some(label), parent, call_id: Some(call_id), background, task_id: None })?;
        self.registry.borrow_mut().delegates.entry(call_id.to_owned()).or_default().push(state.clone());
        Some(state)
    }

    pub fn find_delegate(&self, call_id: &str) -> Option<ScopeRef> {
        let registry = self.registry.borrow();
        let mut candidates = registry.delegates.get(call_id)?.iter().filter(|scope| !scope.closed());
        // Duplicate native IDs in different contexts are ambiguous, not permission
        // to pick the newest task. Native protocol has no other parent identity.
        let only = candidates.next()?;
        candidates.next().is_none().then(|| only.clone())
    }

    pub fn has_child_tool(&self, call_id: &str) -> bool {
        self.registry.borrow().child_tool_ids.contains(call_id)
    }

    /// Includes final card persistence after its scope has already closed.
    pub fn has_pending_deliveries(&self) -> bool {
        !self.in_flight.0.borrow().is_empty()
    }

    pub fn tool_scopes(&self, call_id: &str) -> Vec<ScopeRef> {
        let holds = |scope: &&ScopeRef| !scope.closed() && scope.scope.kind == ScopeKind::Subagent && scope.tools.borrow().contains(call_id);
        self.registry.borrow().scopes.iter().filter(holds).cloned().collect()
    }

    pub fn start_review(&self, owner: ClaudeScopeOwner, task_id: Option<&str>, label: Option<&str>) -> Option<ScopeRef> {
        self.create(owner, ScopeKind::Background, Create { label, background: true, task_id, ..Create::default() })
    }

    pub fn bind_task(&self, call_id: Option<&str>, task_id: &str) {
        let Some(state) = call_id.filter(|id| !id.is_empty()).and_then(|id| self.find_delegate(id)) else { return };
        *state.task_id.borrow_mut() = Some(task_id.to_owned());
        state.background.set(true);
        state.launched_detached.set(true);
    }

    pub fn emit(&self, state: &ScopeRef, event: ScopedEvent) {
        if state.closed() {
            return;
        }
        match &event {
            ScopedEvent::ToolUse(ToolUse { tool_use_id: Some(id), .. }) if !id.is_empty() => {
                if state.tools.borrow().len() < 1024 {
                    state.tools.borrow_mut().insert(id.clone());
                }
                if state.scope.kind == ScopeKind::Subagent {
                    let known = &mut self.registry.borrow_mut().child_tool_ids;
                    known.insert(id.clone());
                    trim_set(known, 4096);
                }
            }
            ScopedEvent::ToolResult(ToolResult { tool_use_id: Some(id), .. }) => {
                state.tools.borrow_mut().shift_remove(id);
            }
            _ => {}
        }
        let wrapper = Scoped {
            scope: state.scope.clone(),
            root_scope: state.root_scope.clone(),
            origin: state.owner.origin,
            event,
            task_id: state.task_id.borrow().clone().filter(|id| !id.is_empty()),
            detached: state.background.get(),
            conversation_work: false,
        };
        // Preserve ordering across asynchronous card creation and the final receipt.
        let delivery = (state.owner.emit)(EngineStreamEvent::Scoped(Box::new(wrapper)));
        if delivery.is_settled() {
            return;
        }
        let id = {
            let mut registry = self.registry.borrow_mut();
            registry.delivery_sequence += 1;
            registry.delivery_sequence
        };
        let lists = [self.in_flight.clone(), state.deliveries.clone()];
        for list in &lists {
            list.0.borrow_mut().insert(id, delivery.clone());
        }
        tb_js::spawn(async move {
            let _ = delivery.await;
            for list in lists {
                list.0.borrow_mut().remove(&id);
            }
        });
    }

    /// `result` replaces the frame's own result text.
    pub fn accept(&self, state: &ScopeRef, frame: &Value, result: Option<&str>) {
        if state.closed() {
            return;
        }
        if let Some(uuid) = frame.str_prop("uuid").filter(|uuid| !uuid.is_empty()) {
            let seen = &mut state.stream.borrow_mut().seen_frames;
            if !seen.insert(uuid.to_owned()) {
                return;
            }
            trim_set(seen, 256);
        }
        match frame.str_prop("type") {
            Some("stream_event") => {
                if let Some((thinking, text, delta)) = frame.prop("event").and_then(|event| read_stream_event(state, event)) {
                    self.emit(state, text_event(thinking, text, delta));
                }
            }
            Some("assistant") => self.accept_assistant(state, frame),
            Some("user") => {
                let results: Vec<&Value> = content(frame).into_iter().filter(|item| item.str_prop("type") == Some("tool_result")).collect();
                for item in &results {
                    let evidence = if results.len() == 1 { claude_tool_evidence(frame.prop("tool_use_result")) } else { Default::default() };
                    let call_id = item.str_prop("tool_use_id");
                    let event = ToolResult {
                        tool_use_id: call_id.map(str::to_owned),
                        output: flatten_claude_tool_result_content(item.prop("content")),
                        is_error: Some(item.bool_prop("is_error") == Some(true)),
                        ..ToolResult::default()
                    };
                    self.emit(state, ScopedEvent::ToolResult(evidence.apply(event)));
                    if let Some(call_id) = call_id {
                        let status = if item.prop("is_error").is_some_and(ValueExt::truthy) { "error" } else { "done" };
                        self.finish_delegate(call_id, state.owner.turn_id, status, Some(state));
                    }
                }
            }
            Some("result") => {
                if let Some(text) = result.or_else(|| frame.str_prop("result")) {
                    self.emit(state, ScopedEvent::Result(ResultEvent { text: sanitize(text), ..ResultEvent::default() }));
                }
                self.finish(state, if frame.prop("is_error").is_some_and(ValueExt::truthy) { "error" } else { "done" });
            }
            _ => {}
        }
    }

    fn accept_assistant(&self, state: &ScopeRef, frame: &Value) {
        let content = content(frame);
        let (matches_stream, singleton_index) = {
            let stream = state.stream.borrow();
            let id = frame.prop("message").and_then(|message| message.str_prop("id")).filter(|id| !id.is_empty());
            let matches = match (stream.message_id.as_deref().filter(|id| !id.is_empty()), id) {
                (Some(streamed), Some(id)) => streamed == id,
                _ => true,
            };
            // Claude emits individual completed blocks as singleton assistant frames.
            // Their array position is zero even when the stream index is higher.
            (matches, stream.block_index.filter(|_| content.len() == 1))
        };
        for (index, item) in content.iter().enumerate() {
            match item.str_prop("type") {
                Some(kind @ ("text" | "thinking")) => {
                    let Some(raw) = item.str_prop(kind) else { continue };
                    let thinking = kind == "thinking";
                    let complete = sanitize(raw);
                    let continued = {
                        let stream = state.stream.borrow();
                        let streamed = stream.blocks.get(&singleton_index.unwrap_or(index as i64)).filter(|part| matches_stream && part.thinking == thinking);
                        streamed.map(|part| part.text.visible()).filter(|shown| !shown.is_empty() && complete.starts_with(shown)).map(str::len)
                    };
                    let text = &complete[continued.unwrap_or(0)..];
                    if !text.is_empty() {
                        self.emit(state, text_event(thinking, text.to_owned(), continued.is_some()));
                    }
                }
                Some("tool_use") => {
                    let Some(name) = item.str_prop("name") else { continue };
                    let (id, input) = (item.str_prop("id"), item.prop("input"));
                    if let Some(id) = id {
                        self.register_delegate(id, name, input, &state.owner, Some(state));
                    }
                    let event = ToolUse { tool_name: name.to_owned(), tool_input: input.cloned(), tool_use_id: id.map(str::to_owned), session_id: None };
                    self.emit(state, ScopedEvent::ToolUse(event));
                }
                _ => {}
            }
        }
        if matches_stream {
            let blocks = &mut state.stream.borrow_mut().blocks;
            match singleton_index {
                None => blocks.clear(),
                Some(index) => {
                    blocks.remove(&index);
                }
            }
        }
    }

    pub fn finish_delegate(&self, call_id: &str, turn_id: Option<u64>, status: &str, parent: Option<&ScopeRef>) {
        let parent = parent.map(|parent| parent.scope.id.as_str());
        let candidates = self.registry.borrow().delegates.get(call_id).cloned().unwrap_or_default();
        for scope in candidates {
            if !scope.launched_detached.get() && scope.owner.turn_id == turn_id && scope.scope.parent_id.as_deref() == parent {
                self.finish(&scope, status);
            }
        }
    }

    fn finish_where(&self, status: &str, test: impl Fn(&ClaudeScope) -> bool) {
        let scopes: Vec<ScopeRef> = self.registry.borrow().scopes.clone();
        for scope in scopes {
            if test(&scope) {
                self.finish(&scope, status);
            }
        }
    }

    /// `status` is `done`, `error` or `unknown`.
    pub fn finish_task(&self, task_id: &str, status: &str) {
        self.finish_where(status, |scope| scope.scope.kind == ScopeKind::Subagent && scope.task_id.borrow().as_deref() == Some(task_id));
    }

    /// `status` is `done`, `error` or `stopped`.
    pub fn finish_turn(&self, turn_id: u64, status: &str) {
        self.finish_where(status, |scope| !scope.background.get() && scope.owner.turn_id == Some(turn_id));
    }

    /// `status` is `done`, `error`, `stopped` or `unknown`.
    pub fn finish(&self, state: &ScopeRef, status: &str) -> Promise<()> {
        if state.closed() {
            return all(state.deliveries.all());
        }
        self.emit(state, scope_status(status));
        state.closed.set(true);
        {
            let mut stream = state.stream.borrow_mut();
            stream.blocks.clear();
            stream.seen_frames.clear();
        }
        state.tools.borrow_mut().clear();
        let root = |scope: &ClaudeScope| scope.root_scope.as_ref().map_or_else(|| scope.scope.id.clone(), |root| root.id.clone());
        let descendants: Vec<ScopeRef> = {
            let mut registry = self.registry.borrow_mut();
            registry.scopes.retain(|scope| !same_scope(scope, state));
            if let Some(call_id) = &state.scope.parent_call_id {
                registry.retired_call_ids.insert(call_id.clone());
                trim_set(&mut registry.retired_call_ids, 4096);
                if let Some(set) = registry.delegates.get_mut(call_id) {
                    set.retain(|scope| !same_scope(scope, state));
                    if set.is_empty() {
                        registry.delegates.remove(call_id);
                    }
                }
            }
            let own = root(state);
            registry.scopes.iter().filter(|scope| scope.scope.parent_id.as_ref() == Some(&state.scope.id) && root(scope) == own).cloned().collect()
        };
        let mut waits = state.deliveries.all();
        waits.extend(descendants.iter().map(|child| self.finish(child, if status == "stopped" { "stopped" } else { "unknown" })));
        all(waits)
    }

    pub fn close(&self) -> Promise<()> {
        self.finish_where("stopped", |_| true);
        all(self.in_flight.all())
    }
}

fn text_event(thinking: bool, text: String, delta: bool) -> ScopedEvent {
    let event = TextEvent { text, delta, session_id: None };
    if thinking { ScopedEvent::Thinking(event) } else { ScopedEvent::AssistantText(event) }
}

fn content(frame: &Value) -> Vec<&Value> {
    let items = frame.prop("message").and_then(|message| message.arr_prop("content"));
    items.into_iter().flatten().filter(|item| item.is_object() || item.is_array()).collect()
}

/// `(thinking, new visible text, whether it continues shown text)`
fn read_stream_event(state: &ClaudeScope, event: &Value) -> Option<(bool, String, bool)> {
    let mut stream = state.stream.borrow_mut();
    let kind = event.str_prop("type");
    if kind == Some("message_start") {
        stream.message_id = event.prop("message").and_then(|message| message.str_prop("id")).map(str::to_owned);
        stream.block_index = None;
        stream.blocks.clear();
        return None;
    }
    let index = event.i64_prop("index").filter(|index| *index >= 0)?;
    let starts = kind == Some("content_block_start");
    if starts {
        stream.block_index = Some(index);
    }
    let part = if starts { event.prop("content_block") } else { event.prop("delta") };
    let thinking = match (starts, part.and_then(|part| part.str_prop("type"))) {
        (true, Some("text")) | (false, Some("text_delta")) => false,
        (true, Some("thinking")) | (false, Some("thinking_delta")) => true,
        _ => return None,
    };
    let text = part.and_then(|part| part.str_prop(if thinking { "thinking" } else { "text" }));
    let text = if starts {
        if stream.blocks.len() >= 64 && !stream.blocks.contains_key(&index) {
            return None;
        }
        stream.blocks.insert(index, Partial { thinking, text: PartialText::default(), units: 0 });
        text.unwrap_or_default()
    } else if kind == Some("content_block_delta") {
        stream.blocks.get(&index).filter(|part| part.thinking == thinking)?;
        text?
    } else {
        return None;
    };
    let used: usize = stream.blocks.values().map(|part| part.units).sum();
    let text = head16(text, MAX_PARTIAL.saturating_sub(used));
    let part = stream.blocks.get_mut(&index)?;
    part.units += len16(text);
    let continued = !part.text.visible().is_empty();
    let added = part.text.push(text)?;
    (!added.is_empty()).then_some((thinking, added, continued))
}
