//! session/update: what agy streams during a turn, and what it still says
//! after one.
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, Origin, PlanItem, TaskNotification, TextEvent, ToolUse};
use tb_js::json::{ValueExt, stringify};
use tb_js::string::{head16, trim};
use tb_js::{Value, obj, re, timer};

use super::Adapter;
use super::parse::{is_explicit_background_tool, read_select_options};
use super::types::{Swarm, ToolStatus, Turn, Wake, Worker};
use crate::antigravity_swarm::{AcpSwarmState, apply_swarm_acp_update, extract_worker_attribution, is_swarm_tool_name};
use crate::antigravity_task_plan::parse_acp_plan_summary;
use crate::values::as_record;

const MAX_NATIVE_COMMANDS: usize = 500;
const MAX_FINISHED_TOOLS_PER_WORKER: usize = 512;

/// A plan as the App shows it.
pub struct ShownPlan {
    pub todos: Vec<PlanItem>,
    /// Total and completed, only when the list was cut.
    pub truncated: Option<(usize, usize)>,
}

fn text_content(update: &Value) -> Option<&str> {
    as_record(update.prop("content")).filter(|content| content.str_prop("type") == Some("text"))?.str_prop("text").filter(|text| !text.is_empty())
}

fn attribution(update: &Value, tracked: Option<&str>) -> Option<String> {
    extract_worker_attribution(update.prop("_meta"), Some(update), tracked)
}

impl Adapter {
    pub fn handle_update(self: &Rc<Self>, worker: &Rc<Worker>, notification: &Value) {
        let Some(session_id) = worker.session_id.get().filter(|id| !worker.removed.get() && notification.str_prop("sessionId") == Some(id)) else { return };
        let Some(update) = as_record(notification.prop("update")) else { return };
        let kind = update.str_prop("sessionUpdate").unwrap_or_default();
        let turn = worker.turn.get();
        let turn = turn.as_ref();
        let is_tool = matches!(kind, "tool_call" | "tool_call_update");
        if let Some(id) = update.str_prop("messageId").filter(|_| matches!(kind, "agent_message_chunk" | "agent_thought_chunk")) {
            if worker.stopped_message_id.get().as_deref() == Some(id) {
                return;
            }
            if let Some(turn) = turn {
                turn.message_id.set(Some(id.to_owned()));
            }
        }
        let usage_changed = self.keep_session_state(worker, turn, kind, update);
        let mut made_progress = false;
        if is_tool {
            // Ignore stale calls before both activity tracking and idle wake tracking.
            // Otherwise a late "in_progress" can reopen a finished tool indefinitely.
            if let Some(id) = update.str_prop("toolCallId").filter(|id| !worker.tools.borrow().contains_key(*id)) {
                let has_status = update.str_prop("status").and_then(ToolStatus::from_name).is_some();
                if (turn.is_none() && kind == "tool_call_update" && !has_status) || worker.finished_tools.borrow().contains(id) {
                    return;
                }
            }
            if self.track_tool(worker, update, turn)
                && let Some(turn) = turn
            {
                turn.stepped();
                made_progress = true;
            }
        }
        self.keep_swarm(worker, turn, kind, update);
        if kind == "usage_update" && turn.is_none_or(|turn| turn.saw_step_since_usage.get() && usage_changed) {
            // During an active turn, only promote tools carrying explicit async/background/delegation evidence
            // so a plain foreground tool followed by the turn's first usage_update never pauses inactivity.
            for tool in worker.tools.borrow().values() {
                let mut tool = tool.borrow_mut();
                if tool.status.is_open() && (turn.is_none() || is_explicit_background_tool(&tool)) {
                    tool.background = true;
                }
            }
            if let Some(turn) = turn {
                turn.saw_step_since_usage.set(false);
                if turn.has_async_subagent.get() {
                    turn.awaiting_reactive_wake.set(true);
                }
            }
        }
        if turn.is_none() {
            worker.last_activity_at.set(self.now());
            self.track_wake(worker, kind, update);
        }
        if is_tool && matches!(update.str_prop("status"), Some("completed" | "failed")) {
            forget_finished_tool(worker, update.str_prop("toolCallId").unwrap_or_default());
        }
        let Some(turn) = turn else { return };
        match kind {
            "agent_message_chunk" => {
                turn.saw_activity.set(true);
                if let Some(text) = text_content(update) {
                    turn.text.borrow_mut().push_str(text);
                    if let Some(on_progress) = &turn.on_progress {
                        // Only this function adds to the text, and nothing calls it from there.
                        on_progress(&turn.text.borrow());
                    }
                    self.emit(turn, EngineStreamEvent::AssistantText(TextEvent { text: text.to_owned(), delta: true, session_id: Some(session_id) }));
                    made_progress |= !trim(text).is_empty();
                }
            }
            "agent_thought_chunk" => {
                turn.saw_activity.set(true);
                if let Some(text) = text_content(update) {
                    self.emit(turn, EngineStreamEvent::Thinking(TextEvent { text: text.to_owned(), delta: true, session_id: Some(session_id) }));
                    made_progress |= !trim(text).is_empty();
                }
            }
            "plan" => {
                turn.saw_activity.set(true);
                let plan = parse_acp_plan_summary(update.prop("entries"));
                if !plan.todos.is_empty() {
                    let truncated = plan.truncated.then_some((plan.total, plan.completed));
                    made_progress |= self.emit_plan(turn, &session_id, ShownPlan { todos: plan.todos, truncated });
                }
            }
            _ => {}
        }
        // Only verifiable turn progress resets the inactivity countdown; non-progress
        // notifications (e.g. heartbeats or unchanged status) only sync wait pauses.
        if made_progress {
            turn.stepped();
            self.mark_turn_progress(worker, turn);
        } else {
            self.sync_turn_watchdog(turn, false);
        }
    }

