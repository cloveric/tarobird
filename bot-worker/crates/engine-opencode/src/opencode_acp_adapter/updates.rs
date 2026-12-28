//! `session/update`: the parent session's text, tools, plan, goal, usage and
//! what it says of its own accord after a turn has ended.
use std::collections::HashSet;
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, Origin, PlanItem, ResultEvent, TaskNotification, TextEvent, ToolUse};
use tb_js::json::ValueExt;
use tb_js::string::{head16, trim};
use tb_js::time::now_ms;
use tb_js::timer::set_timeout;
use tb_js::{Value, re};
use tb_state::session_usage::RecordResult;

use super::parse::{
    extract_base_message_id, extract_child_session_id_from_parent_tool, extract_child_session_meta, extract_subagent_label, extract_text_from_content,
    extract_tool_result_payload, is_background_subagent_launch, is_subagent_tool_name, map_child_terminal_status, map_plan_status, normalize_config_options,
    text_chunk,
};
use super::subagents::{EnsureSubagent, add_bounded};
use super::types::{GoalState, PendingSubagentTool, SubagentStatus, ToolState, Turn, Wake, Worker};
use super::{MAX_FINISHED_TOOLS_PER_WORKER, MAX_NATIVE_COMMANDS, OpenCodeAcpAdapter};
use crate::js_values::non_empty_string;

impl Worker {
    /// Takes over the options an answer or update lists. An answer without any
    /// confirms only the one that was `set`.
    pub fn apply_config_options_update(&self, raw_options: Option<&Value>, set: Option<(&str, &str)>) {
        let next = normalize_config_options(raw_options);
        let mut options = self.config_options.borrow_mut();
        if !next.is_empty() {
            *options = next;
        } else if let Some((id, value)) = set {
            for option in options.iter_mut().filter(|option| option.id == id) {
                option.current_value = Some(value.to_owned());
            }
        }
    }

    pub fn retire_tool(&self, id: &str) {
        self.tools.borrow_mut().shift_remove(id);
        add_bounded(&mut self.finished_tools.borrow_mut(), id, MAX_FINISHED_TOOLS_PER_WORKER);
    }

    pub fn set_goal(&self, goal: Option<GoalState>) {
        *self.goal.borrow_mut() = goal;
        self.goal_known.set(true);
    }

    fn update_goal(&self, raw: &Value) {
        if raw.is_null() {
            self.set_goal(None);
        } else if let Some(objective) = raw.str_prop("objective") {
            let finite = |key: &str| raw.f64_prop(key).filter(|value| value.is_finite());
            self.set_goal(Some(GoalState {
                id: raw.str_prop("id").map(str::to_owned),
                objective: objective.to_owned(),
                status: raw.str_prop("status").unwrap_or("active").to_owned(),
                reason: raw.str_prop("reason").filter(|reason| !reason.is_empty()).map(str::to_owned),
                rounds: finite("rounds"),
                max_rounds: finite("maxRounds"),
            }));
        }
    }
}

fn delta(worker: &Worker, text: &str) -> TextEvent {
    TextEvent { text: text.to_owned(), delta: true, session_id: worker.session() }
}

