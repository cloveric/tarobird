//! Child sessions: sub-agents with their own events, results and lifetime.
use std::cell::RefCell;
use std::rc::Rc;

use indexmap::IndexSet;
use tb_engine_api::{EngineStreamEvent, EventSink, Origin, RunScope, ScopeKind, Scoped, ScopedEvent, TextEvent, ToolUse, same_sink};
use tb_engine_kit::task_input::task_event_input;
use tb_js::json::ValueExt;
use tb_js::string::{head16, tail16};
use tb_js::time::now_ms;
use tb_js::{Promise, Value};

use super::parse::{extract_tool_result_payload, format_child_tool_progress, map_child_terminal_status, text_chunk};
use super::types::{ChildSessionMeta, PendingSubagentTool, Subagent, SubagentState, SubagentStatus, Tail, ToolState, Turn, Worker};
use super::{MAX_FINISHED_TOOLS_PER_SUBAGENT, MAX_PENDING_SUBAGENT_TOOLS, MAX_SUBAGENTS_PER_WORKER, OpenCodeAcpAdapter};
use crate::js_values::{non_empty_string, one_line};

/// What is known about a child session when it shows up.
#[derive(Default)]
pub struct EnsureSubagent {
    pub parent_tool_call_id: Option<String>,
    pub parent_session_id: Option<String>,
    pub label: Option<String>,
    pub background: bool,
    pub turn: Option<Rc<Turn>>,
    pub owner: Option<EventSink>,
    pub reopen: bool,
}

/// Forgets the oldest entry once there are more than `max`.
pub fn add_bounded(set: &mut IndexSet<String>, id: &str, max: usize) {
    set.insert(id.to_owned());
    if set.len() > max {
        set.shift_remove_index(0);
    }
}

fn all_settled(work: Vec<Promise<()>>) -> Promise<()> {
    Promise::start(async move {
        for promise in work {
            let _ = promise.await;
        }
        Ok(())
    })
}

fn status_event(status: SubagentStatus) -> ScopedEvent {
    ScopedEvent::ScopeStatus { status: status.as_str().to_owned(), text: None }
}

impl Worker {
    pub fn mark_parent_progressed_for_subagents(&self, turn: &Rc<Turn>, message_id: &str) {
        if self.tells_child_status() {
            return;
        }
        for sub in self.subagents.borrow().values() {
            let mut state = sub.state.borrow_mut();
            if state.belongs_to(turn)
                && state.background
                && state.running()
                && state.had_tool_call
                && state.emitted_assistant_text
                && state.tools.is_empty()
                && state.launch_parent_message_id.as_deref() != Some(message_id)
            {
                state.parent_progressed_after_answer = true;
            }
        }
    }

    pub fn emit_subagent_event(&self, sub: &Subagent, event: ScopedEvent) -> Promise<()> {
        let turn = self.active_turn();
        let of_turn = turn.as_ref().and_then(|turn| turn.on_engine_event.clone());
        let owner = sub.state.borrow().owner.clone();
        let Some(handler) = owner.or_else(|| of_turn.clone()).or_else(|| self.last_turn_handler.borrow().clone()) else {
            return Promise::resolved(());
        };
        let same = of_turn.is_some_and(|own| same_sink(&own, &handler));
        let mut state = sub.state.borrow_mut();
        let detached = state.detached || state.background || !same;
        state.detached = detached;
        let wrapped = EngineStreamEvent::Scoped(Box::new(Scoped {
            scope: state.scope.clone(),
            root_scope: sub.root_scope.clone(),
            origin: Origin::Bound,
            event,
            task_id: Some(sub.task_id.clone()),
            detached,
            conversation_work: false,
        }));
        drop(state);
        match turn.filter(|_| same) {
            // In the order of the parent's own events.
            Some(turn) => {
                let delivered = turn.events.deliver(handler, wrapped);
                let done = delivered.clone();
                sub.events.then(async move {
                    let _ = done.await;
                });
                delivered
            }
            None => sub.events.deliver(handler, wrapped),
        }
    }