    /// Usage, mode, options and commands. Whether the context usage is another one than before.
    fn keep_session_state(&self, worker: &Worker, turn: Option<&Rc<Turn>>, kind: &str, update: &Value) -> bool {
        match kind {
            "usage_update" => {
                if let Some(turn) = turn {
                    turn.saw_activity.set(true);
                }
                if let (Some(used), Some(size)) = (update.f64_prop("used"), update.f64_prop("size")) {
                    let usage = Some((used, size));
                    let previous = match turn {
                        Some(turn) => turn.last_usage.replace(usage),
                        None => worker.context_usage.get(),
                    };
                    worker.context_usage.set(usage);
                    return previous != usage;
                }
            }
            "current_mode_update" => {
                if let Some(mode) = update.str_prop("currentModeId") {
                    worker.current_mode_id.set(Some(mode.to_owned()));
                    if mode == "default" {
                        worker.plan_mode_requested.set(false);
                    }
                }
            }
            "config_option_update" => {
                let next = read_select_options(update.prop("configOptions"));
                if !next.is_empty() {
                    *worker.config_options.borrow_mut() = next;
                }
            }
            "available_commands_update" => {
                if let Some(commands) = update.arr_prop("availableCommands") {
                    let known = commands.iter().filter_map(|command| {
                        let name = command.str_prop("name").filter(|name| re!(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,63}$").test(name))?;
                        Some((name.to_owned(), head16(command.str_prop("description").unwrap_or_default(), 300).to_owned()))
                    });
                    *self.commands.borrow_mut() = known.take(MAX_NATIVE_COMMANDS).collect();
                    self.commands_received.resolve(());
                }
            }
            _ => {}
        }
        false
    }

    fn keep_swarm(&self, worker: &Rc<Worker>, turn: Option<&Rc<Turn>>, kind: &str, update: &Value) {
        let is_swarm_tool = is_swarm_tool_name(update.str_prop("name"));
        let is_read_only_query = || {
            let action = as_record(update.prop("rawInput")).and_then(|input| input.str_prop("action"));
            action.is_some_and(|action| matches!(trim(action).to_lowercase().as_str(), "status" | "models"))
        };
        let is_swarm_kind = kind.starts_with("swarm");
        if worker.swarm_has_ended() {
            return;
        }
        if is_swarm_kind || (is_swarm_tool && !is_read_only_query()) {
            let now = self.now();
            if worker.swarm.borrow().is_none() {
                let status = trim(update.str_prop("status").unwrap_or_default()).to_lowercase();
                let is_over = is_swarm_kind && matches!(status.as_str(), "done" | "completed" | "stopped" | "killed" | "finished");
                let state = AcpSwarmState { active: !is_over, started_at: now, updated_at: now, ..AcpSwarmState::default() };
                worker.swarm.replace(Some(Swarm { state, owner_turn: turn.cloned() }));
            }
            if let Some(swarm) = &mut *worker.swarm.borrow_mut() {
                apply_swarm_acp_update(&mut swarm.state, update, now, false);
            }
            return self.sync_swarm_ceiling_timer(worker);
        }
        if !worker.swarm_is_running() {
            return;
        }
        let tool_call_id = update.str_prop("toolCallId");
        let tracked = tool_call_id.and_then(|id| worker.tool(id)).and_then(|tool| tool.borrow().worker_name.clone());
        let Some(attributed) = attribution(update, tracked.as_deref()) else { return };
        let key = attributed.to_lowercase();
        let has_other_open_worker_tools = worker.tools.borrow().values().any(|tool| {
            let tool = tool.borrow();
            Some(tool.id.as_str()) != tool_call_id && tool.status.is_open() && tool.worker_name.as_ref().is_some_and(|name| name.to_lowercase() == key)
        });
        let named = tracked.filter(|_| attribution(update, None).is_none()).map(|name| {
            let mut update = update.clone();
            let mut meta = as_record(update.prop("_meta")).and_then(Value::as_object).cloned().unwrap_or_default();
            meta.insert("workerName".to_owned(), name.into());
            update["_meta"] = meta.into();
            update
        });
        if let Some(swarm) = &mut *worker.swarm.borrow_mut() {
            apply_swarm_acp_update(&mut swarm.state, named.as_ref().unwrap_or(update), self.now(), has_other_open_worker_tools);
        }
    }

    /// Whether the plan is another one than the last one shown.
    pub fn emit_plan(&self, turn: &Turn, session_id: &str, plan: ShownPlan) -> bool {
        let todos = serde_json::to_value(&plan.todos).unwrap_or_default();
        let tool_input = obj! {
            "todos": todos,
            "total" ?: plan.truncated.map(|(total, _)| total),
            "completed" ?: plan.truncated.map(|(_, completed)| completed),
            "truncated" ?: plan.truncated.map(|_| true),
        };
        let serialized = stringify(&tool_input);
        if turn.last_plan_json.is(&serialized) {
            return false;
        }
        turn.last_plan_json.set(Some(serialized));
        self.emit(
            turn,
            EngineStreamEvent::ToolUse(ToolUse {
                tool_name: "TodoWrite".to_owned(),
                tool_input: Some(tool_input),
                tool_use_id: Some(format!("agy-task-plan:{session_id}")),
                session_id: Some(session_id.to_owned()),
            }),
        );
        true
    }

    fn track_wake(self: &Rc<Self>, worker: &Rc<Worker>, kind: &str, update: &Value) {
        let is_tool = matches!(kind, "tool_call" | "tool_call_update");
        let is_usage = kind == "usage_update";
        if worker.swarm_has_ended() || !(is_tool || is_usage || matches!(kind, "agent_message_chunk" | "agent_thought_chunk")) {
            return;
        }
        if is_usage && worker.wake.borrow().is_none() {
            return;
        }
        let swarm_owner = worker.swarm.borrow().as_ref().and_then(|swarm| swarm.owner_turn.as_ref()?.on_engine_event.clone());
        let mut wake = worker.wake.borrow_mut();
        let wake = wake.get_or_insert_with(Wake::default);
        wake.owner = wake.owner.take().or(swarm_owner);
        wake.timer = None;
        let tool_id = update.str_prop("toolCallId").filter(|id| is_tool && !id.is_empty());
        let status = update.str_prop("status").and_then(ToolStatus::from_name);
        match tool_id {
            _ if kind == "agent_message_chunk" => wake.text.push_str(text_content(update).unwrap_or_default()),
            Some(id) if matches!(status, Some(ToolStatus::Completed | ToolStatus::Failed)) => {
                wake.open_tools.remove(id);
                let owner = || worker.tool(id)?.borrow().turn.as_ref()?.on_engine_event.clone();
                wake.owner = wake.owner.take().or_else(owner);
            }
            Some(id) if kind == "tool_call" || status.is_some_and(ToolStatus::is_open) => _ = wake.open_tools.insert(id.to_owned()),
            _ if is_usage => wake.open_tools.clear(),
            _ => {}
        }
        // A silent terminal update may be the last signal. Keep its owner for a
        // trailing reply, but do not let an empty wake block idle restart forever.
        // An intervening chunk must rearm an existing timer, never just erase it.
        if !wake.open_tools.is_empty() {
            return;
        }
        let quiet_ms = if is_usage { self.wake_quiet_ms } else { (self.wake_quiet_ms * 2).max(200) };
        let (adapter, quiet) = (Rc::downgrade(self), Rc::downgrade(worker));
        wake.timer = Some(timer::set_timeout(quiet_ms, move || {
            if let (Some(adapter), Some(worker)) = (adapter.upgrade(), quiet.upgrade()) {
                adapter.flush_wake(&worker);
            }
        }));
    }

    /// Hand an idle wake-up to the App as a follow-up message; it is never dropped silently.
    pub fn flush_wake(&self, worker: &Worker) {
        let Some(wake) = worker.wake.take() else { return };
        if worker.swarm_has_ended() {
            return;
        }
        let origin = if wake.owner.is_some() { Origin::Bound } else { Origin::Unattributed };
        let text = trim(&wake.text);
        let Some(handler) = wake.owner.clone().or_else(|| worker.last_turn_handler.get()).filter(|_| !text.is_empty()) else { return };
        let Some(session_id) = worker.session_id.get() else { return };
        // Delivery is best-effort here; the Host ledgers it.
        handler(EngineStreamEvent::TaskNotification(Box::new(TaskNotification {
            text: text.to_owned(),
            session_id: Some(session_id),
            status: Some("completed".to_owned()),
            origin: Some(origin),
            ..TaskNotification::default()
        })));
    }
}

/// A finished call is no longer active: retain only its bounded toolCallId so duplicate/late
/// updates cannot recreate it, re-emit tool_result, or extend inactivity without retaining output payloads.
fn forget_finished_tool(worker: &Worker, id: &str) {
    let finished = worker.tools.borrow_mut().shift_remove(id);
    if finished.is_none() {
        return;
    }
    let mut known = worker.finished_tools.borrow_mut();
    known.shift_remove(id);
    known.insert(id.to_owned());
    while known.len() > MAX_FINISHED_TOOLS_PER_WORKER {
        known.shift_remove_index(0);
    }
}
