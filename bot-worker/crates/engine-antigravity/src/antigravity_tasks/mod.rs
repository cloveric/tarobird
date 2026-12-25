//! The subagents, workflows and background commands of a conversation, read
//! from what `agy` records under its brain folder.
//!
//! The reading is plain file work and runs on a blocking thread; the event
//! loop only waits for the result.
use std::collections::{HashMap, HashSet};

use tb_engine_api::{EngineTask, TaskStatus};
use tb_js::string::trim;
use tb_js::{Value, hash};

mod background;
mod detail;
mod files;
pub mod transcript;
pub mod workflow;

pub use files::{
    ParentMessage, SubagentMeta, TranscriptStep, TranscriptToolCall, clean_multiline, is_safe_segment, read_bounded_text, read_parent_messages,
    read_session_transcript, read_subagent_meta_files, resolve_session_dir, resolve_system_path, step_key,
};
pub use transcript::{ChildSummary, derive_child_summary, resolve_subagent_status, strip_step_timestamps};
pub use workflow::{
    ParsedWorkflowAgent, ParsedWorkflowLog, ParsedWorkflowPhase, WORKFLOW_CHILD_CLOCK_SKEW_MS, WORKFLOW_CHILD_LATE_START_MARGIN_MS, WorkflowChildValidation,
    infer_completion_status, is_background_task_start_notice, late_workflow_started_at, parse_workflow_log, strip_internal_log_uri_lines,
    validate_workflow_child,
};

use background::{
    BackgroundStepRecord, discover_background_steps, map_spawn_step_to_planner_batch, resolve_background_step_status, resolve_workflow_started_at,
};
use files::{BoundedRead, clean_single_line, unix_lines};
pub(crate) use files::{file_names, result_text};
use workflow::{extract_embedded_workflow_logs, filter_validated_workflow_log, summarize_workflow_progress};

const MAX_PARENT_TRANSCRIPT_BYTES: u64 = 512 * 1024;
const MAX_CHILD_TRANSCRIPT_LIST_BYTES: u64 = 64 * 1024;
const MAX_WORKFLOW_LOG_BYTES: u64 = 256 * 1024;
const MAX_SHELL_LOG_BYTES: u64 = 128 * 1024;
const MAX_STEP_OUTPUT_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AntigravityDiscoveredTasks {
    pub tasks: Vec<EngineTask>,
    /// Names in lower case, to recognise the same work among live tools.
    pub subagent_roles: HashSet<String>,
    pub workflow_labels: HashSet<String>,
    pub shell_commands: HashSet<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ReadAntigravityTasksOptions {
    pub worker_live: bool,
    /// Start time of the live agy worker. Entries with no activity since then belong to an earlier process.
    pub worker_started_at: Option<f64>,
    pub exclude_conversation_ids: HashSet<String>,
    pub exclude_swarm: bool,
}

impl ReadAntigravityTasksOptions {
    /// A live worker only vouches for entries active since it started; older ones were left behind by an exited agy process.
    fn live_since(&self, last_activity_at: f64) -> bool {
        self.worker_live && self.worker_started_at.is_none_or(|started_at| last_activity_at >= started_at)
    }
}

fn task_id(prefix: &str, parts: &[&str]) -> String {
    format!("{prefix}_{}", &hash::sha256_hex(parts.join("\0"))[..24])
}

pub fn antigravity_subagent_task_id(session_id: &str, child_conversation_id: &str) -> String {
    task_id("agysub", &[session_id, "subagent", child_conversation_id])
}

pub fn antigravity_workflow_task_id(session_id: &str, task_key: &str) -> String {
    task_id("agywf", &[session_id, "workflow", task_key])
}

pub fn antigravity_workflow_agent_task_id(session_id: &str, task_key: &str, agent_key: &str) -> String {
    task_id("agywfa", &[session_id, "wfagent", task_key, agent_key])
}

pub fn antigravity_shell_task_id(session_id: &str, task_key: &str) -> String {
    task_id("agysh", &[session_id, "shell", task_key])
}

/// The conversation's own records, read once per listing.
struct Session {
    steps: Vec<TranscriptStep>,
    metas: Vec<SubagentMeta>,
    background: Vec<BackgroundStepRecord>,
    latest_message_by_sender: HashMap<String, f64>,
}

impl Session {
    fn read(brain_dir: &str, session_id: &str) -> Option<Self> {
        let session_dir = resolve_session_dir(brain_dir, session_id)?;
        let transcript = read_session_transcript(brain_dir, session_id, MAX_PARENT_TRANSCRIPT_BYTES);
        let steps = transcript.map(|transcript| transcript.steps).unwrap_or_default();
        let messages = read_parent_messages(&session_dir);
        let mut latest_message_by_sender: HashMap<String, f64> = HashMap::new();
        for message in &messages {
            let latest = latest_message_by_sender.entry(message.sender.clone()).or_insert(message.timestamp);
            *latest = latest.max(message.timestamp);
        }
        let metas = read_subagent_meta_files(&session_dir);
        let background = discover_background_steps(&session_dir, session_id, &steps, &messages);
        Some(Self { steps, metas, background, latest_message_by_sender })
    }
}

fn read_optional(path: Option<&String>, max_bytes: u64, from_tail: bool) -> Option<BoundedRead> {
    read_bounded_text(path?, max_bytes, from_tail)
}

/// The workflow's log: its own file, or what its output says about it.
fn workflow_log(record: &BackgroundStepRecord, log: Option<&BoundedRead>, output: Option<&BoundedRead>) -> Option<ParsedWorkflowLog> {
    if let Some(log) = log {
        return Some(parse_workflow_log(&log.text, log.truncated, log.mtime_ms));
    }
    let message = record.completion_message.as_ref().map(|message| message.content.as_str());
    let text = output.map(|output| output.text.as_str()).or(message).or(record.transcript_content.as_deref()).unwrap_or("");
    let logs = extract_embedded_workflow_logs(text)?;
    Some(parse_workflow_log(&logs, false, output.map_or(record.updated_at, |output| output.mtime_ms)))
}

fn latest_time(record: &BackgroundStepRecord, log: Option<&BoundedRead>, output: Option<&BoundedRead>) -> f64 {
    [log, output].into_iter().flatten().fold(record.updated_at, |latest, read| latest.max(read.mtime_ms))
}

/// An agent of a workflow that is over cannot still be running.
fn agent_status(agent: TaskStatus, workflow: TaskStatus, worker_live: bool) -> TaskStatus {
    match (agent, workflow) {
        (TaskStatus::Running, TaskStatus::Running) => {
            if worker_live {
                TaskStatus::Running
            } else {
                TaskStatus::Stopped
            }
        }
        (TaskStatus::Running, TaskStatus::Error | TaskStatus::Done) => workflow,
        (TaskStatus::Running, _) => TaskStatus::Stopped,
        _ => agent,
    }
}

pub(crate) fn task(id: String, label: String, kind: &str, task_kind: &str, status: TaskStatus, updated_at: f64) -> EngineTask {
    EngineTask {
        id,
        label,
        kind: kind.to_owned(),
        mode: "background".to_owned(),
        status,
        can_stop: false,
        started_at: None,
        updated_at,
        progress: None,
        parent_id: None,
        owner: Some("bound".to_owned()),
        role: None,
        swarm_state: None,
        model: None,
        helper: None,
        task_kind: Some(task_kind.to_owned()),
        phase: None,
        type_name: None,
        group_key: None,
        inspectable: Some(true),
    }
}

/// Runs file work on a blocking thread. `None` only if that thread failed.
pub async fn on_blocking_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok()
}