    fn match_pending_subagent_tool(&self, explicit_parent_tool_id: Option<&str>, label_hint: Option<&str>) -> Option<PendingSubagentTool> {
        let pending = self.pending_subagent_tools.borrow();
        if let Some(direct) = explicit_parent_tool_id.and_then(|id| pending.get(id)) {
            return Some(direct.clone());
        }
        let linked = self.subagent_by_parent_tool_id.borrow();
        let unlinked: Vec<_> = pending.values().filter(|tool| !linked.contains_key(&tool.tool_call_id)).collect();
        if let Some(hint) = label_hint {
            let mut by_label = unlinked.iter().filter(|tool| tool.label.as_deref() == Some(hint));
            if let (Some(only), None) = (by_label.next(), by_label.next()) {
                return Some((*only).clone());
            }
        }
        match unlinked[..] {
            [only] => Some(only.clone()),
            _ => None,
        }
    }

    pub fn add_pending_subagent_tool(&self, tool: PendingSubagentTool) {
        let mut pending = self.pending_subagent_tools.borrow_mut();
        pending.insert(tool.tool_call_id.clone(), tool);
        if pending.len() > MAX_PENDING_SUBAGENT_TOOLS {
            pending.shift_remove_index(0);
        }
    }

    pub fn remove_pending_subagent_tool(&self, id: &str) -> Option<PendingSubagentTool> {
        self.pending_subagent_tools.borrow_mut().shift_remove(id)
    }