impl OpenCodeAcpAdapter {
    fn record_usage_update(&self, worker: &Rc<Worker>, turn: Option<&Rc<Turn>>, update: &Value) {
        let finite = |value: Option<f64>| value.filter(|value| value.is_finite());
        let (used, size) = (finite(update.f64_prop("used")), finite(update.f64_prop("size")));
        if let (Some(used), Some(size)) = (used, size)
            && size > 0.0
        {
            worker.context_usage.set(Some((used as u64, size as u64)));
        }
        let cost = update.prop("cost").filter(|cost| cost.str_prop("currency") == Some("USD"));
        let amount = cost.and_then(|cost| cost.prop("amount")).filter(|v| v.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0)).cloned();
        let (Some(turn), Some(session_id), Some(amount)) = (turn, worker.session(), amount) else { return };
        // The amount is what the whole session has cost, in every process it ever had.
        // What work between two turns has cost comes with the next turn.
        if turn.done.get() || turn.cost_taken.get() {
            return;
        }
        let (usage, worker, owner) = (self.0.session_usage.clone(), worker.clone(), turn.clone());
        let previous = turn.last_cost_update.borrow_mut().take();
        let update = tb_js::Promise::start(async move {
            let result = RecordResult {
                session_id: &session_id,
                workspace: None,
                total_cost_usd: Some(&amount),
                result_id: None,
                fresh_ledger: worker.fresh_cost_ledger.get(),
            };
            let recorded = usage.record_result(result).await;
            if recorded.baseline_saved {
                worker.fresh_cost_ledger.set(false);
            }
            if let Some(cost) = recorded.cost_usd {
                owner.cost_usd.set(Some(owner.cost_usd.get().unwrap_or(0.0) + cost));
            }
            // Every update entered the baseline store immediately, with its
            // own I/O deadline. The final receipt waits only for this turn.
            if let Some(previous) = previous {
                previous.await?;
            }
            Ok(())
        });
        *turn.last_cost_update.borrow_mut() = Some(update);
    }

    fn receive_commands(&self, update: &Value) {
        let mut commands = Vec::new();
        for item in update.arr_prop("availableCommands").into_iter().flatten() {
            let Some(name) = item.str_prop("name").map(trim).filter(|name| re!(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,63}$").test(name)) else {
                continue;
            };
            let description = head16(trim(item.str_prop("description").unwrap_or_default()), 240);
            commands.push((name.to_owned(), description.to_owned()));
            if commands.len() >= MAX_NATIVE_COMMANDS {
                break;
            }
        }
        *self.0.cached_commands.borrow_mut() = commands;
        self.0.received_commands.set(true);
    }

    pub(super) fn handle_update(&self, worker: &Rc<Worker>, notification: &Value) {
        worker.touch();
        let Some(update) = notification.prop("update") else { return };
        let kind = update.str_prop("sessionUpdate").unwrap_or_default();

        if kind == "available_commands_update" {
            self.receive_commands(update);
            return;
        }

        // Ignore session notifications (such as session/load history replay) until the worker is bound to a session.
        let Some(session_id) = worker.session() else { return };
        worker.track_background_shell(update);

        // Child-session updates carry `_meta["opencode/child-session"]`, `_meta["opencode/childSessionId"]`,
        // or a distinct `sessionId`. Route them into first-class `type: "scoped"` subagent streams both
        // during an active turn and after the turn finishes, without ever mutating parent state or trackWake.
        let notified = notification.str_prop("sessionId").unwrap_or_default();
        if let Some(child) = extract_child_session_meta(Some(&session_id), notified, update) {
            if let Some(turn) = worker.active_turn() {
                self.reset_inactivity_watchdog(worker, &turn);
            }
            self.handle_child_update(worker, kind, update, &child);
            return;
        }

        let meta = update.prop("_meta");
        match kind {
            "config_option_update" => {
                worker.apply_config_options_update(update.prop("configOptions"), None);
                return;
            }
            "current_mode_update" => return,
            "session_info_update" => {
                if let Some(goal) = meta.and_then(|meta| meta.prop("opencode/goal"))
                    && worker.accept_goal(goal)
                {
                    worker.update_goal(goal);
                    worker.observe_goal();
                }
                // Compaction summarizes away the prompt that carried <system_instructions>; send them again next prompt.
                if compaction_status(meta) == Some("completed") {
                    *worker.applied_instructions.borrow_mut() = None;
                }
            }
            _ => {}
        }

        let Some(turn) = worker.active_turn() else {
            if kind == "usage_update" {
                self.record_usage_update(worker, None, update);
            }
            self.track_wake(worker, kind, update);
            return;
        };
        self.reset_inactivity_watchdog(worker, &turn);

        match kind {
            "agent_message_chunk" | "agent_thought_chunk" => {
                if let Some(id) = extract_base_message_id(update.prop("messageId")) {
                    if turn.last_parent_message_id.borrow().as_deref() != Some(id) {
                        *turn.last_parent_message_id.borrow_mut() = Some(id.to_owned());
                    }
                    worker.mark_parent_progressed_for_subagents(&turn, id);
                }
                let Some(text) = text_chunk(update) else { return };
                if kind == "agent_thought_chunk" {
                    turn.emit(EngineStreamEvent::Thinking(delta(worker, text)));
                    return;
                }
                turn.text.borrow_mut().push_str(text);
                if let Some(on_progress) = &turn.on_progress {
                    // Shared, not copied: a long answer would cost its whole length per
                    // chunk. Only the line above ever changes the text, and it runs for
                    // the next notification at the earliest, not from inside a callback.
                    on_progress(&turn.text.borrow());
                }
                turn.emit(EngineStreamEvent::AssistantText(delta(worker, text)));
            }
            "usage_update" => self.record_usage_update(worker, Some(&turn), update),
            "session_info_update" => {
                if let Some(status) = compaction_status(meta).filter(|status| matches!(*status, "started" | "completed" | "failed")) {
                    let message_id = meta.and_then(|meta| meta.prop("opencode/compaction")?.str_prop("messageId"));
                    let id = message_id.filter(|id| !id.is_empty()).map_or_else(|| format!("compact-{}", head16(&tb_js::hash::uuid(), 8)), str::to_owned);
                    turn.emit(EngineStreamEvent::ContextCompaction {
                        id,
                        status: status.to_owned(),
                        checkpoint: None,
                        duration_ms: None,
                        session_id: worker.session(),
                    });
                }
            }
            "plan" => {
                let entries = update.arr_prop("entries").into_iter().flatten();
                let todos: Vec<PlanItem> = entries
                    .filter_map(|entry| {
                        let content = non_empty_string(entry.prop("content"))?.to_owned();
                        Some(PlanItem { content, status: map_plan_status(entry.prop("status")) })
                    })
                    .collect();
                if !todos.is_empty() {
                    turn.emit(EngineStreamEvent::PlanUpdate { todos, continuation: false, session_id: worker.session() });
                }
            }
            "tool_call" | "tool_call_update" => handle_tool_update(worker, &turn, update),
            _ => {}
        }
    }

    pub(super) fn track_wake(&self, worker: &Rc<Worker>, kind: &str, update: &Value) {
        if worker.session().is_none() || worker.removed.get() || worker.is_closing() {
            return;
        }
        let is_tool = matches!(kind, "tool_call" | "tool_call_update");
        if !is_tool && !matches!(kind, "agent_message_chunk" | "agent_thought_chunk" | "usage_update") {
            return;
        }
        if kind == "usage_update" && worker.wake.borrow().is_none() {
            return;
        }
        let id = update.str_prop("toolCallId");
        if is_tool && id.is_some_and(|id| worker.finished_tools.borrow().contains(id)) {
            return;
        }
        if worker.wake.borrow().is_none() {
            *worker.wake.borrow_mut() = Some(Wake {
                text: String::new(),
                open_tools: HashSet::new(),
                timer: None,
                owner: worker.last_turn_handler.borrow().clone(),
                started_at: now_ms(),
                launched_subagents: HashSet::new(),
            });
        }
        // Cleared here, set again below unless a tool of the wake is still open.
        drop(worker.wake.borrow_mut().as_mut().and_then(|wake| wake.timer.take()));
        let id = id.filter(|id| !id.is_empty());
        let finished = matches!(update.str_prop("status"), Some("completed" | "failed"));
        if is_tool {
            track_wake_launch(worker, kind, id, finished, update);
        }
        let mut wake = worker.wake.borrow_mut();
        let Some(wake) = wake.as_mut() else { return };
        match kind {
            "agent_message_chunk" => wake.text.push_str(text_chunk(update).unwrap_or_default()),
            "usage_update" => wake.open_tools.clear(),
            _ => match id {
                Some(id) if finished => {
                    wake.open_tools.remove(id);
                    worker.remove_pending_subagent_tool(id);
                }
                Some(id) if kind == "tool_call" => {
                    wake.open_tools.insert(id.to_owned());
                }
                _ => {}
            },
        }
        // Any update can cancel the previous timer, even a thought after the last
        // text chunk. Retire quiet tool-only wakes too, without emitting empty text.
        if !wake.open_tools.is_empty() {
            return;
        }
        let quiet_ms = if kind == "usage_update" { self.0.wake_quiet_ms.min(500) } else { self.0.wake_quiet_ms.max(100) };
        let owner = worker.clone();
        wake.timer = Some(set_timeout(quiet_ms, move || owner.flush_wake()));
    }
}

