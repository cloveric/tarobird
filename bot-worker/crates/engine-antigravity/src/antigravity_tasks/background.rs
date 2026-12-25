//! Workflows and shell commands that ran on after the step that started them.
use std::collections::HashMap;
use std::fs;

use indexmap::IndexMap;
use tb_engine_api::TaskStatus;
use tb_js::fs::describe;
use tb_js::json::number_text;
use tb_js::string::trim;
use tb_js::{Value, re, time};

use super::files::{BoundedRead, ParentMessage, TranscriptStep, file_names, non_empty_line, read_bounded_text, resolve_system_path, resolve_within, step_key};
use super::workflow::{ParsedWorkflowLog, infer_completion_status, is_background_task_start_notice, late_workflow_started_at};

#[derive(Clone, Debug, Default)]
pub(super) struct BackgroundStepRecord {
    /// e.g. "task-2"
    pub task_key: String,
    pub step_index: Option<f64>,
    /// Otherwise a shell command.
    pub is_workflow: bool,
    pub label: String,
    pub command_line: Option<String>,
    pub script: Option<String>,
    pub started_at: Option<f64>,
    pub updated_at: f64,
    pub log_path: Option<String>,
    pub output_path: Option<String>,
    pub completion_message: Option<ParentMessage>,
    pub transcript_status: Option<String>,
    pub transcript_content: Option<String>,
}

/// The step index of the planner that started each spawned step.
pub(super) fn map_spawn_step_to_planner_batch(steps: &[TranscriptStep]) -> HashMap<u64, f64> {
    let mut map = HashMap::new();
    let mut current: Option<(f64, usize)> = None;
    for step in steps {
        if step.is_planner() && !step.tool_calls.is_empty() {
            current = Some((step.step_index, step.tool_calls.len()));
        } else if step.is_generic() {
            if let Some((planner, remaining)) = current.filter(|(_, remaining)| *remaining > 0) {
                map.insert(step_key(step.step_index), planner);
                current = Some((planner, remaining - 1));
            }
        } else {
            current = None;
        }
    }
    map
}

fn script_of(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_owned)
}

