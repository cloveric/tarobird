//! `src/codex/claude-task-list.ts`
use std::cell::{Cell, RefCell};

use indexmap::IndexMap;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{Value, obj};

/// Claude's checklist tools that name one task at a time. People see them as the
/// one list that TodoWrite writes, never as steps of their own.
const TASK_TOOLS: [&str; 4] = ["TaskCreate", "TaskUpdate", "TaskList", "TaskGet"];

struct Task {
    content: String,
    status: String,
    active_form: Option<String>,
}

struct Call {
    name: String,
    input: Value,
}

/// What a tool result means for the checklist.
pub enum Checklist {
    /// The result belongs to another tool.
    NotOurs,
    /// There is none to show.
    None,
    /// The `TodoWrite` input for the list as it is now.
    Shown(Value),
}

/// The tasks of one Claude process. They outlive a turn: a later turn updates
/// by number what an earlier one created.
#[derive(Default)]
pub struct ClaudeTaskList {
    tasks: RefCell<IndexMap<String, Task>>,
    calls: RefCell<IndexMap<String, Call>>,
    turn: Cell<Option<u64>>,
}

fn filled(fields: &Value, key: &str) -> Option<String> {
    fields.str_prop(key).filter(|text| !trim(text).is_empty()).map(str::to_owned)
}

/// Task numbers are text on the wire; a model may write a number.
fn number(fields: &Value, key: &str) -> Option<String> {
    match fields.prop(key)? {
        Value::String(id) => Some(id.clone()),
        id => Some(id.to_string()),
    }
}

impl ClaudeTaskList {
    /// False when the call must stay a step: another tool, or a task this process never saw.
    pub fn begin(&self, call_id: &str, name: Option<&str>, input: Option<&Value>, turn: Option<u64>) -> bool {
        let Some(name) = name.filter(|name| TASK_TOOLS.contains(name)) else { return false };
        let input = input.cloned().unwrap_or_default();
        let mut tasks = self.tasks.borrow_mut();
        if matches!(name, "TaskUpdate" | "TaskGet") && !number(&input, "taskId").is_some_and(|id| tasks.contains_key(&id)) {
            return false;
        }
        // Work that was done before this turn is not part of its new list.
        if name == "TaskCreate" && self.turn.replace(turn) != turn && tasks.values().all(|task| task.status == "completed") {
            tasks.clear();
        }
        self.calls.borrow_mut().insert(call_id.to_owned(), Call { name: name.to_owned(), input });
        true
    }

    pub fn finish(&self, call_id: &str, failed: bool, result: Option<&Value>) -> Checklist {
        let Some(call) = self.calls.borrow_mut().shift_remove(call_id) else { return Checklist::NotOurs };
        let mut tasks = self.tasks.borrow_mut();
        let shown = !tasks.is_empty();
        if !failed {
            apply(&mut tasks, &call, result.unwrap_or(&Value::Null));
        }
        if !shown && tasks.is_empty() {
            return Checklist::None;
        }
        let todos: Vec<Value> = tasks.values().map(|task| obj! { "content": task.content, "status": task.status, "activeForm" ?: &task.active_form }).collect();
        Checklist::Shown(obj! { "todos": todos })
    }
}

fn apply(tasks: &mut IndexMap<String, Task>, call: &Call, result: &Value) {
    match call.name.as_str() {
        "TaskList" => {
            let Some(listed) = result.arr_prop("tasks") else { return };
            let listed: Vec<(String, &Value)> = listed.iter().filter_map(|task| Some((number(task, "id")?, task))).collect();
            tasks.retain(|id, _| listed.iter().any(|(listed, _)| listed == id));
            // The CLI also lists what earlier turns finished; that stays out of this list.
            for (id, task) in listed {
                if tasks.contains_key(&id) || task.str_prop("status") != Some("completed") {
                    put(tasks, id, task, None);
                }
            }
        }
        "TaskUpdate" => {
            let Some(id) = number(&call.input, "taskId").filter(|_| result.bool_prop("success") != Some(false)) else { return };
            if call.input.str_prop("status") == Some("deleted") {
                tasks.shift_remove(&id);
            } else {
                put(tasks, id, &call.input, None);
            }
        }
        _ => {
            if let Some((id, task)) = result.prop("task").and_then(|task| Some((number(task, "id")?, task))) {
                put(tasks, id, task, filled(&call.input, "activeForm"));
            }
        }
    }
}

fn put(tasks: &mut IndexMap<String, Task>, id: String, fields: &Value, active_form: Option<String>) {
    let task = tasks.get(&id);
    let Some(content) = filled(fields, "subject").or_else(|| task.map(|task| task.content.clone())) else { return };
    let status = filled(fields, "status").or_else(|| task.map(|task| task.status.clone())).unwrap_or_else(|| "pending".to_owned());
    let active_form = filled(fields, "activeForm").or(active_form).or_else(|| task.and_then(|task| task.active_form.clone()));
    tasks.insert(id, Task { content, status, active_form });
}