fn compaction_status(meta: Option<&Value>) -> Option<&str> {
    meta?.prop("opencode/compaction")?.str_prop("status")
}

/// A tool call after the turn that may start or continue a sub-agent.
fn track_wake_launch(worker: &Rc<Worker>, kind: &str, id: Option<&str>, finished: bool, update: &Value) {
    let title = non_empty_string(update.prop("title"));
    let tool_name = non_empty_string(update.prop("name")).or(title);
    let text_output = extract_text_from_content(update.prop("content"));
    let raw_input = update.get("rawInput");
    let status = update.str_prop("status");
    let tool = ToolState { raw_input: raw_input.cloned(), last_output: Some(text_output.clone()).filter(|text| !text.is_empty()), ..ToolState::default() };
    let session_id = worker.session();
    let child_id = extract_child_session_id_from_parent_tool(session_id.as_deref(), &tool, update, &text_output);
    let label = extract_subagent_label(raw_input, title);
    let delegate = is_subagent_tool_name(tool_name);
    let Some(child_id) = child_id else {
        if let Some(id) = id.filter(|_| delegate && status == Some("in_progress")) {
            worker.add_pending_subagent_tool(PendingSubagentTool {
                tool_call_id: id.to_owned(),
                label,
                raw_input: raw_input.cloned(),
                background: true,
                turn: None,
            });
        }
        return;
    };
    let known = id.is_some_and(|id| worker.pending_subagent_tools.borrow().contains_key(id));
    if !delegate && !known && !is_background_subagent_launch(raw_input, update, &text_output) {
        return;
    }
    let pending = id.and_then(|id| worker.remove_pending_subagent_tool(id));
    let child = worker.subagent(&child_id);
    let (started, owner) = {
        let mut wake = worker.wake.borrow_mut();
        let Some(wake) = wake.as_mut() else { return };
        wake.launched_subagents.insert(child_id.clone());
        let open = id.is_some_and(|id| wake.open_tools.contains(id));
        (kind == "tool_call" || status == Some("in_progress") || pending.is_some() || open, wake.owner.clone())
    };
    if child.is_some_and(|child| child.state.borrow().stopped_launch(id, started)) {
        return;
    }
    let sub = worker.ensure_subagent(
        &child_id,
        EnsureSubagent {
            parent_tool_call_id: id.map(str::to_owned),
            label: label.or_else(|| pending?.label),
            background: true,
            owner: owner.or_else(|| worker.last_turn_handler.borrow().clone()),
            reopen: status != Some("failed"),
            ..EnsureSubagent::default()
        },
    );
    sub.state.borrow_mut().track_resume(id, finished);
    if status == Some("failed") {
        worker.finish_subagent(&sub, SubagentStatus::Error);
    }
}