    /// Finds the child session's record, makes one, or opens an ended one
    /// again where that is allowed.
    pub fn ensure_subagent(self: &Rc<Self>, child_session_id: &str, known: EnsureSubagent) -> Rc<Subagent> {
        let now = now_ms();
        let filled = |text: Option<String>| text.filter(|text| !text.is_empty());
        let hint = filled(known.label.clone());
        let pending = self.match_pending_subagent_tool(filled(known.parent_tool_call_id.clone()).as_deref(), hint.as_deref());
        let parent_tool_call_id = known.parent_tool_call_id.clone().or_else(|| Some(pending.as_ref()?.tool_call_id.clone()));
        let label = hint.or_else(|| filled(pending.as_ref()?.label.clone()));
        let background = known.background || pending.as_ref().is_some_and(|pending| pending.background);
        let turn = known.turn.clone().or_else(|| pending.as_ref()?.turn.clone());
        let owner = known.owner.clone().or_else(|| turn.as_ref()?.on_engine_event.clone()).or_else(|| self.last_turn_handler.borrow().clone());

        if let Some(pending) = &pending
            && parent_tool_call_id.as_ref() == Some(&pending.tool_call_id)
        {
            self.remove_pending_subagent_tool(&pending.tool_call_id);
        }

        let parent_session = filled(known.parent_session_id.clone()).filter(|id| !self.is_session(id));
        let parent = parent_session.and_then(|id| self.subagent(&id));
        let parent_background = parent.as_ref().is_some_and(|parent| parent.state.borrow().background);
        let parent_scope_id = parent.as_ref().map(|parent| parent.state.borrow().scope.id.clone());
        let launch_parent_message_id = turn.as_ref().and_then(|turn| turn.last_parent_message_id.borrow().clone());
        let no_live_turn = self.active_turn().is_none();
        // An empty id is no link.
        let link = filled(parent_tool_call_id.clone());
        let call_id = |id: &str| head16(id, 512).to_owned();

        let Some(sub) = self.subagent(child_session_id) else {
            let task_id = format!("oc_sub_{}", head16(&tb_js::hash::uuid().replace('-', ""), 20));
            let shown = head16(label.as_deref().unwrap_or("Subagent"), 500).to_owned();
            let is_background = background || parent_background;
            let scope = RunScope {
                id: task_id.clone(),
                kind: ScopeKind::Subagent,
                parent_id: parent_scope_id,
                parent_call_id: link.as_deref().map(call_id),
                label: Some(head16(&shown, 512).to_owned()),
            };
            let root_scope = parent.as_ref().map(|parent| parent.root_scope.clone().unwrap_or_else(|| parent.state.borrow().scope.clone()));
            let sub = Rc::new(Subagent {
                child_session_id: child_session_id.to_owned(),
                task_id: task_id.clone(),
                root_scope,
                parent_subagent_id: parent.as_ref().map(|parent| parent.child_session_id.clone()),
                events: Tail::default(),
                state: RefCell::new(SubagentState {
                    scope,
                    parent_tool_call_id: link.clone(),
                    turn,
                    owner_bound: owner.is_some(),
                    source_input_id: task_event_input(owner.as_ref()),
                    owner,
                    label: shown,
                    has_explicit_label: label.is_some(),
                    background: is_background,
                    detached: is_background || no_live_turn,
                    status: SubagentStatus::Running,
                    closed: false,
                    user_stopped: false,
                    stopped_launches: None,
                    stopped_without_parent: false,
                    pending_resume_ids: IndexSet::new(),
                    stopping: false,
                    activation: 1,
                    started_at: now,
                    updated_at: now,
                    finished_at: None,
                    last_child_update_at: now,
                    had_tool_call: false,
                    emitted_assistant_text: false,
                    launch_parent_message_id,
                    parent_progressed_after_answer: false,
                    assistant_progress: String::new(),
                    progress: None,
                    tools: Default::default(),
                    finished_tools: IndexSet::new(),
                }),
            });
            self.subagents.borrow_mut().insert(child_session_id.to_owned(), sub.clone());
            self.subagent_by_task_id.borrow_mut().insert(task_id, sub.clone());
            if let Some(link) = link {
                self.subagent_by_parent_tool_id.borrow_mut().insert(link, sub.clone());
            }
            self.prune_subagents();
            self.emit_subagent_event(&sub, status_event(SubagentStatus::Running));
            return sub;
        };

        if sub.state.borrow().closed {
            // A delayed launch acknowledgement cannot undo /stop. A new parent
            // invocation may deliberately resume the same native child session.
            let late = {
                let state = sub.state.borrow();
                let same_call = filled(known.parent_tool_call_id.clone()).is_none() || known.parent_tool_call_id == state.parent_tool_call_id;
                !known.reopen || (state.user_stopped && same_call)
            };
            if late {
                return sub;
            }
            let mut state = sub.state.borrow_mut();
            state.activation += 1;
            let next_label = head16(label.as_deref().unwrap_or(&state.label), 500).to_owned();
            let is_background = background || state.background || parent_background;
            let next_parent_call_id = parent_tool_call_id.or_else(|| state.parent_tool_call_id.clone()).filter(|id| !id.is_empty());
            let previous = state.parent_tool_call_id.clone();
            *state = SubagentState {
                scope: RunScope {
                    id: head16(&format!("{}_r{}", sub.task_id, state.activation), 128).to_owned(),
                    kind: ScopeKind::Subagent,
                    parent_id: parent_scope_id.or_else(|| state.scope.parent_id.clone()),
                    parent_call_id: next_parent_call_id.as_deref().map(call_id),
                    label: Some(head16(&next_label, 512).to_owned()),
                },
                parent_tool_call_id: next_parent_call_id.clone().or_else(|| previous.clone()),
                turn: turn.or_else(|| state.turn.clone()),
                owner_bound: state.owner_bound || owner.is_some(),
                source_input_id: if owner.is_some() { task_event_input(owner.as_ref()) } else { state.source_input_id.clone() },
                owner: owner.or_else(|| state.owner.clone()),
                has_explicit_label: state.has_explicit_label || label.is_some(),
                label: next_label,
                background: is_background,
                detached: is_background || no_live_turn,
                status: SubagentStatus::Running,
                closed: false,
                user_stopped: false,
                stopped_launches: state.stopped_launches.take(),
                stopped_without_parent: state.stopped_without_parent,
                pending_resume_ids: std::mem::take(&mut state.pending_resume_ids),
                stopping: false,
                activation: state.activation,
                started_at: state.started_at,
                updated_at: now,
                finished_at: None,
                last_child_update_at: now,
                had_tool_call: false,
                emitted_assistant_text: false,
                launch_parent_message_id,
                parent_progressed_after_answer: false,
                assistant_progress: String::new(),
                progress: None,
                tools: Default::default(),
                finished_tools: IndexSet::new(),
            };
            drop(state);
            if let Some(next) = next_parent_call_id {
                if let Some(previous) = previous {
                    self.unlink_parent_tool(&previous, &sub);
                }
                self.subagent_by_parent_tool_id.borrow_mut().insert(next, sub.clone());
            }
            self.emit_subagent_event(&sub, status_event(SubagentStatus::Running));
            return sub;
        }

        let mut state = sub.state.borrow_mut();
        state.updated_at = now;
        if let Some(label) = label.filter(|_| !state.has_explicit_label || state.label == "Subagent") {
            state.rename(&label);
        }
        if let Some(link) = link.filter(|_| state.parent_tool_call_id.is_none()) {
            state.scope.parent_call_id = Some(call_id(&link));
            state.parent_tool_call_id = Some(link.clone());
            self.subagent_by_parent_tool_id.borrow_mut().insert(link, sub.clone());
        }
        if background && !state.background {
            state.background = true;
            state.detached = true;
        }
        if state.turn.is_none() {
            state.turn = turn;
        }
        if state.owner.is_none()
            && let Some(owner) = owner
        {
            state.source_input_id = task_event_input(Some(&owner));
            state.owner = Some(owner);
            state.owner_bound = true;
        }
        drop(state);
        sub
    }