pub async fn read_antigravity_tasks(brain_dir: &str, session_id: &str, options: ReadAntigravityTasksOptions) -> AntigravityDiscoveredTasks {
    let (brain_dir, session_id) = (brain_dir.to_owned(), session_id.to_owned());
    on_blocking_thread(move || discover_tasks(&brain_dir, &session_id, &options)).await.unwrap_or_default()
}

fn discover_tasks(brain_dir: &str, session_id: &str, options: &ReadAntigravityTasksOptions) -> AntigravityDiscoveredTasks {
    let mut found = AntigravityDiscoveredTasks::default();
    let Some(session) = Session::read(brain_dir, session_id) else { return found };
    let planner_batch_by_spawn_step = map_spawn_step_to_planner_batch(&session.steps);
    let mut workflow_child_ids: HashSet<String> = HashSet::new();

    // 1. Dynamic workflows and background shell commands.
    for record in &session.background {
        if record.is_workflow {
            add_workflow(brain_dir, session_id, options, record, &mut found, &mut workflow_child_ids);
        } else {
            add_shell(session_id, options, record, &mut found);
        }
    }

    // 2. Parallel subagents (`invoke_subagent`).
    for meta in &session.metas {
        if options.exclude_conversation_ids.contains(&meta.conversation_id)
            || workflow_child_ids.contains(&meta.conversation_id)
            || (options.exclude_swarm && meta.type_name.as_ref().is_some_and(|name| name.to_lowercase() == "swarm"))
        {
            continue;
        }
        let child = read_session_transcript(brain_dir, &meta.conversation_id, MAX_CHILD_TRANSCRIPT_LIST_BYTES);
        let summary = child.as_ref().map(|child| derive_child_summary(&child.steps)).unwrap_or_default();
        let latest_message_at = session.latest_message_by_sender.get(&meta.conversation_id).copied();
        let updated_at =
            [summary.updated_at, latest_message_at, child.as_ref().map(|child| child.mtime_ms)].into_iter().flatten().fold(meta.mtime_ms, f64::max);
        let status = resolve_subagent_status(meta, &summary, latest_message_at, options.live_since(updated_at));
        found.subagent_roles.extend(meta.role.as_ref().map(|role| role.to_lowercase()));
        let batch_step = meta.spawn_step_index.map(|step| planner_batch_by_spawn_step.get(&step_key(step)).copied().unwrap_or(step));
        let label = meta.role.clone().or_else(|| meta.type_name.clone()).unwrap_or_else(|| "Subagent".to_owned());
        found.tasks.push(EngineTask {
            started_at: Some(summary.started_at.unwrap_or(meta.mtime_ms)),
            progress: summary.current_step.filter(|step| !step.is_empty()),
            role: meta.role.clone(),
            type_name: meta.type_name.clone(),
            model: summary.model,
            group_key: batch_step.map(|step| format!("batch_{}", tb_js::json::number_text(step))),
            ..task(antigravity_subagent_task_id(session_id, &meta.conversation_id), label, "subagent", "subagent", status, updated_at)
        });
    }
    found
}

