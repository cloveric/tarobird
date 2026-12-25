//! The log of a dynamic workflow, and which of the conversations it names may
//! be read as its children.
use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::{Mutex, MutexGuard, PoisonError};

use tb_engine_api::TaskStatus;
use tb_engine_kit::file_times::{FileTimes, real_path};
use tb_js::fs::{Stat, describe};
use tb_js::json::number_text;
use tb_js::re;
use tb_js::string::{head16, trim};

use super::files::{
    clean_multiline, clean_single_line, is_below, is_safe_segment, parse_transcript_jsonl, read_bounded_text, resolve_session_dir, resolve_system_path,
    unix_lines, unwrap_json_string_literal,
};
use super::transcript::MAX_DETAIL_OUTPUT_CHARS;

pub(super) const MAX_DETAIL_LOGS_CHARS: usize = 48_000;
const MAX_WORKFLOW_CHILD_HEAD_BYTES: u64 = 64 * 1024;
pub const WORKFLOW_CHILD_CLOCK_SKEW_MS: f64 = 5_000.0;
/// Total margin when the workflow start is only known from a time observed after the
/// workflow was already running (task-N.log birthtime, or the run_workflow completion
/// notification without an earlier launch record). Real agy runs created task-N.log up
/// to ~10 s after the first child folders; 60 s leaves 6x headroom over that while still
/// rejecting conversations that were opened well before the workflow.
pub const WORKFLOW_CHILD_LATE_START_MARGIN_MS: f64 = 60_000.0;
const MAX_PASSED_WORKFLOW_CHILD_HEADS: usize = 512;
/// Transcript heads that already passed the post-start check, keyed by cutoff, inode and real path.
/// Oldest first; shared by the threads that read.
static PASSED_WORKFLOW_CHILD_HEADS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn passed_heads() -> MutexGuard<'static, Vec<String>> {
    PASSED_WORKFLOW_CHILD_HEADS.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedWorkflowAgent {
    pub key: String,
    pub conversation_id: Option<String>,
    pub type_name: Option<String>,
    pub role: String,
    pub phase: String,
    pub status: TaskStatus,
    pub result_preview: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedWorkflowPhase {
    pub name: String,
    pub agents: Vec<ParsedWorkflowAgent>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedWorkflowLog {
    pub phases: Vec<ParsedWorkflowPhase>,
    pub agents: Vec<ParsedWorkflowAgent>,
    pub logs: String,
    pub output: Option<String>,
    pub truncated: bool,
    pub mtime_ms: f64,
}

fn normalize_workflow_agent_status(raw: &str) -> TaskStatus {
    match trim(raw).to_lowercase().as_str() {
        "running" | "in_progress" | "pending" | "active" | "working" | "started" => TaskStatus::Running,
        "done" | "completed" | "finished" | "complete" | "succeeded" | "success" => TaskStatus::Done,
        "error" | "failed" | "exception" | "timeout" | "timed_out" => TaskStatus::Error,
        "stopped" | "killed" | "cancelled" | "canceled" | "aborted" => TaskStatus::Stopped,
        _ => TaskStatus::Unknown,
    }
}

macro_rules! agent_status {
    () => {
        "(running|in_progress|pending|active|working|started|done|completed|finished|complete|succeeded|success|error|failed|exception|timeout|timed_out|stopped|killed|cancelled|canceled|aborted)"
    };
}

/// The position of the phase with this name, added when it is new.
fn ensure_phase(phases: &mut Vec<(String, Vec<usize>)>, name: &str) -> usize {
    let clean = clean_single_line(name, 200);
    let name = if clean.is_empty() { "Workflow".to_owned() } else { clean };
    phases.iter().position(|(known, _)| *known == name).unwrap_or_else(|| {
        phases.push((name, Vec::new()));
        phases.len() - 1
    })
}

pub fn parse_workflow_log(raw: &str, truncated: bool, mtime_ms: f64) -> ParsedWorkflowLog {
    let normalized = unix_lines(raw);
    let mut offset = 0;
    let output_start = normalized.split('\n').find_map(|line| {
        let start = offset;
        offset += line.len() + 1;
        re!(r"^Output:\s*$").test(line).then_some((start, offset))
    });
    let (log, output) = match output_start {
        // `slice(0, outputStart).join("\n")`: without the line break before it.
        Some((start, end)) => (&normalized[..start.saturating_sub(1)], Some(trim(normalized.get(end..).unwrap_or("")))),
        None => (normalized.as_str(), None),
    };

    let mut phases: Vec<(String, Vec<usize>)> = Vec::new();
    let mut agents: Vec<ParsedWorkflowAgent> = Vec::new();
    let mut agent_by_key: HashMap<String, usize> = HashMap::new();
    let mut current_phase_name = String::new();

    // Examples from real agy 1.5.28:
    //   - [phase] Gather
    //   - [agent:self] Lane A: running (77337552-cc76-4620-a7ed-e2714359d1b0)
    //   - [agent:self] Lane A: done (77337552-cc76-4620-a7ed-e2714359d1b0): "A"
    let phase_line = re!(r"^-\s*\[phase\]\s+(.+)$", "i");
    let agent_with_id = re!(concat!(r"^-\s*\[agent(?::([^\]]+))?\]\s+(.+?):\s*", agent_status!(), r"\s*\(([^)]+)\)(?::\s*(.*))?$"), "i");
    let agent_no_id = re!(concat!(r"^-\s*\[agent(?::([^\]]+))?\]\s+(.+?):\s*", agent_status!(), r"(?::\s*(.*))?$"), "i");
    for line in log.split('\n').map(trim).filter(|line| line.starts_with('-')) {
        if let Some(found) = phase_line.exec(line) {
            current_phase_name = clean_single_line(found.at(1), 200);
            if !current_phase_name.is_empty() {
                ensure_phase(&mut phases, &current_phase_name);
            }
            continue;
        }
        let with_id = agent_with_id.exec(line);
        let has_id = with_id.is_some();
        let Some(found) = with_id.or_else(|| agent_no_id.exec(line)) else { continue };
        let type_name = found.get(1).map(|name| clean_single_line(name, 128)).filter(|name| !name.is_empty());
        let role = Some(clean_single_line(found.at(2), 64)).filter(|role| !role.is_empty()).unwrap_or_else(|| "Agent".to_owned());
        let status = normalize_workflow_agent_status(found.at(3));
        let conversation_id = has_id.then(|| trim(found.at(4)));
        // Reject malformed or path-traversal IDs in free-text workflow logs outright.
        if conversation_id.is_some_and(|id| !is_safe_segment(id) || id.contains("..")) {
            continue;
        }
        let conversation_id = conversation_id.map(str::to_owned);
        let preview = found.get(if has_id { 5 } else { 4 }).filter(|preview| !trim(preview).is_empty());
        let result_preview = preview.map(|preview| clean_single_line(&unwrap_json_string_literal(preview), 2000)).filter(|preview| !preview.is_empty());
        let phase = ensure_phase(&mut phases, if current_phase_name.is_empty() { "Workflow" } else { &current_phase_name });
        let no_id_key = format!("{}::{}::{role}", phases[phase].0, type_name.as_deref().unwrap_or(""));
        let key = conversation_id.clone().unwrap_or_else(|| no_id_key.clone());
        let mut existing = agent_by_key.get(&key).copied();
        if existing.is_none() && conversation_id.is_some() {
            // An agent first logged without an id gets its id on a later line: attach it instead of adding a duplicate.
            existing = agent_by_key.get(&no_id_key).copied().filter(|index| agents[*index].conversation_id.is_none());
            if let Some(index) = existing {
                agent_by_key.remove(&no_id_key);
                agent_by_key.insert(key.clone(), index);
            }
        }
        if let Some(existing) = existing.map(|index| &mut agents[index]) {
            existing.status = status;
            existing.result_preview = result_preview.or(existing.result_preview.take());
            existing.type_name = existing.type_name.take().or(type_name);
            existing.conversation_id = existing.conversation_id.take().or(conversation_id);
        } else {
            agent_by_key.insert(key.clone(), agents.len());
            phases[phase].1.push(agents.len());
            agents.push(ParsedWorkflowAgent { key, conversation_id, type_name, role, phase: phases[phase].0.clone(), status, result_preview });
        }
    }

    ParsedWorkflowLog {
        phases: phases
            .into_iter()
            .map(|(name, members)| ParsedWorkflowPhase { name, agents: members.into_iter().map(|index| agents[index].clone()).collect() })
            .collect(),
        agents,
        logs: clean_multiline(log, MAX_DETAIL_LOGS_CHARS),
        output: output.filter(|output| !output.is_empty()).map(|output| clean_multiline(output, MAX_DETAIL_OUTPUT_CHARS)),
        truncated,
        mtime_ms,
    }
}

pub fn strip_internal_log_uri_lines(text: &str) -> String {
    let internal = re!(r"^(?:Log|Task logs are available at):\s*file:\/\/.*[\\/]\.system_generated[\\/]", "i");
    let text = unix_lines(text);
    let kept: Vec<&str> = text.split('\n').filter(|line| !internal.test(trim(line))).collect();
    trim(&kept.join("\n")).to_owned()
}

pub fn is_background_task_start_notice(text: &str) -> bool {
    let head = head16(text, 500);
    re!("running as a background task", "i").test(head)
        && !re!(r"Command exited with code\s+-?\d+", "i").test(head)
        && !re!(r#"Workflow\s+"[^"]*"\s+(?:completed|failed|cancelled|canceled|stopped|killed)\b"#, "i").test(head)
}

pub(super) fn extract_embedded_workflow_logs(text: &str) -> Option<String> {
    let normalized = strip_internal_log_uri_lines(text);
    let index = re!(r"(?:^|\n)Logs:\s*\n", "i").exec(&normalized)?.start();
    let start = index + 1 + normalized.get(index + 1..)?.find('\n')?;
    Some(trim(&normalized[start + 1..])).filter(|body| !body.is_empty()).map(str::to_owned)
}

pub(super) fn derive_phase_status(agents: &[TaskStatus], workflow_status: TaskStatus, is_latest_phase: bool) -> TaskStatus {
    if agents.is_empty() {
        return if workflow_status == TaskStatus::Running && !is_latest_phase { TaskStatus::Done } else { workflow_status };
    }
    for status in [TaskStatus::Running, TaskStatus::Error, TaskStatus::Stopped] {
        if agents.contains(&status) {
            return status;
        }
    }
    if agents.iter().all(|status| *status == TaskStatus::Done) { TaskStatus::Done } else { workflow_status }
}

/// What a finished background step says about how it went.
pub fn infer_completion_status(is_workflow: bool, text: &str) -> TaskStatus {
    if !is_workflow {
        if let Some(found) = re!(r"Command exited with code\s+(-?\d+)", "i").exec(text) {
            return if found.at(1).trim_start_matches('-').bytes().all(|digit| digit == b'0') { TaskStatus::Done } else { TaskStatus::Error };
        }
        if re!(r"\b(?:killed|terminated|stopped|cancelled|canceled)\b", "i").test(text) {
            return TaskStatus::Stopped;
        }
        let failed = re!(r"\b(?:failed|error)\b", "i").test(head16(text, 300));
        return if failed { TaskStatus::Error } else { TaskStatus::Done };
    }
    let head = head16(text, 500);
    if re!(r#"Workflow\s+"[^"]*"\s+completed\b"#, "i").test(head) {
        return TaskStatus::Done;
    }
    if re!(r#"Workflow\s+"[^"]*"\s+(?:cancelled|canceled|stopped|killed)\b"#, "i").test(head) {
        return TaskStatus::Stopped;
    }
    let failed = re!(r#"Workflow\s+"[^"]*"\s+failed\b"#, "i").test(head)
        || re!(r"Traceback \(most recent call last\):", "i").test(text)
        || re!("failed with error", "i").test(head);
    if failed { TaskStatus::Error } else { TaskStatus::Done }
}

/// The phase a workflow is in and a line about it.
pub(super) fn summarize_workflow_progress(log: Option<&ParsedWorkflowLog>, status: TaskStatus) -> (Option<String>, Option<String>) {
    let Some(log) = log else { return (None, None) };
    let active_phase = log.phases.last();
    let phase_name = active_phase.map(|phase| phase.name.clone());
    if log.agents.is_empty() {
        let lines = log.logs.split('\n').map(|line| re!(r"^-\s*").replace(line, ""));
        let last = lines.map(|line| trim(&line).to_owned()).rfind(|line| !line.is_empty());
        return (phase_name, last.map(|line| clean_single_line(&line, 2000)));
    }
    let count = |agents: &[ParsedWorkflowAgent], status| agents.iter().filter(|agent| agent.status == status).count();
    let scope = active_phase.map(|phase| phase.agents.as_slice()).filter(|agents| !agents.is_empty()).unwrap_or(&log.agents);
    let (running, done, failed) = (count(scope, TaskStatus::Running), count(scope, TaskStatus::Done), count(scope, TaskStatus::Error));
    let count_part = if status == TaskStatus::Running && running > 0 {
        format!("{running}/{} agents running", scope.len())
    } else if failed > 0 {
        format!("{done}/{} done, {failed} failed", scope.len())
    } else {
        format!("{}/{} agents done", count(&log.agents, TaskStatus::Done), log.agents.len())
    };
    let progress = phase_name.as_ref().map_or_else(|| count_part.clone(), |name| format!("{name} · {count_part}"));
    (phase_name, Some(clean_single_line(&progress, 2000)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkflowChildValidation {
    Reject,
    Allow { readable: bool },
}

fn created_before(info: &Stat, cutoff: f64) -> bool {
    (info.birthtime_ms > 0.0 && info.birthtime_ms < cutoff) || info.mtime_ms < cutoff
}

/// Validates a workflow child conversation ID parsed from free-text workflow logs
/// before exposing it or reading `<brainDir>/<childId>`.
///
/// Real `agy 1.5.28` workflow agents do not register in `subagents/*.json`, so
/// ownership is enforced by rejecting unsafe/self/excluded/symlink IDs and requiring
/// any existing child directory & transcript to have been created at or after
/// `workflowStartedAt - WORKFLOW_CHILD_CLOCK_SKEW_MS`. With an unknown start an
/// existing child is allowed but not readable.
pub fn validate_workflow_child(
    brain_dir: &str,
    parent_session_id: &str,
    child_id: Option<&str>,
    workflow_started_at: Option<f64>,
    exclude_conversation_ids: &HashSet<String>,
) -> WorkflowChildValidation {
    use WorkflowChildValidation::{Allow, Reject};
    const UNREADABLE: WorkflowChildValidation = Allow { readable: false };
    let Some(child_id) = child_id.filter(|id| !id.is_empty()) else { return UNREADABLE };
    if !is_safe_segment(child_id)
        || child_id.contains("..")
        || child_id.to_lowercase() == parent_session_id.to_lowercase()
        || exclude_conversation_ids.contains(child_id)
    {
        return Reject;
    }
    let Some(child_dir) = resolve_session_dir(brain_dir, child_id) else { return Reject };
    let missing_or_reject = |error: std::io::Error| if error.kind() == std::io::ErrorKind::NotFound { UNREADABLE } else { Reject };
    let dir_info = match fs::symlink_metadata(&child_dir) {
        Ok(info) => describe(&info),
        Err(error) => return missing_or_reject(error),
    };
    if dir_info.is_symlink || !dir_info.is_dir {
        return Reject;
    }
    let (Ok(real_brain_dir), Ok(real_child_dir)) = (real_path(brain_dir), real_path(&child_dir)) else { return Reject };
    if !is_below(&real_brain_dir, &real_child_dir) {
        return Reject;
    }
    // Parent dir may not exist in minimal fixtures; case-insensitive self-check ran above.
    if resolve_session_dir(brain_dir, parent_session_id).is_some_and(|dir| real_path(&dir).is_ok_and(|real| real == real_child_dir)) {
        return Reject;
    }

    // Existing directory under brainDir: without a trustworthy workflow start the age
    // check cannot run, so keep the row visible (data from the log only) but never read
    // the child transcript. Otherwise require the child directory/transcript to be
    // created at or after workflow start.
    let Some(started_at) = workflow_started_at.filter(|time| time.is_finite()) else { return UNREADABLE };
    let cutoff = started_at - WORKFLOW_CHILD_CLOCK_SKEW_MS;
    if created_before(&dir_info, cutoff) {
        return Reject;
    }
    let Some(transcript) = resolve_system_path(&child_dir, &["logs", "transcript.jsonl"]) else { return Reject };
    let info = match fs::symlink_metadata(&transcript) {
        Ok(info) => describe(&info),
        Err(error) => return missing_or_reject(error),
    };
    if info.is_symlink || !info.is_file {
        return Reject;
    }
    let Ok(real_transcript) = real_path(&transcript) else { return Reject };
    if !is_below(&real_child_dir, &real_transcript) || created_before(&info, cutoff) {
        return Reject;
    }

    // The head check reads up to 64 KB; once a transcript passed it for this cutoff its
    // first steps do not change, so skip the read for the same file (inode) afterwards.
    let inode = FileTimes::lstat(&transcript).map(|times| times.ino.to_string()).unwrap_or_default();
    let head_key = format!("{}\0{inode}\0{real_transcript}", number_text(cutoff));
    if !passed_heads().contains(&head_key) {
        let head = read_bounded_text(&real_transcript, MAX_WORKFLOW_CHILD_HEAD_BYTES, false);
        let steps = head.map(|head| parse_transcript_jsonl(&head.text)).unwrap_or_default();
        if let Some(first_step_at) = steps.iter().filter_map(|step| step.created_at).reduce(f64::min) {
            if first_step_at < cutoff {
                return Reject;
            }
            let mut heads = passed_heads();
            heads.push(head_key);
            if heads.len() > MAX_PASSED_WORKFLOW_CHILD_HEADS {
                heads.remove(0);
            }
        }
    }
    Allow { readable: true }
}

/// Turns a start time observed only after the workflow was already running into the
/// value passed to validateWorkflowChild, so the total margin becomes
/// WORKFLOW_CHILD_LATE_START_MARGIN_MS instead of WORKFLOW_CHILD_CLOCK_SKEW_MS.
pub fn late_workflow_started_at(observed_at: f64) -> f64 {
    observed_at - (WORKFLOW_CHILD_LATE_START_MARGIN_MS - WORKFLOW_CHILD_CLOCK_SKEW_MS)
}

/// The log without agents that are not the workflow's own, and the children
/// whose transcripts may be read.
pub(super) fn filter_validated_workflow_log(
    brain_dir: &str,
    session_id: &str,
    log: ParsedWorkflowLog,
    workflow_started_at: Option<f64>,
    exclude_conversation_ids: &HashSet<String>,
) -> (ParsedWorkflowLog, HashSet<String>) {
    let mut decisions: HashMap<Option<String>, WorkflowChildValidation> = HashMap::new();
    let mut readable_child_ids = HashSet::new();
    let mut allowed = |agent: &ParsedWorkflowAgent| {
        let decision = *decisions
            .entry(agent.conversation_id.clone())
            .or_insert_with(|| validate_workflow_child(brain_dir, session_id, agent.conversation_id.as_deref(), workflow_started_at, exclude_conversation_ids));
        if let (WorkflowChildValidation::Allow { readable: true }, Some(id)) = (decision, &agent.conversation_id) {
            readable_child_ids.insert(id.clone());
        }
        decision != WorkflowChildValidation::Reject
    };
    let mut keep = |agents: Vec<ParsedWorkflowAgent>| agents.into_iter().filter(|agent| allowed(agent)).collect::<Vec<_>>();
    let agents = keep(log.agents);
    let phases = log.phases.into_iter().map(|phase| ParsedWorkflowPhase { name: phase.name, agents: keep(phase.agents) }).collect();
    (ParsedWorkflowLog { phases, agents, ..log }, readable_child_ids)
}