    fn unlink_parent_tool(&self, tool_call_id: &str, sub: &Rc<Subagent>) {
        let mut linked = self.subagent_by_parent_tool_id.borrow_mut();
        if linked.get(tool_call_id).is_some_and(|known| Rc::ptr_eq(known, sub)) {
            linked.remove(tool_call_id);
        }
    }

    /// Ends a sub-agent and what it started. The promise settles when its last
    /// event was handled.
    pub fn finish_subagent(self: &Rc<Self>, sub: &Rc<Subagent>, status: SubagentStatus) -> Promise<()> {
        if sub.state.borrow().closed {
            return sub.events.current();
        }
        let now = now_ms();
        let user_stopped = {
            let mut state = sub.state.borrow_mut();
            if state.user_stopped {
                let parent = state.parent_tool_call_id.clone();
                // A child may speak before the parent reports its session ID. With
                // parallel launches we cannot yet attribute that child to one call.
                // Explicit requests to resume a session can still be approved later.
                state.stopped_without_parent |= parent.is_none();
                let stopped = state.stopped_launches.get_or_insert_default();
                match parent {
                    Some(parent) => {
                        stopped.insert(parent);
                    }
                    None => {
                        for pending in self.pending_subagent_tools.borrow().values() {
                            let resumes = |key: &str| pending.raw_input.as_ref().and_then(|input| input.prop(key)).is_some_and(ValueExt::truthy);
                            if !resumes("sessionID") && !resumes("sessionId") && !resumes("task_id") {
                                stopped.insert(pending.tool_call_id.clone());
                            }
                        }
                    }
                }
                while stopped.len() > MAX_FINISHED_TOOLS_PER_SUBAGENT {
                    stopped.shift_remove_index(0);
                }
            }
            state.closed = true;
            state.status = status;
            state.stopping = false;
            state.updated_at = now;
            state.finished_at = Some(now);
            state.turn = None;
            state.assistant_progress.clear();
            state.tools.clear();
            state.finished_tools.clear();
            state.user_stopped
        };
        let delivery = self.emit_subagent_event(sub, status_event(status));
        // Release the per-turn closure once terminal emission is queued so bounded finished
        // subagents never pin old turn callbacks or run-card controllers in memory.
        sub.state.borrow_mut().owner = None;

        let mut deliveries = vec![delivery.clone()];
        for child in self.all_subagents() {
            let open = child.parent_subagent_id.as_ref() == Some(&sub.child_session_id) && child.state.borrow().running();
            if open {
                child.state.borrow_mut().user_stopped |= user_stopped;
                let status = if status == SubagentStatus::Stopped { SubagentStatus::Stopped } else { SubagentStatus::Unknown };
                deliveries.push(self.finish_subagent(&child, status));
            }
        }
        self.prune_subagents();
        if deliveries.len() > 1 { all_settled(deliveries) } else { delivery }
    }

    /// Keeps the number of remembered sub-agents bounded: first the ones that
    /// ended longest ago go, then the oldest ones.
    pub fn prune_subagents(&self) {
        let excess = || self.subagents.borrow().len().saturating_sub(MAX_SUBAGENTS_PER_WORKER);
        if excess() == 0 {
            return;
        }
        let mut ended: Vec<_> = self.all_subagents().into_iter().filter(|sub| !sub.state.borrow().running()).collect();
        ended.sort_by_key(|sub| {
            let state = sub.state.borrow();
            state.finished_at.unwrap_or(state.updated_at)
        });
        for sub in ended.into_iter().take(excess()) {
            self.forget_subagent(&sub);
        }
        let oldest: Vec<_> = self.all_subagents().into_iter().take(excess()).collect();
        for sub in oldest {
            self.forget_subagent(&sub);
        }
    }

    fn forget_subagent(&self, sub: &Rc<Subagent>) {
        self.subagents.borrow_mut().shift_remove(&sub.child_session_id);
        self.subagent_by_task_id.borrow_mut().remove(&sub.task_id);
        let parent = sub.state.borrow().parent_tool_call_id.clone();
        if let Some(parent) = parent {
            self.unlink_parent_tool(&parent, sub);
        }
    }