fn add_workflow(
    brain_dir: &str,
    session_id: &str,
    options: &ReadAntigravityTasksOptions,
    record: &BackgroundStepRecord,
    found: &mut AntigravityDiscoveredTasks,
    workflow_child_ids: &mut HashSet<String>,
) {
    let log = read_optional(record.log_path.as_ref(), MAX_WORKFLOW_LOG_BYTES, false);
    let output = read_optional(record.output_path.as_ref(), MAX_STEP_OUTPUT_BYTES, false);
    let updated_at = latest_time(record, log.as_ref(), output.as_ref());
    let validated = workflow_log(record, log.as_ref(), output.as_ref())
        .map(|log| filter_validated_workflow_log(brain_dir, session_id, log, resolve_workflow_started_at(record), &options.exclude_conversation_ids));
    let log = validated.as_ref().map(|(log, _)| log);
    let status = resolve_background_step_status(record, output.as_ref(), log, options.live_since(updated_at));
    let workflow_id = antigravity_workflow_task_id(session_id, &record.task_key);
    found.workflow_labels.insert(record.label.to_lowercase());

    let (phase, progress) = summarize_workflow_progress(log, status);
    let fallback = || files::non_empty_line(Some(&Value::from(strip_internal_log_uri_lines(&output.as_ref()?.text))), 2000);
    found.tasks.push(EngineTask {
        started_at: record.started_at,
        progress: progress.or_else(fallback).filter(|progress| !progress.is_empty()),
        phase,
        ..task(workflow_id.clone(), record.label.clone(), "subagent", "workflow", status, updated_at)
    });

    // Enrich workflow child agents with live transcript info (model + currentStep).
    if let Some((log, readable)) = &validated {
        for agent in &log.agents {
            let id = agent.conversation_id.as_ref();
            workflow_child_ids.extend(id.cloned());
            let child = id.filter(|id| readable.contains(*id)).and_then(|id| read_session_transcript(brain_dir, id, MAX_CHILD_TRANSCRIPT_LIST_BYTES));
            let summary = child.as_ref().map(|child| derive_child_summary(&child.steps)).unwrap_or_default();
            let status = agent_status(agent.status, status, options.worker_live);
            let preview = || agent.result_preview.clone();
            let progress = if status == TaskStatus::Done { preview().or(summary.current_step) } else { summary.current_step.or_else(preview) };
            let updated_at = [summary.updated_at, child.as_ref().map(|child| child.mtime_ms)].into_iter().flatten().fold(updated_at, f64::max);
            found.tasks.push(EngineTask {
                started_at: summary.started_at.or(record.started_at),
                progress: progress.filter(|progress| !progress.is_empty()),
                parent_id: Some(workflow_id.clone()),
                role: Some(agent.role.clone()),
                type_name: agent.type_name.clone(),
                model: summary.model,
                phase: Some(agent.phase.clone()).filter(|phase| !phase.is_empty()),
                inspectable: Some(id.is_some()),
                ..task(
                    antigravity_workflow_agent_task_id(session_id, &record.task_key, &agent.key),
                    agent.role.clone(),
                    "subagent",
                    "subagent",
                    status,
                    updated_at,
                )
            });
        }
    }
}

