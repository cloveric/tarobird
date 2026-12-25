//! Everything the task page shows about one task.
use tb_engine_api::TaskStatus;
use tb_js::string::head16;
use tb_js::{Value, obj, re};

use super::background::{BackgroundStepRecord, resolve_background_step_status, resolve_workflow_started_at};
use super::files::{SubagentMeta, clean_multiline, clean_multiline_tail, read_session_transcript};
use super::transcript::{MAX_DETAIL_OUTPUT_CHARS, build_transcript_entries, derive_child_summary, resolve_subagent_status, usage_value};
use super::workflow::{
    MAX_DETAIL_LOGS_CHARS, ParsedWorkflowAgent, WorkflowChildValidation, derive_phase_status, filter_validated_workflow_log, strip_internal_log_uri_lines,
    summarize_workflow_progress, validate_workflow_child,
};
use super::{
    MAX_CHILD_TRANSCRIPT_LIST_BYTES, MAX_SHELL_LOG_BYTES, MAX_STEP_OUTPUT_BYTES, MAX_WORKFLOW_LOG_BYTES, ReadAntigravityTasksOptions, Session, agent_status,
    antigravity_shell_task_id, antigravity_subagent_task_id, antigravity_workflow_agent_task_id, antigravity_workflow_task_id, latest_time, read_optional,
    workflow_log,
};

const MAX_CHILD_TRANSCRIPT_DETAIL_BYTES: u64 = 512 * 1024;
const MAX_DETAIL_SCRIPT_CHARS: usize = 32_000;

struct Request<'a> {
    brain_dir: &'a str,
    session_id: &'a str,
    task_id: &'a str,
    options: &'a ReadAntigravityTasksOptions,
}

pub(super) fn read(brain_dir: &str, session_id: &str, task_id: &str, options: &ReadAntigravityTasksOptions) -> Option<Value> {
    if !re!("^[A-Za-z0-9_-]{1,128}$").test(task_id) {
        return None;
    }
    let request = Request { brain_dir, session_id, task_id, options };
    let session = Session::read(brain_dir, session_id)?;
    let subagents = session.metas.iter().filter(|meta| !options.exclude_conversation_ids.contains(&meta.conversation_id));
    if let Some(meta) = subagents.into_iter().find(|meta| antigravity_subagent_task_id(session_id, &meta.conversation_id) == task_id) {
        let latest_message_at = session.latest_message_by_sender.get(&meta.conversation_id).copied();
        return Some(request.subagent(meta, latest_message_at));
    }
    for record in &session.background {
        if !record.is_workflow {
            if antigravity_shell_task_id(session_id, &record.task_key) == task_id {
                return Some(request.shell(record));
            }
        } else if antigravity_workflow_task_id(session_id, &record.task_key) == task_id {
            return Some(request.workflow(record));
        } else if let Some(found) = request.workflow_agent(record) {
            return found;
        }
    }
    None
}

fn filled(text: &str) -> Option<&str> {
    Some(text).filter(|text| !text.is_empty())
}