    pub fn seal_all_open_subagents(self: &Rc<Self>, status: SubagentStatus) -> Promise<()> {
        let mut deliveries = Vec::new();
        for sub in self.all_subagents() {
            let open = sub.state.borrow().running();
            if open {
                deliveries.push(self.finish_subagent(&sub, status));
            }
        }
        if deliveries.is_empty() { Promise::resolved(()) } else { all_settled(deliveries) }
    }
}

impl SubagentState {
    fn rename(&mut self, label: &str) {
        self.label = head16(label, 500).to_owned();
        self.has_explicit_label = true;
        self.scope.label = Some(head16(&self.label, 512).to_owned());
    }

    pub fn stopped_launch(&self, id: Option<&str>, observed: bool) -> bool {
        let Some(launches) = &self.stopped_launches else { return false };
        let Some(id) = id.filter(|id| !id.is_empty()) else { return true };
        // With no original call ID, a lone terminal update is not evidence
        // of a new launch. An observed start can legitimately reuse the child.
        launches.contains(id)
            || (self.stopped_without_parent && Some(id) != self.parent_tool_call_id.as_deref() && !observed && !self.pending_resume_ids.contains(id))
    }

    /// A resume may start while a prior activation is still live, and finish
    /// after a stop, a quiet wake or a change of turn. Track each child separately.
    pub fn track_resume(&mut self, id: Option<&str>, finished: bool) {
        let Some(id) = id.filter(|id| !id.is_empty()) else { return };
        if finished {
            self.pending_resume_ids.shift_remove(id);
        } else if Some(id) != self.parent_tool_call_id.as_deref() {
            add_bounded(&mut self.pending_resume_ids, id, MAX_PENDING_SUBAGENT_TOOLS);
        }
    }

    fn child_updated(&mut self) {
        let now = now_ms();
        self.updated_at = now;
        self.last_child_update_at = now;
    }
}

impl OpenCodeAcpAdapter {
    /// What OpenCode tells about a child session, in a turn and between turns.
    pub(super) fn handle_child_notification(&self, worker: &Rc<Worker>, told: &Value) {
        worker.touch();
        let text = |key: &str| non_empty_string(told.prop(key)).map(str::to_owned);
        let Some(child_session_id) = text("childSessionId").filter(|_| worker.session().is_some()) else { return };
        let turn = worker.active_turn();
        if let Some(turn) = &turn {
            self.reset_inactivity_watchdog(worker, turn);
        }
        let child = ChildSessionMeta { child_session_id, parent_session_id: text("parentSessionId"), title: text("title"), ..ChildSessionMeta::default() };
        if told.str_prop("type") == Some("update") {
            if let Some(update) = told.prop("update").filter(|update| update.is_object()) {
                worker.track_background_shell(update);
                self.handle_child_update(worker, update.str_prop("sessionUpdate").unwrap_or_default(), update, &child);
            }
            return;
        }
        if told.str_prop("status") == Some("running") {
            worker.ensure_subagent(
                &child.child_session_id,
                EnsureSubagent {
                    parent_session_id: child.parent_session_id,
                    label: child.title,
                    background: turn.is_none(),
                    owner: turn.as_ref().and_then(|turn| turn.on_engine_event.clone()).or_else(|| worker.last_turn_handler.borrow().clone()),
                    turn,
                    reopen: true,
                    ..EnsureSubagent::default()
                },
            );
            return;
        }
        let Some(sub) = worker.subagent(&child.child_session_id) else { return };
        let Some(ended) = map_child_terminal_status(text("status").as_deref()) else { return };
        {
            let mut state = sub.state.borrow_mut();
            if state.closed {
                return;
            }
            // `stop_subagent` is ending it and may still wait for its answer.
            state.user_stopped |= state.stopping;
        }
        worker.finish_subagent(&sub, ended);
    }