/// Background shell command (`run_command`).
fn add_shell(session_id: &str, options: &ReadAntigravityTasksOptions, record: &BackgroundStepRecord, found: &mut AntigravityDiscoveredTasks) {
    let log = read_optional(record.log_path.as_ref(), MAX_SHELL_LOG_BYTES, true);
    let output = read_optional(record.output_path.as_ref(), MAX_STEP_OUTPUT_BYTES, false);
    let updated_at = latest_time(record, log.as_ref(), output.as_ref());
    let status = resolve_background_step_status(record, output.as_ref(), None, options.live_since(updated_at));
    found.shell_commands.extend(record.command_line.as_ref().map(|command| command.to_lowercase()));
    found.shell_commands.insert(record.label.to_lowercase());
    let texts = [&log, &output].into_iter().flatten().map(|read| strip_internal_log_uri_lines(&read.text));
    let shown = texts.into_iter().find(|text| !text.is_empty()).map(|text| unix_lines(&text)).unwrap_or_default();
    let last_line = shown.split('\n').map(trim).rfind(|line| !line.is_empty());
    found.tasks.push(EngineTask {
        started_at: record.started_at,
        progress: last_line.map(|line| clean_single_line(line, 2000)),
        ..task(antigravity_shell_task_id(session_id, &record.task_key), record.label.clone(), "shell", "shell", status, updated_at)
    });
}

/// The most rows a task list shows.
pub const MAX_LISTED_TASKS: usize = 128;

/// Bound combined Antigravity tasks to `limit` (128) while prioritizing active
/// Swarm members, live in-flight tools, running tasks, and keeping workflow
/// parents together with their child agents instead of slicing off the front.
pub fn bound_antigravity_tasks(
    swarm_tasks: Vec<EngineTask>,
    discovered_tasks: Vec<EngineTask>,
    live_tool_tasks: Vec<EngineTask>,
    limit: usize,
) -> Vec<EngineTask> {
    let front = swarm_tasks.len() + live_tool_tasks.len();
    let mut remaining = limit.saturating_sub(front);
    let kept: Vec<EngineTask> = if front + discovered_tasks.len() <= limit {
        discovered_tasks
    } else if remaining == 0 {
        Vec::new()
    } else {
        struct Unit {
            parent: usize,
            children: Vec<usize>,
            running: bool,
            latest: f64,
        }
        let is_running = |index: usize| discovered_tasks[index].status == TaskStatus::Running;
        let workflows: HashSet<&str> =
            discovered_tasks.iter().filter(|task| task.task_kind.as_deref() == Some("workflow")).map(|task| task.id.as_str()).collect();
        let workflow_of = |task: &'_ EngineTask| task.parent_id.as_deref().filter(|id| workflows.contains(id)).map(str::to_owned);
        let mut children_by_workflow: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, task) in discovered_tasks.iter().enumerate() {
            if let Some(workflow) = workflow_of(task) {
                children_by_workflow.entry(workflow).or_default().push(index);
            }
        }
        let mut units: Vec<Unit> = Vec::new();
        for (parent, task) in discovered_tasks.iter().enumerate().filter(|(_, task)| workflow_of(task).is_none()) {
            let children = children_by_workflow.get(&task.id).filter(|_| workflows.contains(task.id.as_str())).cloned().unwrap_or_default();
            units.push(Unit {
                parent,
                running: is_running(parent) || children.iter().any(|child| is_running(*child)),
                latest: children.iter().fold(task.updated_at, |latest, child| latest.max(discovered_tasks[*child].updated_at)),
                children,
            });
        }
        // Running units first (most recently updated first), then historical units by recency.
        units.sort_by(|a, b| b.running.cmp(&a.running).then(b.latest.total_cmp(&a.latest)).then(b.parent.cmp(&a.parent)));

        let mut selected: HashSet<usize> = HashSet::new();
        for mut unit in units {
            if remaining == 0 {
                break;
            }
            if unit.children.len() >= remaining {
                // Keep the workflow parent and prioritize its running / most recent children.
                let latest = |index: usize| discovered_tasks[index].updated_at;
                unit.children.sort_by(|a, b| is_running(*b).cmp(&is_running(*a)).then(latest(*b).total_cmp(&latest(*a))).then(b.cmp(a)));
                unit.children.truncate(remaining - 1);
            }
            remaining -= 1 + unit.children.len();
            selected.insert(unit.parent);
            selected.extend(unit.children);
        }
        discovered_tasks.into_iter().enumerate().filter(|(index, _)| selected.contains(index)).map(|(_, task)| task).collect()
    };
    swarm_tasks.into_iter().chain(kept).chain(live_tool_tasks).take(limit).collect()
}

/// `EngineTaskDetail`, or `None` when there is no such task any more.
pub async fn read_antigravity_task_detail(brain_dir: &str, session_id: &str, task_id: &str, options: ReadAntigravityTasksOptions) -> Option<Value> {
    let (brain_dir, session_id, task_id) = (brain_dir.to_owned(), session_id.to_owned(), task_id.to_owned());
    on_blocking_thread(move || detail::read(&brain_dir, &session_id, &task_id, &options)).await?
}