impl Request<'_> {
    fn subagent(&self, meta: &SubagentMeta, latest_message_at: Option<f64>) -> Value {
        let child = read_session_transcript(self.brain_dir, &meta.conversation_id, MAX_CHILD_TRANSCRIPT_DETAIL_BYTES);
        let steps = child.as_ref().map(|child| child.steps.as_slice()).unwrap_or_default();
        let summary = derive_child_summary(steps);
        let times = [summary.updated_at, latest_message_at, child.as_ref().map(|child| child.mtime_ms)];
        let updated_at = times.into_iter().flatten().fold(meta.mtime_ms, f64::max);
        let status = resolve_subagent_status(meta, &summary, latest_message_at, self.options.live_since(updated_at));
        obj! {
            "id": self.task_id, "label": meta.role.as_deref().or(meta.type_name.as_deref()).unwrap_or("Subagent"), "kind": "subagent",
            "status": status.as_str(), "role" ?: meta.role.as_deref(), "typeName" ?: meta.type_name.as_deref(), "model" ?: summary.model,
            "currentStep" ?: summary.current_step.as_deref().and_then(filled), "output" ?: summary.output.as_deref().and_then(filled),
            "startedAt": summary.started_at.unwrap_or(meta.mtime_ms), "updatedAt": updated_at,
            "truncated" ?: child.as_ref().filter(|child| child.truncated).map(|_| true), "usage" ?: summary.usage.map(usage_value),
            "entries": build_transcript_entries(steps),
        }
    }

    /// The outer `None`: the task is not an agent of this workflow.
    fn workflow_agent(&self, record: &BackgroundStepRecord) -> Option<Option<Value>> {
        let log = read_optional(record.log_path.as_ref(), MAX_WORKFLOW_LOG_BYTES, false);
        let output = if log.is_none() { read_optional(record.output_path.as_ref(), MAX_STEP_OUTPUT_BYTES, false) } else { None };
        let parsed = workflow_log(record, log.as_ref(), output.as_ref())?;
        let wanted = |agent: &&ParsedWorkflowAgent| antigravity_workflow_agent_task_id(self.session_id, &record.task_key, &agent.key) == self.task_id;
        let agent = parsed.agents.iter().find(wanted)?;
        let child_id = agent.conversation_id.as_deref();
        let started_at = resolve_workflow_started_at(record);
        let validation = validate_workflow_child(self.brain_dir, self.session_id, child_id, started_at, &self.options.exclude_conversation_ids);
        let WorkflowChildValidation::Allow { readable } = validation else { return Some(None) };
        let output = output.or_else(|| read_optional(record.output_path.as_ref(), MAX_STEP_OUTPUT_BYTES, false));
        let workflow_updated_at = latest_time(record, log.as_ref(), output.as_ref());
        let workflow_status = resolve_background_step_status(record, output.as_ref(), Some(&parsed), self.options.live_since(workflow_updated_at));

        let child = child_id.filter(|_| readable).and_then(|id| read_session_transcript(self.brain_dir, id, MAX_CHILD_TRANSCRIPT_DETAIL_BYTES));
        let steps = child.as_ref().map(|child| child.steps.as_slice()).unwrap_or_default();
        let summary = derive_child_summary(steps);
        let updated_at = [summary.updated_at, child.as_ref().map(|child| child.mtime_ms)].into_iter().flatten().fold(record.updated_at, f64::max);
        Some(Some(obj! {
            "id": self.task_id, "label": agent.role.as_str(), "kind": "subagent",
            "status": agent_status(agent.status, workflow_status, self.options.worker_live).as_str(), "role": agent.role.as_str(),
            "typeName" ?: agent.type_name.as_deref(), "model" ?: summary.model, "phase" ?: filled(&agent.phase),
            "parentId": antigravity_workflow_task_id(self.session_id, &record.task_key),
            "currentStep" ?: summary.current_step.as_deref().and_then(filled), "startedAt" ?: summary.started_at.or(record.started_at),
            "updatedAt": updated_at, "output" ?: agent.result_preview.as_deref().map(|text| clean_multiline(text, MAX_DETAIL_OUTPUT_CHARS)),
            "truncated" ?: child.as_ref().filter(|child| child.truncated).map(|_| true), "usage" ?: summary.usage.map(usage_value),
            "entries": build_transcript_entries(steps),
        }))
    }

    fn workflow(&self, record: &BackgroundStepRecord) -> Value {
        let log = read_optional(record.log_path.as_ref(), MAX_WORKFLOW_LOG_BYTES, false);
        let output = read_optional(record.output_path.as_ref(), MAX_STEP_OUTPUT_BYTES, false);
        let updated_at = latest_time(record, log.as_ref(), output.as_ref());
        let validated = workflow_log(record, log.as_ref(), output.as_ref()).map(|log| {
            let started_at = resolve_workflow_started_at(record);
            filter_validated_workflow_log(self.brain_dir, self.session_id, log, started_at, &self.options.exclude_conversation_ids)
        });
        let parsed = validated.as_ref().map(|(log, _)| log);
        let status = resolve_background_step_status(record, output.as_ref(), parsed, self.options.live_since(updated_at));
        let (phase, progress) = summarize_workflow_progress(parsed, status);

        let mut phases: Vec<Value> = Vec::new();
        if let Some((log, readable)) = &validated {
            for (index, phase) in log.phases.iter().enumerate().take(32) {
                let mut statuses: Vec<TaskStatus> = Vec::new();
                let mut agents: Vec<Value> = Vec::new();
                for agent in phase.agents.iter().take(64) {
                    let child_id = agent.conversation_id.as_ref().filter(|id| readable.contains(*id));
                    let child = child_id.and_then(|id| read_session_transcript(self.brain_dir, id, MAX_CHILD_TRANSCRIPT_LIST_BYTES));
                    let summary = child.map(|child| derive_child_summary(&child.steps)).unwrap_or_default();
                    let agent_status = agent_status(agent.status, status, self.options.worker_live);
                    statuses.push(agent_status);
                    agents.push(obj! {
                        "taskId": antigravity_workflow_agent_task_id(self.session_id, &record.task_key, &agent.key), "label": agent.role.as_str(),
                        "role": agent.role.as_str(), "typeName" ?: agent.type_name.as_deref(), "model" ?: summary.model,
                        "status": agent_status.as_str(), "currentStep" ?: summary.current_step.as_deref().and_then(filled),
                        "resultPreview" ?: agent.result_preview.as_deref(), "inspectable": agent.conversation_id.is_some(),
                    });
                }
                let status = derive_phase_status(&statuses, status, index + 1 == log.phases.len());
                phases.push(obj! { "name": phase.name.as_str(), "status": status.as_str(), "agents": agents });
            }
        }

        let raw_output = parsed
            .and_then(|log| log.output.clone())
            .or_else(|| output.as_ref().filter(|output| !output.text.is_empty()).map(|output| strip_internal_log_uri_lines(&output.text)))
            .or_else(|| {
                record.completion_message.as_ref().filter(|message| !message.content.is_empty()).map(|message| strip_internal_log_uri_lines(&message.content))
            });
        let output_text = raw_output.map(|text| clean_multiline(&text, MAX_DETAIL_OUTPUT_CHARS));
        let truncated = [&log, &output].into_iter().flatten().any(|read| read.truncated);
        obj! {
            "id": self.task_id, "label": record.label.as_str(), "kind": "workflow", "status": status.as_str(), "phase" ?: phase,
            "currentStep" ?: progress.as_deref().and_then(filled).map(|progress| head16(progress, 500)), "startedAt" ?: record.started_at,
            "updatedAt": updated_at, "script" ?: record.script.as_deref().map(|script| clean_multiline(script, MAX_DETAIL_SCRIPT_CHARS)),
            "logs" ?: parsed.and_then(|log| filled(&log.logs)), "output" ?: output_text.as_deref().and_then(filled),
            "truncated" ?: truncated.then_some(true), "phases" ?: (!phases.is_empty()).then_some(phases),
        }
    }

    /// Background shell task (`run_command`).
    fn shell(&self, record: &BackgroundStepRecord) -> Value {
        let log = read_optional(record.log_path.as_ref(), MAX_SHELL_LOG_BYTES, true);
        let output = read_optional(record.output_path.as_ref(), MAX_STEP_OUTPUT_BYTES, true);
        let head = output.as_ref().filter(|output| output.truncated).and_then(|_| read_optional(record.output_path.as_ref(), 4096, false));
        let updated_at = latest_time(record, log.as_ref(), output.as_ref());
        let status = resolve_background_step_status(record, head.as_ref().or(output.as_ref()), None, self.options.live_since(updated_at));
        let tail = |text: &str, max: usize| clean_multiline_tail(&strip_internal_log_uri_lines(text), max);
        let logs = log.as_ref().map(|log| tail(&log.text, MAX_DETAIL_LOGS_CHARS)).unwrap_or_default();
        let message = record.completion_message.as_ref().map_or("", |message| message.content.as_str());
        let text = output.as_ref().and_then(|output| filled(&output.text)).unwrap_or(message);
        let shown = tail(text, MAX_DETAIL_OUTPUT_CHARS);
        let truncated = logs.1 || shown.1 || [&log, &output].into_iter().flatten().any(|read| read.truncated);
        obj! {
            "id": self.task_id, "label": record.label.as_str(), "kind": "shell", "status": status.as_str(), "startedAt" ?: record.started_at,
            "updatedAt": updated_at, "commandLine" ?: record.command_line.as_deref(), "logs" ?: filled(&logs.0), "output" ?: filled(&shown.0),
            "truncated" ?: truncated.then_some(true),
        }
    }
}
