//! Sub-agents: sessions of their own that belong to a run of their parent.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use futures_util::future::join_all;
use tb_engine_api::{EngineStreamEvent, Origin, ResultEvent, RunScope, ScopeKind, Scoped, ScopedEvent, TaskStatus, ToolUse};
use tb_js::json::ValueExt;
use tb_js::promise::Chain;
use tb_js::string::{head16, trim};
use tb_js::{Promise, Res, Value, json, spawn};

use super::Adapter;
use super::parse::{MessageContent, NOTHING, ToolCall, parse_json_value, settled_report, some_text, tail, tool_results};
use super::state::{Claim, Shown, Subagent, SubagentCall, SubagentMode, Target, Transcript, clear, deliver};
use super::stream::{chunk_of, step_of, text_event};
use crate::clock::now_ms;
use crate::deepseek_assistant_stream::DeepSeekAssistantPrefix;
use crate::deepseek_harness_failure::safe_deep_seek_failure_message;
use crate::shared_text::SharedText;

const MAX_ENDED_SUBAGENTS_PER_ROOT: usize = 128;
const ENDED_SUBAGENT_TTL_MS: i64 = 30 * 60_000;
const MAX_PENDING_SUBAGENT_CALLS: usize = 64;

/// `value.trim() || undefined`
fn trimmed(value: Option<&Value>, key: &str) -> Option<String> {
    value?.str_prop(key).map(trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

fn head(text: &str) -> String {
    head16(text, 512).to_owned()
}

fn scope(id: &str, label: &str, parent: Option<&Subagent>, call_id: Option<&str>) -> RunScope {
    RunScope {
        id: head(id),
        kind: ScopeKind::Subagent,
        parent_id: parent.map(|parent| parent.scope.borrow().id.clone()),
        parent_call_id: call_id.map(head),
        label: Some(head(label)),
    }
}

fn scoped(sub: &Subagent, scope: RunScope, root_scope: Option<RunScope>, event: ScopedEvent) -> EngineStreamEvent {
    EngineStreamEvent::Scoped(Box::new(Scoped {
        scope,
        root_scope,
        origin: Origin::Bound,
        event,
        task_id: Some(sub.child_id.clone()),
        detached: true,
        conversation_work: false,
    }))
}

fn activity(sub: &Subagent, activation: u32, kind: &str, terminal: Option<bool>, label: &str) -> EngineStreamEvent {
    let id = if activation == 1 { format!("{}:{kind}", sub.child_id) } else { format!("{}:{activation}:{kind}", sub.child_id) };
    EngineStreamEvent::SubagentActivity {
        id,
        kind: kind.to_owned(),
        terminal,
        agent_id: sub.child_id.clone(),
        label: label.to_owned(),
        model: None,
        effort: None,
        session_id: Some(sub.root_session_id.clone()),
    }
}

impl Subagent {
    /// Shows the end of what it says, unless it says nothing.
    fn note_words(&self, text: &str) {
        let last = tail(trim(text), 500);
        if !last.is_empty() {
            self.progress.replace(Some(last.to_owned()));
        }
    }
}

impl Adapter {
    pub(super) fn record_pending_subagent_call(&self, session_id: &str, call_id: &str, input: Option<&Value>) {
        let call = SubagentCall {
            call_id: call_id.to_owned(),
            name: trimmed(input, "name"),
            label: trimmed(input, "description").or_else(|| trimmed(input, "label")),
        };
        let mut calls = self.pending_subagent_calls.borrow_mut();
        let queue = calls.entry(session_id.to_owned()).or_default();
        queue.push_back(call);
        while queue.len() > MAX_PENDING_SUBAGENT_CALLS {
            queue.pop_front();
        }
    }

    pub(super) fn remove_pending_subagent_call(&self, session_id: &str, call_id: &str) {
        self.take_pending_subagent_call(session_id, |calls| calls.iter().position(|call| call.call_id == call_id));
    }

    fn take_pending_subagent_call(&self, session_id: &str, find: impl FnOnce(&std::collections::VecDeque<SubagentCall>) -> Option<usize>) -> Option<String> {
        let mut calls = self.pending_subagent_calls.borrow_mut();
        let queue = calls.get_mut(session_id)?;
        let taken = find(queue).and_then(|index| queue.remove(index));
        if queue.is_empty() {
            calls.remove(session_id);
        }
        taken.map(|call| call.call_id)
    }

    /// The call this sub-agent came from: by name, by label, else the oldest.
    fn consume_pending_subagent_call(&self, session_id: &str, name: &str, label: &str) -> Option<String> {
        self.take_pending_subagent_call(session_id, |calls| {
            let by = |wanted: &str, of: fn(&SubagentCall) -> &Option<String>| {
                if wanted.is_empty() { None } else { calls.iter().position(|call| of(call).as_deref() == Some(wanted)) }
            };
            by(name, |call| &call.name).or_else(|| by(label, |call| &call.label)).or(Some(0))
        })
    }

    pub(super) fn prune_ended_subagents(&self, root_session_id: &str, now: i64) {
        let mut ended = self.subagents_of(root_session_id);
        ended.retain(|sub| !sub.is_running());
        ended.sort_by_key(|sub| sub.finished_at.get().unwrap_or_else(|| sub.updated_at.get()));
        let expired = |sub: &Rc<Subagent>| sub.finished_at.get().is_some_and(|finished| now - finished > ENDED_SUBAGENT_TTL_MS);
        let (mut evicted, mut remaining): (Vec<_>, Vec<_>) = ended.into_iter().partition(expired);
        let surplus = remaining.len().saturating_sub(MAX_ENDED_SUBAGENTS_PER_ROOT);
        evicted.extend(remaining.drain(..surplus));
        for sub in &evicted {
            clear(&sub.removal_timer);
            if let Some(siblings) = self.subagents_by_root.borrow_mut().get_mut(root_session_id) {
                siblings.shift_remove(&sub.child_id);
            }
            self.subagents.borrow_mut().shift_remove(&sub.child_id);
            self.forget_child_session(&sub.child_id);
            if let Some(tokens) = self.task_tokens.borrow_mut().get_mut(root_session_id)
                && let Some(token) = tokens.by_task.remove(&sub.child_id)
            {
                tokens.by_token.remove(&token);
            }
        }
        let mut roots = self.subagents_by_root.borrow_mut();
        if !evicted.is_empty() && roots.get(root_session_id).is_some_and(|subagents| subagents.is_empty()) {
            roots.shift_remove(root_session_id);
        }
    }

    /// Drops what is known about a sub-agent's own session.
    pub(super) fn forget_child_session(&self, child_id: &str) {
        self.event_seqs.borrow_mut().remove(child_id);
        self.values.borrow_mut().remove(child_id);
        self.pending_subagent_calls.borrow_mut().remove(child_id);
    }

    /// Follow the child session using its durable parent address so internal
    /// child thinking, text, and tool events stream into this subagent's scope.
    fn follow_subagent_session(&self, sub: &Rc<Subagent>) {
        if sub.mode == SubagentMode::External {
            return;
        }
        let (this, sub, activation) = (self.strong(), sub.clone(), sub.activation.get());
        spawn(async move {
            let request = json!({ "parentSessionId": sub.parent_session_id, "childSessionId": sub.child_id, "mode": sub.mode.as_str() });
            // Following is best-effort: settlement notices on the parent still deliver the final report.
            if this.gateway().request("session.followSubagent", request, None).await.is_err() {
                return;
            }
            // If this activation already unloaded or settled while follow opened,
            // snapshot records have now been replayed synchronously; release the
            // follow stream so it never leaks across future reconnects.
            let is_over = sub.activation.get() == activation && (sub.closed.get() || sub.session_removed.get());
            if this.destroyed.get() || is_over {
                this.unfollow_subagent(&sub);
            }
        });
    }

    fn unfollow_subagent(&self, sub: &Subagent) {
        let (this, request) = (self.strong(), json!({ "childSessionId": sub.child_id }));
        spawn(async move {
            let _ = this.gateway().request("session.unfollowSubagent", request, None).await;
        });
    }

    pub(super) async fn deliver_to_owner(&self, root_session_id: &str, owner: &Claim, event: EngineStreamEvent) -> Res {
        match self.target_for_claim(root_session_id, owner) {
            Some(Target::Turn(pending)) if pending.is_aborted() => {}
            Some(target) => return self.emit_to(&target, event).await,
            None => {}
        }
        match deliver(owner.on_engine_event.as_ref(), event) {
            Some(delivery) => delivery.await,
            None => Ok(()),
        }
    }

    /// Sends one event after everything this sub-agent has sent before.
    fn emit_in_order(&self, sub: &Rc<Subagent>, owner: Rc<Claim>, event: EngineStreamEvent) -> Promise<()> {
        let (this, root) = (self.strong(), sub.clone());
        sub.emissions.push(async move { this.deliver_to_owner(&root.root_session_id, &owner, event).await })
    }

    async fn emit_subagent_event(&self, sub: &Rc<Subagent>, event: ScopedEvent) -> Res {
        match sub.owner() {
            Some(owner) => {
                let event = scoped(sub, sub.scope.borrow().clone(), sub.root_scope.borrow().clone(), event);
                self.emit_in_order(sub, owner, event).await
            }
            None => Ok(()),
        }
    }

    /// Announces a run of a sub-agent and starts to follow it.
    async fn announce_subagent(&self, sub: &Rc<Subagent>) -> Res {
        let owner = sub.owner();
        if let Some(pending) = owner.as_ref().and_then(|owner| self.pending_for_claim(&sub.root_session_id, owner)) {
            pending.saw_background.set(true);
            pending.live_subagents.borrow_mut().insert(sub.child_id.clone());
            self.note_turn_activity(&pending);
        }
        let announced = owner.map(|owner| {
            let running = ScopedEvent::ScopeStatus { status: "running".to_owned(), text: None };
            let started = self.emit_in_order(sub, owner.clone(), activity(sub, sub.activation.get(), "started", None, sub.title()));
            let running = scoped(sub, sub.scope.borrow().clone(), sub.root_scope.borrow().clone(), running);
            (started, self.emit_in_order(sub, owner, running))
        });
        self.follow_subagent_session(sub);
        if let Some((started, running)) = announced {
            started.await?;
            running.await?;
        }
        Ok(())
    }

    pub(super) async fn handle_subagent_catalog(&self, parent_session_id: &str, data: &Value) -> Res {
        let Some(child_id) = some_text(data, "childId").filter(|id| self.subagent(id).is_none()) else { return Ok(()) };
        let parent = self.subagent(parent_session_id);
        let root_session_id = parent.as_ref().map_or(parent_session_id, |parent| &parent.root_session_id).to_owned();
        self.prune_ended_subagents(&root_session_id, now_ms());
        let owner = parent.as_ref().and_then(|parent| parent.owner()).or_else(|| self.active_claim_for_session(&root_session_id));
        let raw_name = trimmed(Some(data), "name").unwrap_or_default();
        let raw_label = trimmed(Some(data), "label").unwrap_or_default();
        let label = [&raw_label, &raw_name, &child_id].into_iter().find(|text| !text.is_empty()).cloned().unwrap_or_default();
        let name = if raw_name.is_empty() { label.clone() } else { raw_name.clone() };
        let started_at = data.f64_prop("childCreatedAt").unwrap_or_else(|| now_ms() as f64);
        let call_id = self.consume_pending_subagent_call(parent_session_id, &raw_name, &raw_label);
        let sub = Rc::new(Subagent {
            scope: RefCell::new(scope(&child_id, &label, parent.as_deref(), call_id.as_deref())),
            root_scope: RefCell::new(parent.as_ref().map(|parent| parent.outermost_scope())),
            parent_subagent_id: parent.map(|parent| parent.child_id.clone()),
            parent_session_id: parent_session_id.to_owned(),
            root_session_id: root_session_id.clone(),
            mode: SubagentMode::of(data.str_prop("mode")),
            owner_bound: Cell::new(owner.is_some()),
            owner: RefCell::new(owner),
            activation: Cell::new(1),
            status: Cell::new(TaskStatus::Running),
            updated_at: Cell::new(started_at as i64),
            finished_at: Cell::new(None),
            progress: RefCell::default(),
            final_text: RefCell::default(),
            result_emitted: Cell::new(false),
            closed: Cell::new(false),
            session_removed: Cell::new(false),
            removal_timer: RefCell::default(),
            emissions: Chain::new(),
            transcript: Transcript::default(),
            child_id: child_id.clone(),
            name,
            label,
            started_at,
        });
        self.subagents_by_root.borrow_mut().entry(root_session_id).or_default().insert(child_id.clone(), sub.clone());
        self.subagents.borrow_mut().insert(child_id, sub.clone());
        self.announce_subagent(&sub).await
    }

    fn find_subagent_for_send_message(&self, caller_session_id: &str, root_session_id: &str, reference: &str) -> Option<Rc<Subagent>> {
        let wanted = trim(reference);
        if wanted.is_empty() {
            return None;
        }
        let roots = self.subagents_by_root.borrow();
        let subagents = roots.get(root_session_id)?;
        if let Some(sub) = subagents.get(wanted) {
            return Some(sub.clone());
        }
        if let Some(sub) = subagents.values().find(|sub| sub.parent_session_id == caller_session_id && sub.name == wanted) {
            return Some(sub.clone());
        }
        let normalized = wanted.trim_start_matches('/');
        let path_of = |sub: &Rc<Subagent>| {
            let (mut parts, mut seen, mut current) = (Vec::new(), HashSet::new(), Some(sub));
            while let Some(sub) = current.filter(|sub| seen.insert(sub.child_id.as_str())) {
                parts.push(sub.name.as_str());
                current = sub.parent_subagent_id.as_ref().and_then(|parent| subagents.get(parent));
            }
            parts.reverse();
            parts.join("/")
        };
        let by_path = subagents.values().find(|sub| {
            let path = path_of(sub);
            path == normalized || normalized.strip_prefix("root/") == Some(&path)
        });
        let mut named = subagents.values().filter(|sub| sub.name == wanted);
        by_path.or_else(|| named.next().filter(|_| named.next().is_none())).cloned()
    }

    pub(super) async fn maybe_reopen_subagent_from_send_message(
        &self,
        caller_session_id: &str,
        root_session_id: &str,
        tool_input: Option<&Value>,
        call_id: &str,
    ) -> Res {
        let Some(reference) = tool_input.and_then(|input| input.str_prop("agent")) else { return Ok(()) };
        let Some(sub) = self.find_subagent_for_send_message(caller_session_id, root_session_id, reference) else { return Ok(()) };
        if matches!(sub.mode, SubagentMode::External | SubagentMode::OneShot) {
            return Ok(());
        }
        self.reopen_subagent(&sub, Some(call_id).filter(|id| !id.is_empty())).await
    }

    async fn reopen_subagent(&self, sub: &Rc<Subagent>, call_id: Option<&str>) -> Res {
        if !sub.closed.get() && sub.is_running() {
            return Ok(());
        }
        clear(&sub.removal_timer);
        let activation = sub.activation.get() + 1;
        sub.activation.set(activation);
        let live_parent = sub.parent_subagent_id.as_ref().and_then(|parent| self.subagent(parent)).filter(|parent| !parent.closed.get());
        let owner = live_parent.as_ref().and_then(|parent| parent.owner()).or_else(|| self.active_claim_for_session(&sub.root_session_id));
        let label = if sub.title().is_empty() { &sub.child_id } else { sub.title() };
        sub.scope.replace(scope(&format!("{}:run:{activation}", sub.child_id), label, live_parent.as_deref(), call_id));
        sub.root_scope.replace(live_parent.map(|parent| parent.outermost_scope()));
        sub.owner_bound.set(owner.is_some());
        sub.owner.replace(owner);
        sub.status.set(TaskStatus::Running);
        sub.closed.set(false);
        sub.result_emitted.set(false);
        sub.session_removed.set(false);
        sub.finished_at.set(None);
        drop((sub.final_text.take(), sub.progress.take()));
        sub.updated_at.set(now_ms());
        sub.transcript.clear();
        self.announce_subagent(sub).await
    }

    pub(super) async fn handle_subagent_assistant_prefix(&self, sub: &Rc<Subagent>, prefix: &DeepSeekAssistantPrefix) -> Res {
        if sub.closed.get() {
            return Ok(());
        }
        match sub.transcript.attempt((prefix.turn, prefix.step), &prefix.attempt_id) {
            Some(shown) => self.reconcile_subagent_prefix(sub, &shown, &prefix.text, &prefix.reasoning).await,
            None => Ok(()),
        }
    }

    async fn reconcile_subagent_prefix(&self, sub: &Rc<Subagent>, shown: &Shown, text: &SharedText, reasoning: &SharedText) -> Res {
        let news = Shown::news(&shown.reasoning.borrow(), reasoning);
        if let Some((suffix, _)) = news {
            if !suffix.is_empty() {
                sub.updated_at.set(now_ms());
                self.emit_subagent_event(sub, ScopedEvent::Thinking(text_event(suffix, true, &sub.child_id))).await?;
            }
            shown.reasoning.replace(reasoning.clone());
        }
        let news = Shown::news(&shown.text.borrow(), text);
        if let Some((suffix, delta)) = news {
            if !suffix.is_empty() {
                sub.updated_at.set(now_ms());
                sub.note_words(&text.text());
                self.emit_subagent_event(sub, ScopedEvent::AssistantText(text_event(suffix, delta, &sub.child_id))).await?;
            }
            shown.text.replace(text.clone());
        }
        Ok(())
    }

    pub(super) async fn handle_subagent_session_event(&self, sub: &Rc<Subagent>, kind: &str, data: &Value) -> Res {
        match kind {
            "subagent/catalog" => return self.handle_subagent_catalog(&sub.child_id, data).await,
            "user/message" => {
                let settled = data.prop("source").and_then(|source| source.str_prop("kind")) == Some("subagent-settled");
                return if settled { self.handle_subagent_settled(data).await } else { Ok(()) };
            }
            "turn/start" if sub.closed.get() && !matches!(sub.mode, SubagentMode::External | SubagentMode::OneShot) => {
                self.reopen_subagent(sub, None).await?;
            }
            _ => {}
        }
        if sub.closed.get() {
            return Ok(());
        }
        if let Some(pending) = sub.owner().and_then(|owner| self.pending_for_claim(&sub.root_session_id, &owner)) {
            self.note_turn_activity(&pending);
        }
        sub.updated_at.set(now_ms());
        match kind {
            "tool/call" => self.handle_subagent_tool_call(sub, data).await,
            "tool/result" => self.handle_subagent_tool_result(sub, data).await,
            "assistant/chunk" => self.handle_subagent_chunk(sub, data).await,
            "assistant/message" => self.handle_subagent_message(sub, data).await,
            "turn/end" => {
                // Do NOT close the subagent on child turn/end: a continuable subagent may
                // run additional turns (e.g. via send_message or after a nested grandchild
                // settles), and error/structured-only diagnostics arrive only on the
                // parent's authoritative `subagent-settled` notice.
                let failure = data.prop("reason").and_then(|reason| reason.prop("error")).unwrap_or(NOTHING);
                let detail = trimmed(Some(failure), "message").filter(|_| sub.final_text.borrow().as_ref().is_none_or(String::is_empty));
                if let Some(detail) = detail {
                    let message = safe_deep_seek_failure_message(&detail, failure.prop("code"));
                    sub.progress.replace(Some(head16(message, 500).to_owned()));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn handle_subagent_tool_call(&self, sub: &Rc<Subagent>, data: &Value) -> Res {
        let (Some(call_id), Some(name)) = (some_text(data, "callId"), some_text(data, "name")) else { return Ok(()) };
        let call = Rc::new(ToolCall { name: name.clone(), input: parse_json_value(data.prop("arguments")) });
        if name == "subagent" {
            self.record_pending_subagent_call(&sub.child_id, &call_id, call.input.as_ref());
        }
        sub.transcript.calls.borrow_mut().insert(call_id.clone(), call.clone());
        sub.progress.replace(Some(name.clone()));
        let event = ToolUse { tool_name: name, tool_input: call.input.clone(), tool_use_id: Some(call_id), session_id: Some(sub.child_id.clone()) };
        self.emit_subagent_event(sub, ScopedEvent::ToolUse(event)).await
    }

    async fn handle_subagent_tool_result(&self, sub: &Rc<Subagent>, data: &Value) -> Res {
        let results = tool_results(data, &sub.transcript.calls.borrow(), &sub.child_id);
        for event in results {
            let failed = event.is_error == Some(true);
            let call_id = event.tool_use_id.clone().unwrap_or_default();
            let call = sub.transcript.call(Some(&call_id));
            let is = |name: &str| call.as_ref().is_some_and(|call| call.name == name);
            if failed && is("subagent") {
                self.remove_pending_subagent_call(&sub.child_id, &call_id);
            }
            self.emit_subagent_event(sub, ScopedEvent::ToolResult(event)).await?;
            if !failed && is("send_message") {
                let input = call.as_ref().and_then(|call| call.input.as_ref());
                self.maybe_reopen_subagent_from_send_message(&sub.child_id, &sub.root_session_id, input, &call_id).await?;
            }
        }
        Ok(())
    }

    async fn handle_subagent_chunk(&self, sub: &Rc<Subagent>, data: &Value) -> Res {
        let (Some((kind, text, _)), Some(step)) = (chunk_of(data), step_of(data)) else { return Ok(()) };
        if text.is_empty() {
            return Ok(());
        }
        let words = text_event(text, true, &sub.child_id);
        match kind {
            "text-delta" => {
                sub.transcript.chunked.borrow_mut().insert(step);
                let mut progress = sub.progress.take().unwrap_or_default();
                progress.push_str(text);
                sub.progress.replace(Some(tail(&progress, 500).to_owned()));
                self.emit_subagent_event(sub, ScopedEvent::AssistantText(words)).await
            }
            "reasoning-delta" => {
                sub.transcript.reasoning_chunked.borrow_mut().insert(step);
                self.emit_subagent_event(sub, ScopedEvent::Thinking(words)).await
            }
            _ => Ok(()),
        }
    }

    async fn handle_subagent_message(&self, sub: &Rc<Subagent>, data: &Value) -> Res {
        let Some(step) = step_of(data) else { return Ok(()) };
        let MessageContent { text, reasoning, calls_tools } = MessageContent::of(data);
        if !text.is_empty() && !calls_tools {
            sub.final_text.replace(Some(text.clone()));
            sub.note_words(&text);
        }
        if let Some(shown) = sub.transcript.shown(step) {
            self.reconcile_subagent_prefix(sub, &shown, &SharedText::new(text), &SharedText::new(reasoning)).await?;
            shown.complete.set(true);
            return Ok(());
        }
        if !reasoning.is_empty() && !sub.transcript.reasoning_chunked.borrow().contains(&step) {
            self.emit_subagent_event(sub, ScopedEvent::Thinking(text_event(reasoning.as_str(), true, &sub.child_id))).await?;
        }
        sub.transcript.prefixes.borrow_mut().insert(step, Shown::finished(&text, &reasoning));
        if text.is_empty() || sub.transcript.chunked.borrow().contains(&step) {
            return Ok(());
        }
        self.emit_subagent_event(sub, ScopedEvent::AssistantText(text_event(text, false, &sub.child_id))).await
    }

    pub(super) async fn handle_subagent_settled(&self, data: &Value) -> Res {
        let source = data.prop("source").unwrap_or(NOTHING);
        let Some(sub) = source.str_prop("senderSessionId").and_then(|child_id| self.subagent(child_id)) else { return Ok(()) };
        let status = match source.str_prop("stopReason") {
            None | Some("completed") => TaskStatus::Done,
            Some("aborted" | "interrupted") => TaskStatus::Stopped,
            Some(_) => TaskStatus::Error,
        };
        let report = settled_report(data.prop("content")).or_else(|| sub.final_text.borrow().clone());
        let pending = sub.owner().and_then(|owner| self.pending_for_claim(&sub.root_session_id, &owner));
        if let Some(pending) = pending.as_ref().filter(|pending| !pending.has_active_turns()) {
            pending.needs_background_review.set(true);
        }
        self.finish_subagent(&sub, status, report, false).await?;
        if let Some(pending) = pending.filter(|pending| pending.is_only_waiting_for_review()) {
            if pending.needs_background_review.get() {
                self.wait_for_background_review(&pending);
            } else {
                self.maybe_settle_completed(&pending);
            }
        }
        Ok(())
    }

    pub(super) fn finish_subagent(&self, sub: &Rc<Subagent>, status: TaskStatus, report: Option<String>, skip_unfollow: bool) -> Promise<()> {
        // Claim closure synchronously before any await so concurrent callers on
        // parent/child chains cannot interleave `scope_status` ahead of `result`.
        if sub.closed.replace(true) {
            return Promise::resolved(());
        }
        clear(&sub.removal_timer);
        sub.status.set(status);
        let now = now_ms();
        sub.updated_at.set(now);
        sub.finished_at.set(Some(now));

        let report = report.filter(|report| !trim(report).is_empty() && !sub.result_emitted.get());
        if let Some(report) = &report {
            sub.note_words(report);
            sub.result_emitted.set(true);
        }

        let owner = sub.owner();
        let (own_scope, root_scope) = (sub.scope.borrow().clone(), sub.root_scope.borrow().clone());
        let activation = sub.activation.get();
        if let Some(pending) = owner.as_ref().and_then(|owner| self.pending_for_claim(&sub.root_session_id, owner)) {
            pending.live_subagents.borrow_mut().remove(&sub.child_id);
            self.note_turn_activity(&pending);
        }

        // Release per-turn closures and caches once terminal so finished subagents
        // do not pin turn callbacks, run cards, or tool inputs in memory.
        drop((sub.owner.take(), sub.final_text.take()));
        sub.transcript.clear();
        self.pending_subagent_calls.borrow_mut().remove(&sub.child_id);
        self.values.borrow_mut().remove(&sub.child_id);
        if sub.mode != SubagentMode::External && !skip_unfollow {
            self.unfollow_subagent(sub);
        }
        self.prune_ended_subagents(&sub.root_session_id, now);

        let (this, ended) = (self.strong(), sub.clone());
        sub.emissions.push(async move {
            let Some(owner) = owner else { return Ok(()) };
            let sub = &*ended;
            let root = &sub.root_session_id;
            let within = |event| scoped(sub, own_scope.clone(), root_scope.clone(), event);
            if let Some(text) = report {
                let result = ResultEvent { text, session_id: Some(sub.child_id.clone()), foreground_task_ids: None };
                this.deliver_to_owner(root, &owner, within(ScopedEvent::Result(result))).await?;
            }
            let ended = ScopedEvent::ScopeStatus { status: status.as_str().to_owned(), text: None };
            this.deliver_to_owner(root, &owner, within(ended)).await?;
            let (kind, terminal) = if status == TaskStatus::Stopped { ("interrupted", Some(true)) } else { ("completed", None) };
            this.deliver_to_owner(root, &owner, activity(sub, activation, kind, terminal, sub.title())).await
        })
    }

    /// Stops the running sub-agents of a session, or only those of one run.
    pub(super) async fn interrupt_session_subagents(&self, session_id: &str, claim_id: Option<&str>) {
        let mut attempted = HashSet::new();
        loop {
            let mut subagents = self.subagents_of(session_id);
            subagents.retain(|sub| {
                let owned = claim_id.is_none_or(|claim_id| sub.owner().is_some_and(|owner| owner.id == claim_id));
                sub.is_running() && owned && attempted.insert(sub.child_id.clone())
            });
            if subagents.is_empty() {
                return;
            }
            join_all(subagents.iter().map(|sub| async move {
                let activation = sub.activation.get();
                let request = json!({ "childSessionId": sub.child_id });
                let answer = self.gateway().request("subagents.interruptByUser", request, None).await;
                // Leave the subagent running if interrupt failed so the task list still offers to stop it.
                if answer.is_ok_and(|answer| answer.bool_prop("accepted") == Some(true))
                    && sub.activation.get() == activation
                    && self.subagent(&sub.child_id).is_some_and(|current| Rc::ptr_eq(&current, sub))
                {
                    let _ = self.finish_subagent(sub, TaskStatus::Stopped, None, false).await;
                }
            }))
            .await;
        }
    }

    pub(super) fn expect_settlement_of_removed_subagent(&self, sub: &Rc<Subagent>) {
        sub.session_removed.set(true);
        // In real DSH, api-session/removed fires BEFORE notifySettlement() delivers
        // `user/message (source.kind === "subagent-settled")` to the parent. Wait for
        // that authoritative notice rather than prematurely closing the subagent;
        // only fall back to "unknown" if no settlement notice arrives in time.
        if !sub.is_running() || sub.closed.get() || sub.removal_timer.borrow().is_some() {
            return;
        }
        let (activation, removed) = (sub.activation.get(), sub.clone());
        let timer = self.timer(self.options.subagent_removal_fallback_ms, move |this| {
            let sub = removed;
            clear(&sub.removal_timer);
            let superseded = sub.closed.get() || !sub.is_running() || sub.activation.get() != activation || !sub.session_removed.get();
            if this.destroyed.get() || superseded {
                return;
            }
            let pending = sub.owner().and_then(|owner| this.pending_for_claim(&sub.root_session_id, &owner));
            if let Some(pending) = pending.as_ref().filter(|pending| !pending.has_active_turns()) {
                pending.needs_background_review.set(true);
            }
            let this = this.clone();
            spawn(async move {
                let finished = this.finish_subagent(&sub, TaskStatus::Unknown, None, false).await;
                if let Some(pending) = pending.filter(|pending| finished.is_ok() && pending.is_only_waiting_for_review()) {
                    this.wait_for_background_review(&pending);
                }
            });
        });
        sub.removal_timer.replace(Some(timer));
    }

    pub(super) async fn close_process_local_subagents_after_host_restart(&self) {
        // Detach this generation before awaiting any receiver. A reconnect
        // may already be tracking a new child with the same native id.
        let subagents = self.subagents.take();
        drop(self.subagents_by_root.take());
        let mut reports = Vec::new();
        for sub in subagents.values() {
            clear(&sub.removal_timer);
            self.forget_child_session(&sub.child_id);
            if sub.is_running() || !sub.closed.get() {
                reports.push((sub, sub.owner(), self.finish_subagent(sub, TaskStatus::Error, None, true)));
            }
        }
        for pending in self.all_pending() {
            pending.live_subagents.borrow_mut().clear();
        }
        drop((self.task_tokens.take(), self.pending_subagent_calls.take()));
        for (sub, owner, report) in reports {
            if let Err(error) = report.await
                && let Some(owner) = owner
            {
                match self.target_for_claim(&sub.root_session_id, &owner) {
                    Some(Target::Turn(pending)) => self.settle_failure(&pending, error),
                    Some(Target::Goal(watcher)) => self.reject_goal_watcher(&watcher, error),
                    None => {}
                }
            }
        }
    }
}