impl Worker {
    /// Deliver autonomous post-turn output (e.g. completed background subagents or /goal rounds)
    /// as a follow-up task_notification rather than dropping it silently.
    pub fn flush_wake(self: &Rc<Self>) {
        let Some(wake) = self.wake.borrow_mut().take() else { return };
        drop(wake.timer);
        if self.removed.get() || self.is_closing() {
            return;
        }
        let text = trim(&wake.text).to_owned();
        let handler = wake.owner.or_else(|| self.last_turn_handler.borrow().clone());
        let (Some(handler), Some(session_id)) = (handler, self.session()) else { return };
        if text.is_empty() {
            return;
        }

        // OpenCode v2.5.1 delivers background subagent completion by waking the parent session
        // autonomously without emitting a separate child idle frame. Seal an unambiguously
        // completed background subagent so its scoped card & /tasks status settle cleanly.
        let goal_active = self.goal.borrow().as_ref().is_some_and(|goal| goal.status == "active");
        if !goal_active && !self.tells_child_status() {
            let mut candidates = self.all_subagents();
            candidates.retain(|sub| {
                let state = sub.state.borrow();
                state.background
                    && state.running()
                    && !wake.launched_subagents.contains(&sub.child_session_id)
                    && state.started_at <= wake.started_at
                    && state.last_child_update_at <= wake.started_at
            });
            // Of several, seal the ones the wake names and every one with no open child tool. OpenCode sends no
            // idle frame for them, so leaving them "running" would hold hasPendingNativeWork() true
            // forever (blocking drain and idle reaping). One still inside a child tool stays open.
            let only = candidates.len() == 1;
            for sub in candidates {
                let done = only || text.contains(&sub.child_session_id) || sub.state.borrow().tools.is_empty();
                if done {
                    self.finish_subagent(&sub, SubagentStatus::Done);
                }
            }
        }

        // Delivery is best-effort here.
        drop(handler(EngineStreamEvent::TaskNotification(Box::new(TaskNotification {
            text,
            session_id: Some(session_id),
            status: Some("completed".to_owned()),
            origin: Some(Origin::Bound),
            ..TaskNotification::default()
        }))));
    }
}