pub(super) fn discover_background_steps(
    session_dir: &str,
    session_id: &str,
    parent_steps: &[TranscriptStep],
    messages: &[ParentMessage],
) -> Vec<BackgroundStepRecord> {
    let mut by_task_key: IndexMap<String, BackgroundStepRecord> = IndexMap::new();
    let step_by_index: HashMap<u64, &TranscriptStep> = parent_steps.iter().map(|step| (step_key(step.step_index), step)).collect();

    // 1. Pair PLANNER_RESPONSE tool_calls (run_workflow / run_command) with their GENERIC steps.
    for step in parent_steps.iter().filter(|step| step.is_planner()) {
        for (index, call) in step.tool_calls.iter().enumerate() {
            let is_workflow = call.name == "run_workflow";
            if !is_workflow && call.name != "run_command" {
                continue;
            }
            let generic_step_index = step.step_index + 1.0 + index as f64;
            let generic = step_by_index.get(&step_key(generic_step_index)).copied();
            let content = generic.and_then(|generic| generic.content.as_deref()).unwrap_or("");
            let named = re!(r"task id:\s*[^\s/]+\/(task-\d+)", "i")
                .exec(content)
                .or_else(|| re!(r"\/\.system_generated\/tasks\/(task-\d+)\.log", "i").exec(content))
                .map(|found| found.at(1).to_owned());
            // For run_command, only include commands that were actually backgrounded (have a task-N log or background notice).
            if !is_workflow && named.is_none() {
                continue;
            }
            let task_key = named.unwrap_or_else(|| format!("task-{}", number_text(generic_step_index)));
            let line = |keys: [&str; 2]| keys.iter().find_map(|key| non_empty_line(call.arg(key), 500));
            let label = if is_workflow {
                line(["Description", "ScriptPath"]).unwrap_or_else(|| format!("Workflow ({task_key})"))
            } else {
                line(["toolSummary", "CommandLine"]).unwrap_or_else(|| format!("Shell ({task_key})"))
            };
            let started_at = generic.and_then(|generic| generic.created_at).or(step.created_at);
            let record = BackgroundStepRecord {
                task_key: task_key.clone(),
                step_index: Some(generic_step_index),
                is_workflow,
                label,
                command_line: if is_workflow { None } else { non_empty_line(call.arg("CommandLine"), 4000) },
                script: script_of(call.arg("Script")).filter(|script| is_workflow && !script.is_empty()),
                started_at,
                updated_at: started_at.unwrap_or_else(|| time::now_ms() as f64),
                transcript_status: generic.map(|generic| generic.status.clone()),
                transcript_content: generic.and_then(|generic| generic.content.clone()),
                ..BackgroundStepRecord::default()
            };
            by_task_key.insert(task_key, record);
        }
    }

    // 2. Match parent completion messages whose sender is `<sessionId>/task-<N>`.
    for message in messages {
        let Some(task_key) = message.sender.strip_prefix(session_id).and_then(|rest| rest.strip_prefix('/')) else { continue };
        if !re!(r"^task-\d+$").test(task_key) {
            continue;
        }
        let existing = by_task_key.get(task_key).cloned();
        let is_new = existing.is_none();
        let mut record = existing.unwrap_or_else(|| BackgroundStepRecord {
            task_key: task_key.to_owned(),
            is_workflow: message.tool_name.as_deref() == Some("run_workflow") || re!(r#"Workflow\s+"[^"]*""#, "i").test(&message.content),
            ..BackgroundStepRecord::default()
        });
        record.step_index = record.step_index.or(message.step_index).or_else(|| step_number(task_key));
        if record.is_workflow {
            record.script = record.script.or_else(|| script_of(message.arg("Script"))).filter(|script| !script.is_empty());
        } else {
            record.command_line = record.command_line.or_else(|| non_empty_line(message.arg("CommandLine"), 4000));
        }
        if is_new {
            let title = || message.title.clone();
            record.label = if record.is_workflow {
                non_empty_line(message.arg("Description"), 500).or_else(title).unwrap_or_else(|| format!("Workflow ({task_key})"))
            } else {
                let summary = non_empty_line(message.arg("toolSummary"), 500);
                summary.or_else(|| record.command_line.clone()).or_else(title).unwrap_or_else(|| format!("Shell ({task_key})"))
            };
        }
        record.updated_at = record.updated_at.max(message.timestamp);
        record.completion_message = Some(message.clone());
        by_task_key.insert(task_key.to_owned(), record);
    }

    // 3. Scan `.system_generated/tasks/task-*.log` for any task not yet seen in truncated parent transcript.
    let tasks_dir = resolve_system_path(session_dir, &["tasks"]);
    for (tasks_dir, name) in tasks_dir.iter().flat_map(|dir| file_names(dir).into_iter().map(move |name| (dir, name))) {
        let Some(task_key) = re!(r"^(task-\d+)\.log$").exec(&name).map(|found| found.at(1).to_owned()) else { continue };
        let Some(log_path) = resolve_within(tasks_dir, &name) else { continue };
        if let Some(existing) = by_task_key.get_mut(&task_key) {
            existing.log_path = Some(log_path);
            continue;
        }
        let Some(info) = fs::metadata(&log_path).ok().map(|info| describe(&info)).filter(|info| info.is_file) else { continue };
        let preview = read_bounded_text(&log_path, 4096, false);
        let is_workflow = preview.is_some_and(|preview| re!(r"^-\s*\[(?:phase|agent(?::[^\]]+)?)\]", "im").test(&preview.text));
        let record = BackgroundStepRecord {
            step_index: step_number(&task_key),
            is_workflow,
            label: format!("{} ({task_key})", if is_workflow { "Workflow" } else { "Shell" }),
            updated_at: info.mtime_ms,
            log_path: Some(log_path),
            task_key: task_key.clone(),
            ..BackgroundStepRecord::default()
        };
        by_task_key.insert(task_key, record);
    }

    // Attach logPath and outputPath where they exist.
    let mut records: Vec<_> = by_task_key.into_values().collect();
    for record in &mut records {
        if record.log_path.is_none() {
            record.log_path = resolve_system_path(session_dir, &["tasks", &format!("{}.log", record.task_key)]);
        }
        if let Some(index) = record.step_index {
            record.output_path = resolve_system_path(session_dir, &["steps", &number_text(index), "output.txt"]);
        }
    }
    let begin = |record: &BackgroundStepRecord| record.started_at.unwrap_or(record.updated_at);
    records.sort_by(|a, b| begin(a).total_cmp(&begin(b)));
    records
}

fn step_number(task_key: &str) -> Option<f64> {
    task_key.strip_prefix("task-")?.parse::<f64>().ok().filter(|index| index.is_finite())
}

pub(super) fn resolve_background_step_status(
    record: &BackgroundStepRecord,
    step_output: Option<&BoundedRead>,
    workflow: Option<&ParsedWorkflowLog>,
    worker_live: bool,
) -> TaskStatus {
    let infer = |text: &str| infer_completion_status(record.is_workflow, text);
    if let Some(message) = &record.completion_message {
        return infer(&message.content);
    }
    if let Some(output) = step_output.filter(|output| !trim(&output.text).is_empty() && !is_background_task_start_notice(&output.text)) {
        return infer(&output.text);
    }
    let content = record.transcript_content.as_deref().unwrap_or("");
    match record.transcript_status.as_deref() {
        Some("ERROR" | "FAILED") => return TaskStatus::Error,
        Some("DONE") if !is_background_task_start_notice(content) => {
            return if content.is_empty() { TaskStatus::Done } else { infer(content) };
        }
        _ => {}
    }
    if workflow.is_some_and(|workflow| workflow.output.is_some()) {
        return TaskStatus::Done;
    }
    if worker_live { TaskStatus::Running } else { TaskStatus::Stopped }
}

pub(super) fn resolve_workflow_started_at(record: &BackgroundStepRecord) -> Option<f64> {
    if record.started_at.is_some() {
        return record.started_at;
    }
    // The run_workflow step has dropped out of the parent transcript window. task-N.log
    // can be created several seconds after the first child folders, so its birthtime only
    // gives a late start. steps/N/output.txt is written when the workflow finishes and is
    // not a start time at all; with no log, children stay visible but unread.
    let info = describe(&fs::metadata(record.log_path.as_deref()?).ok()?);
    (info.is_file && info.birthtime_ms > 0.0).then(|| late_workflow_started_at(info.birthtime_ms))
}
