//! Turns what the model says and does into events for the App.
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, TextEvent};
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{Res, Value};

use super::Adapter;
use super::configuration::DeepSeekHarnessModelSelection;
use super::parse::{MessageContent, object, parse_usage, tool_results, whole};
use super::state::{GoalWatcher, PendingTurn, Shown, Step, Target, deliver, wait_for_operation_or_abort};
use crate::deepseek_assistant_stream::DeepSeekAssistantPrefix;
use crate::shared_text::SharedText;

pub(super) fn text_event(text: impl Into<String>, delta: bool, session_id: &str) -> TextEvent {
    TextEvent { text: text.into(), delta, session_id: Some(session_id.to_owned()) }
}

pub(super) fn step_of(data: &Value) -> Option<Step> {
    Some((whole(data, "turn")?, whole(data, "step")?))
}

/// The kind of a chunk and its text, `""` when it has none.
pub(super) fn chunk_of(data: &Value) -> Option<(&str, &str, &Value)> {
    let chunk = object(data.prop("chunk"))?;
    Some((chunk.str_prop("type").unwrap_or_default(), chunk.str_prop("text").unwrap_or_default(), chunk))
}

impl Shown {
    /// What of a newer text is not shown yet, and whether it continues the old one.
    pub(super) fn news(shown: &SharedText, text: &SharedText) -> Option<(String, bool)> {
        if text == shown {
            return None;
        }
        Some(match text.after(shown) {
            Some(suffix) => (suffix, !shown.is_empty()),
            None => (text.text().to_owned(), false),
        })
    }
}

impl Adapter {
    pub(super) async fn emit(&self, pending: &PendingTurn, event: EngineStreamEvent) -> Res {
        if matches!(event, EngineStreamEvent::Session { .. }) && pending.emitted_session.replace(true) {
            return Ok(());
        }
        match deliver(pending.input.on_engine_event.as_ref(), event) {
            Some(delivery) => pending.wait_for(delivery).await,
            None => Ok(()),
        }
    }

    pub(super) async fn emit_goal(&self, watcher: &Rc<GoalWatcher>, event: EngineStreamEvent) -> Res {
        if watcher.settled.get() {
            return Ok(());
        }
        let final_timer = watcher.final_turn_timer.take();
        if final_timer.is_some() {
            drop(final_timer);
            self.settle_goal_after_final_turn(watcher);
        }
        match deliver(watcher.claim.on_engine_event.as_ref(), event) {
            Some(delivery) => wait_for_operation_or_abort(delivery, &watcher.abort.signal()).await,
            None => Ok(()),
        }
    }

    pub(super) async fn emit_to(&self, target: &Target, event: EngineStreamEvent) -> Res {
        match target {
            Target::Turn(pending) => self.emit(pending, event).await,
            Target::Goal(watcher) => self.emit_goal(watcher, event).await,
        }
    }

    pub(super) async fn handle_assistant_prefix(&self, session_id: &str, prefix: &DeepSeekAssistantPrefix) -> Res {
        if let Some(subagent) = self.subagent(session_id) {
            return self.handle_subagent_assistant_prefix(&subagent, prefix).await;
        }
        // Only a durable turn's existing claim can own transient presentation.
        // Never infer a new owner from a late, cancelled or replayed attempt.
        let Some(claim) = self.claim_of_turn(session_id, prefix.turn) else { return Ok(()) };
        let Some(target) = self.target_for_claim(session_id, &claim) else { return Ok(()) };
        let Some(shown) = target.transcript().attempt((prefix.turn, prefix.step), &prefix.attempt_id) else { return Ok(()) };
        if let Target::Turn(pending) = &target {
            self.note_turn_activity(pending);
        }
        self.reconcile_assistant_prefix(&target, &shown, &prefix.text, &prefix.reasoning).await
    }