fn handle_tool_update(worker: &Rc<Worker>, turn: &Rc<Turn>, update: &Value) {
    let Some(id) = update.str_prop("toolCallId").filter(|id| !id.is_empty()) else { return };
    if worker.finished_tools.borrow().contains(id) {
        return;
    }
    turn.tool_seen.set(true);

    // Nothing below asks for the call's record before it is put back or retired.
    let known = worker.tools.borrow_mut().get_mut(id).map(std::mem::take);
    let started = known.is_some() || update.str_prop("sessionUpdate") == Some("tool_call") || update.str_prop("status") == Some("in_progress");
    let mut tool = known.unwrap_or_else(|| ToolState::first_seen(update));
    tool.merge(update);
    let text_output = tool.merge_content(update);

    let session_id = worker.session();
    let delegate = is_subagent_tool_name(Some(&tool.name));
    let child_session_id = delegate.then(|| extract_child_session_id_from_parent_tool(session_id.as_deref(), &tool, update, &text_output)).flatten();
    let label = delegate.then(|| extract_subagent_label(tool.raw_input.as_ref(), tool.title.as_deref())).flatten();
    let background = delegate && is_background_subagent_launch(tool.raw_input.as_ref(), update, &text_output);

    // OpenCode emits an initial `pending` tool_call stub (often with only `{ cwd }` or `{}`),
    // followed by `in_progress` carrying the real command/args/title. Wait until the call leaves
    // `pending` before emitting `tool_use` so the run card shows real tool inputs.
    if tool.announce() {
        turn.emit(EngineStreamEvent::ToolUse(ToolUse {
            tool_name: tool.name.clone(),
            tool_input: tool.shown_input(),
            tool_use_id: Some(id.to_owned()),
            session_id: session_id.clone(),
        }));
    }

    // Legacy launches report task_id first and supply the authoritative
    // child session ID only in the receipt, sometimes in a different turn.
    let stopped = child_session_id.as_deref().is_some_and(|child_id| {
        let resumed = || {
            let pending = worker.pending_subagent_tools.borrow();
            pending.get(id).and_then(|tool| tool.raw_input.as_ref()?.str_prop("task_id")) == Some(child_id)
        };
        let observed = started || resumed();
        worker.subagent(child_id).is_some_and(|sub| sub.state.borrow().stopped_launch(Some(id), observed))
    });
    if delegate && !stopped && tool.status != "pending" {
        if let Some(child_id) = &child_session_id {
            worker.remove_pending_subagent_tool(id);
            let sub = worker.ensure_subagent(
                child_id,
                EnsureSubagent {
                    parent_tool_call_id: Some(id.to_owned()),
                    label,
                    background,
                    turn: Some(turn.clone()),
                    owner: turn.on_engine_event.clone(),
                    reopen: tool.status == "in_progress" || (tool.status == "completed" && background),
                    ..EnsureSubagent::default()
                },
            );
            sub.state.borrow_mut().track_resume(Some(id), tool.finished());
        } else if tool.status == "in_progress" && !worker.subagent_by_parent_tool_id.borrow().contains_key(id) {
            worker.add_pending_subagent_tool(PendingSubagentTool {
                tool_call_id: id.to_owned(),
                label,
                raw_input: tool.raw_input.clone(),
                background,
                turn: Some(turn.clone()),
            });
        }
    }

    if !tool.conclude() {
        worker.tools.borrow_mut().insert(id.to_owned(), tool);
        return;
    }
    let mut result = extract_tool_result_payload(id, &tool, update);
    result.session_id = session_id;
    turn.emit(EngineStreamEvent::ToolResult(result));

    if delegate {
        worker.remove_pending_subagent_tool(id);
        let linked = child_session_id.and_then(|child_id| worker.subagent(&child_id)).or_else(|| worker.subagent_by_parent_tool_id.borrow().get(id).cloned());
        if let Some(linked) = linked.filter(|linked| !stopped && !linked.state.borrow().closed) {
            if tool.status == "failed" {
                worker.finish_subagent(&linked, SubagentStatus::Error);
            } else if background {
                let mut state = linked.state.borrow_mut();
                state.background = true;
                state.detached = true;
            } else {
                let metadata = update.prop("rawOutput").and_then(|output| output.prop("metadata"));
                let status = map_child_terminal_status(non_empty_string(metadata.and_then(|metadata| metadata.prop("status"))));
                worker.finish_subagent(&linked, status.unwrap_or(SubagentStatus::Done));
            }
        }
    }
    worker.retire_tool(id);
}

/// The last event of a turn.
pub fn result_event(text: String, session_id: String) -> EngineStreamEvent {
    EngineStreamEvent::Result(ResultEvent { text, session_id: Some(session_id), foreground_task_ids: None })
}