    pub(super) fn handle_child_update(&self, worker: &Rc<Worker>, kind: &str, update: &Value, meta: &ChildSessionMeta) {
        if matches!(kind, "config_option_update" | "current_mode_update") {
            return;
        }
        let existing = worker.subagent(&meta.child_session_id);

        if kind == "usage_update" {
            if let Some(sub) = existing.filter(|sub| !sub.state.borrow().closed) {
                sub.state.borrow_mut().child_updated();
            }
            return;
        }

        if kind == "session_info_update" {
            let Some(sub) = existing else { return };
            {
                let mut state = sub.state.borrow_mut();
                state.child_updated();
                let title = non_empty_string(update.prop("title")).or(meta.title.as_deref());
                if let Some(title) = title.filter(|_| !state.has_explicit_label || state.label == "Subagent") {
                    state.rename(title);
                }
            }
            let status = non_empty_string(update.prop("status")).or(meta.status.as_deref());
            if let Some(terminal) = map_child_terminal_status(status) {
                worker.finish_subagent(&sub, terminal);
            }
            return;
        }

        if existing.is_some_and(|sub| sub.state.borrow().closed) {
            return;
        }

        let is_tool = matches!(kind, "tool_call" | "tool_call_update");
        let chunk = match kind {
            "agent_thought_chunk" | "agent_message_chunk" => match text_chunk(update) {
                Some(text) => Some(text),
                None => return,
            },
            _ if is_tool && update.str_prop("toolCallId").is_some_and(|id| !id.is_empty()) => None,
            _ => return,
        };

        let active = worker.active_turn();
        let sub = worker.ensure_subagent(
            &meta.child_session_id,
            EnsureSubagent {
                parent_tool_call_id: meta.parent_tool_call_id.clone(),
                parent_session_id: meta.parent_session_id.clone(),
                label: meta.title.clone(),
                background: active.is_none(),
                owner: active.as_ref().and_then(|turn| turn.on_engine_event.clone()).or_else(|| worker.last_turn_handler.borrow().clone()),
                turn: active,
                reopen: false,
            },
        );
        {
            let mut state = sub.state.borrow_mut();
            if state.closed {
                return;
            }
            state.child_updated();
            state.parent_progressed_after_answer = false;
        }

        let delta = |text: &str| TextEvent { text: text.to_owned(), delta: true, session_id: Some(sub.child_session_id.clone()) };
        match chunk {
            Some(text) if kind == "agent_thought_chunk" => {
                worker.emit_subagent_event(&sub, ScopedEvent::Thinking(delta(text)));
            }
            Some(text) => {
                {
                    let mut state = sub.state.borrow_mut();
                    state.emitted_assistant_text = true;
                    state.assistant_progress.push_str(text);
                    state.assistant_progress = tail16(&state.assistant_progress, 600).to_owned();
                    let trimmed = one_line(&state.assistant_progress);
                    if !trimmed.is_empty() {
                        state.progress = Some(tail16(&trimmed, 500).to_owned());
                    }
                }
                worker.emit_subagent_event(&sub, ScopedEvent::AssistantText(delta(text)));
            }
            None => {
                {
                    let mut state = sub.state.borrow_mut();
                    state.had_tool_call = true;
                    state.emitted_assistant_text = false;
                    state.assistant_progress.clear();
                }
                handle_child_tool_update(worker, &sub, update);
            }
        }

        if let Some(terminal) = map_child_terminal_status(meta.status.as_deref()) {
            worker.finish_subagent(&sub, terminal);
        }
    }
}

fn handle_child_tool_update(worker: &Rc<Worker>, sub: &Rc<Subagent>, update: &Value) {
    let Some(id) = update.str_prop("toolCallId").filter(|id| !id.is_empty()) else { return };
    let mut state = sub.state.borrow_mut();
    if state.finished_tools.contains(id) {
        return;
    }
    let mut tool = state.tools.remove(id).unwrap_or_else(|| ToolState::first_seen(update));
    tool.merge(update);
    tool.merge_content(update);

    let mut events = Vec::new();
    if tool.announce() {
        state.progress = Some(format_child_tool_progress(&tool, &state.label));
        events.push(ScopedEvent::ToolUse(ToolUse {
            tool_name: tool.name.clone(),
            tool_input: tool.shown_input(),
            tool_use_id: Some(id.to_owned()),
            session_id: Some(sub.child_session_id.clone()),
        }));
    }
    if tool.conclude() {
        // A single tool failure inside a child subagent is recoverable: report tool_result(isError)
        // without sealing or terminating the child scope itself.
        let mut result = extract_tool_result_payload(id, &tool, update);
        result.session_id = Some(sub.child_session_id.clone());
        events.push(ScopedEvent::ToolResult(result));
        add_bounded(&mut state.finished_tools, id, MAX_FINISHED_TOOLS_PER_SUBAGENT);
    } else {
        state.tools.insert(id.to_owned(), tool);
    }
    drop(state);
    for event in events {
        worker.emit_subagent_event(sub, event);
    }
}