    async fn reconcile_assistant_prefix(&self, target: &Target, shown: &Shown, text: &SharedText, reasoning: &SharedText) -> Res {
        let news = Shown::news(&shown.reasoning.borrow(), reasoning);
        if let Some((suffix, _)) = news {
            if !suffix.is_empty() {
                self.emit_to(target, EngineStreamEvent::Thinking(text_event(suffix, true, target.session_id()))).await?;
            }
            shown.reasoning.replace(reasoning.clone());
        }
        let news = Shown::news(&shown.text.borrow(), text);
        if let Some((suffix, delta)) = news {
            if !suffix.is_empty() {
                if let Target::Turn(pending) = target {
                    pending.show(&suffix, delta);
                }
                self.emit_to(target, EngineStreamEvent::AssistantText(text_event(suffix, delta, target.session_id()))).await?;
            }
            shown.text.replace(text.clone());
        }
        Ok(())
    }

    pub(super) async fn handle_assistant_chunk(&self, pending: &Rc<PendingTurn>, data: &Value) -> Res {
        let (Some((kind, text, chunk)), Some(step)) = (chunk_of(data), step_of(data)) else { return Ok(()) };
        match kind {
            "text-delta" if !text.is_empty() => {
                pending.transcript.chunked.borrow_mut().insert(step);
                pending.show(text, true);
                self.emit(pending, EngineStreamEvent::AssistantText(text_event(text, true, &pending.session_id))).await
            }
            "reasoning-delta" if !text.is_empty() => {
                pending.transcript.reasoning_chunked.borrow_mut().insert(step);
                self.emit(pending, EngineStreamEvent::Thinking(text_event(text, true, &pending.session_id))).await
            }
            "usage" => {
                if let Some(usage) = parse_usage(chunk.prop("usage")) {
                    pending.usage_by_step.borrow_mut().insert(step, usage);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub(super) async fn handle_assistant_message(&self, pending: &Rc<PendingTurn>, data: &Value) -> Res {
        let Some(step) = step_of(data) else { return Ok(()) };
        {
            let mut steps = pending.usage_by_step.borrow_mut();
            let previous = steps.get(&step).cloned();
            if let Some(mut usage) = parse_usage(data.prop("usage")).or_else(|| previous.clone()) {
                // The actual model may differ from the selected one. A final message
                // updates the same step as the streaming usage, never a second charge.
                if let Some(source) = object(data.prop("message").and_then(|message| message.prop("source"))) {
                    usage.source = Some(DeepSeekHarnessModelSelection::read(Some(source)).unwrap_or_default());
                }
                usage.observed_at = previous.map_or(usage.observed_at, |previous| previous.observed_at);
                steps.insert(step, usage);
            }
        }
        let MessageContent { text, reasoning, calls_tools } = MessageContent::of(data);
        // Harness emits user-visible narration as ordinary text alongside a tool
        // call. Keep that text in progress events, but only a complete message with
        // no tool call is eligible to become the canonical final reply.
        let is_final = !text.is_empty() && !calls_tools;
        let target = Target::Turn(pending.clone());
        if let Some(shown) = pending.transcript.shown(step) {
            if is_final {
                pending.final_text.replace(Some(text.clone()));
            }
            self.reconcile_assistant_prefix(&target, &shown, &SharedText::new(text), &SharedText::new(reasoning)).await?;
            shown.complete.set(true);
            return Ok(());
        }
        self.show_missed_reasoning(&target, step, &reasoning).await?;
        if text.is_empty() {
            return Ok(());
        }
        if is_final {
            pending.final_text.replace(Some(text.clone()));
        }
        pending.transcript.prefixes.borrow_mut().insert(step, Shown::finished(&text, &reasoning));
        if pending.transcript.chunked.borrow().contains(&step) {
            return Ok(());
        }
        pending.show(&text, false);
        self.emit(pending, EngineStreamEvent::AssistantText(text_event(text, false, &pending.session_id))).await
    }

    /// Reasoning that no chunk has shown.
    async fn show_missed_reasoning(&self, target: &Target, step: Step, reasoning: &str) -> Res {
        if reasoning.is_empty() || target.transcript().reasoning_chunked.borrow().contains(&step) {
            return Ok(());
        }
        self.emit_to(target, EngineStreamEvent::Thinking(text_event(reasoning, true, target.session_id()))).await
    }

    pub(super) async fn handle_tool_result(&self, pending: &Rc<PendingTurn>, data: &Value) -> Res {
        let results = tool_results(data, &pending.transcript.calls.borrow(), &pending.session_id);
        for event in results {
            let call_id = event.tool_use_id.clone().unwrap_or_default();
            pending.outstanding_calls.borrow_mut().remove(&call_id);
            self.clear_office_tool_timeout(pending, &call_id);
            self.note_turn_activity(pending);
            self.report_tool_result(&Target::Turn(pending.clone()), event).await?;
        }
        Ok(())
    }

    async fn report_tool_result(&self, target: &Target, event: tb_engine_api::ToolResult) -> Res {
        let session_id = target.session_id();
        let failed = event.is_error == Some(true);
        let call_id = event.tool_use_id.clone().unwrap_or_default();
        let call = target.transcript().call(Some(&call_id));
        let is = |name: &str| call.as_ref().is_some_and(|call| call.name == name);
        if failed && is("subagent") {
            self.remove_pending_subagent_call(session_id, &call_id);
        }
        self.emit_to(target, EngineStreamEvent::ToolResult(event)).await?;
        if !failed && is("send_message") {
            let input = call.as_ref().and_then(|call| call.input.as_ref());
            self.maybe_reopen_subagent_from_send_message(session_id, session_id, input, &call_id).await?;
        }
        Ok(())
    }

    pub(super) async fn handle_goal_turn_event(&self, watcher: &Rc<GoalWatcher>, kind: &str, data: &Value) -> Res {
        let target = Target::Goal(watcher.clone());
        match kind {
            "assistant/chunk" => {
                let (Some((kind, text, _)), Some(step)) = (chunk_of(data), step_of(data)) else { return Ok(()) };
                match kind {
                    "text-delta" if !text.is_empty() => {
                        watcher.transcript.chunked.borrow_mut().insert(step);
                        self.emit_goal(watcher, EngineStreamEvent::AssistantText(text_event(text, true, &watcher.session_id))).await
                    }
                    "reasoning-delta" if !text.is_empty() => {
                        watcher.transcript.reasoning_chunked.borrow_mut().insert(step);
                        self.emit_goal(watcher, EngineStreamEvent::Thinking(text_event(text, true, &watcher.session_id))).await
                    }
                    _ => Ok(()),
                }
            }
            "assistant/message" => {
                let Some(step) = step_of(data) else { return Ok(()) };
                let MessageContent { text, reasoning, calls_tools } = MessageContent::of(data);
                if !calls_tools && !trim(&text).is_empty() {
                    watcher.final_text.replace(Some(text.clone()));
                }
                if let Some(shown) = watcher.transcript.shown(step) {
                    self.reconcile_assistant_prefix(&target, &shown, &SharedText::new(text), &SharedText::new(reasoning)).await?;
                    shown.complete.set(true);
                    return Ok(());
                }
                self.show_missed_reasoning(&target, step, &reasoning).await?;
                watcher.transcript.prefixes.borrow_mut().insert(step, Shown::finished(&text, &reasoning));
                if text.is_empty() || watcher.transcript.chunked.borrow().contains(&step) {
                    return Ok(());
                }
                self.emit_goal(watcher, EngineStreamEvent::AssistantText(text_event(text, false, &watcher.session_id))).await
            }
            "tool/result" => {
                let results = tool_results(data, &watcher.transcript.calls.borrow(), &watcher.session_id);
                for event in results {
                    self.report_tool_result(&target, event).await?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}
