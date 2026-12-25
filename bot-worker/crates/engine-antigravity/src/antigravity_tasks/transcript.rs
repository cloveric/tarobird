//! What a transcript says about the conversation: its summary, its state and
//! the steps as the task page shows them.
use std::collections::{HashMap, HashSet};

use tb_engine_api::TaskStatus;
use tb_js::json::number_text;
use tb_js::string::{head16, trim};
use tb_js::{Value, json, obj, re};

use super::files::{SubagentMeta, TranscriptStep, TranscriptToolCall, clean_multiline, clean_single_line, non_empty_line, result_text, step_key, unix_lines};
use super::workflow::strip_internal_log_uri_lines;

const MAX_DETAIL_ENTRIES: usize = 120;
pub(super) const MAX_DETAIL_OUTPUT_CHARS: usize = 32_000;
const MAX_DETAIL_ENTRY_TEXT_CHARS: usize = 8_000;
const MAX_DETAIL_ENTRY_OUTPUT_CHARS: usize = 6_000;

pub fn summarize_tool_call(call: &TranscriptToolCall) -> String {
    const SUMMARIES: [(&str, usize); 9] = [
        ("toolSummary", 180),
        ("Description", 180),
        ("Role", 120),
        ("CommandLine", 180),
        ("Path", 180),
        ("Query", 180),
        ("query", 180),
        ("Url", 180),
        ("Message", 180),
    ];
    match SUMMARIES.iter().find_map(|(key, max)| non_empty_line(call.arg(key), *max)) {
        Some(summary) => format!("{}: {summary}", call.name),
        None => call.name.clone(),
    }
}

pub fn strip_step_timestamps(content: &str) -> String {
    let content = unix_lines(content);
    let lines = content.split('\n').skip_while(|line| re!(r"^(?:Created At|Completed At):\s*", "i").test(line));
    trim(&lines.collect::<Vec<_>>().join("\n")).to_owned()
}

/// The request inside a user or system step, and whether another agent sent it.
fn extract_user_request_entry(content: &str) -> (String, bool) {
    let inside = |found: Option<&str>| found.map(trim).filter(|text| !text.is_empty()).map(str::to_owned);
    let request = re!(r"<USER_REQUEST>\s*([\s\S]*?)\s*<\/USER_REQUEST>", "i").exec(content);
    if let Some(request) = inside(request.as_ref().and_then(|found| found.get(1))) {
        let unwrapped = re!(r"^<user_message>\s*([\s\S]*?)\s*<\/user_message>$", "i").exec(&request);
        return (trim(unwrapped.as_ref().and_then(|found| found.get(1)).unwrap_or(&request)).to_owned(), false);
    }
    // Match the innermost <SYSTEM_MESSAGE>...</SYSTEM_MESSAGE> so preamble prose
    // ("The following is a <SYSTEM_MESSAGE> not actually sent by the user...") is never captured.
    let system = re!(r"<SYSTEM_MESSAGE>(?![\s\S]*<SYSTEM_MESSAGE>)\s*([\s\S]*?)\s*<\/SYSTEM_MESSAGE>", "i").exec(content);
    if let Some(inner) = inside(system.as_ref().and_then(|found| found.get(1))) {
        let delegated = re!(r"^\[Message\]\s+[^\n]*?\bcontent=([\s\S]+)$", "i").exec(&inner);
        return match inside(delegated.as_ref().and_then(|found| found.get(1))) {
            Some(text) => (text, true),
            None => (inner, false),
        };
    }
    (trim(content).to_owned(), false)
}

fn normalize_step_status(raw: &str) -> &'static str {
    match raw {
        "RUNNING" | "IN_PROGRESS" | "PENDING" => "running",
        "DONE" | "COMPLETED" | "SUCCESS" => "done",
        "ERROR" | "FAILED" | "CANCELLED" | "CANCELED" => "error",
        _ => "unknown",
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChildSummary {
    pub model: Option<String>,
    pub current_step: Option<String>,
    pub output: Option<String>,
    pub started_at: Option<f64>,
    pub updated_at: Option<f64>,
    pub last_step: Option<TranscriptStep>,
    pub latest_input_at: Option<f64>,
    /// Input, output and cached tokens.
    pub usage: Option<(f64, f64, f64)>,
}

pub(super) fn usage_value(usage: (f64, f64, f64)) -> Value {
    json!({ "inputTokens": usage.0, "outputTokens": usage.1, "cachedTokens": usage.2 })
}

pub fn derive_child_summary(steps: &[TranscriptStep]) -> ChildSummary {
    let mut summary = ChildSummary::default();
    let (mut last_sent_message, mut last_assistant_text) = (None, None);
    let mut usage = (0.0, 0.0, 0.0);
    let mut has_usage = false;
    for step in steps {
        if let Some(created_at) = step.created_at {
            summary.started_at = Some(summary.started_at.map_or(created_at, |known| known.min(created_at)));
            summary.updated_at = Some(summary.updated_at.map_or(created_at, |known| known.max(created_at)));
            if matches!(step.kind.as_str(), "USER_INPUT" | "SYSTEM_MESSAGE") {
                summary.latest_input_at = Some(created_at);
            }
        }
        if step.model.is_some() {
            summary.model.clone_from(&step.model);
        }
        if step.is_planner() {
            let sent = step.tool_calls.iter().filter(|call| call.name == "send_message").filter_map(|call| call.arg("Message")?.as_str());
            last_sent_message = sent.map(trim).rfind(|text| !text.is_empty()).or(last_sent_message);
            last_assistant_text = step.text().or(last_assistant_text);
        }
        if step.input_tokens.or(step.output_tokens).or(step.cached_tokens).is_some() {
            has_usage = true;
            usage.0 += step.input_tokens.unwrap_or(0.0);
            usage.1 += step.output_tokens.unwrap_or(0.0);
            usage.2 += step.cached_tokens.unwrap_or(0.0);
        }
    }

    for (index, step) in steps.iter().enumerate().rev() {
        if step.is_planner() {
            if let Some(call) = step.tool_calls.last() {
                let result = call.arg("result").filter(|_| call.name == "finish");
                let text = result.map_or_else(|| summarize_tool_call(call), |result| result_text(result, false));
                summary.current_step = Some(clean_single_line(&text, 500));
                break;
            }
            if let Some(text) = step.text() {
                let cleaned = clean_single_line(text, 500);
                let trivial = re!(r"^(?:done|ok|completed|finished|sent(?:\s+[^.!\n]{0,80})?)\.?$", "i");
                if last_sent_message.is_some() && trivial.test(&cleaned) {
                    continue;
                }
                summary.current_step = Some(cleaned);
                break;
            }
            if let Some(thinking) = &step.thinking {
                summary.current_step = Some(clean_single_line(thinking, 500));
                break;
            }
        } else if step.is_generic() && step.status == "RUNNING" {
            // Find its invoking planner tool call if available.
            let planner = steps[..index].iter().rev().find(|candidate| candidate.is_planner() && !candidate.tool_calls.is_empty());
            let matched = planner.and_then(|planner| {
                let offset = step.step_index - planner.step_index - 1.0;
                (offset >= 0.0 && offset.fract() == 0.0).then(|| planner.tool_calls.get(offset as usize)).flatten()
            });
            if let Some(call) = matched {
                summary.current_step = Some(clean_single_line(&summarize_tool_call(call), 500));
                break;
            }
        }
    }
    summary.output = last_sent_message.or(last_assistant_text).map(|text| clean_multiline(text, MAX_DETAIL_OUTPUT_CHARS));
    summary.last_step = steps.last().cloned();
    summary.usage = has_usage.then_some(usage);
    summary
}

pub fn resolve_subagent_status(meta: &SubagentMeta, summary: &ChildSummary, latest_parent_message_at: Option<f64>, worker_live: bool) -> TaskStatus {
    let says = |words: &[&str]| words.iter().any(|word| meta.state.contains(word));
    if says(&["KILL", "STOP", "DEAD", "CANCEL"]) {
        return TaskStatus::Stopped;
    }
    if says(&["ERROR", "FAIL"]) {
        return TaskStatus::Error;
    }
    if says(&["DONE", "COMPLETE", "FINISH"]) {
        return TaskStatus::Done;
    }
    if let Some(last) = &summary.last_step {
        if last.failed() && (last.is_planner() || !worker_live) {
            return TaskStatus::Error;
        }
        if last.is_planner() && last.status == "DONE" && last.tool_calls.is_empty() {
            return TaskStatus::Done;
        }
        // Check if finish tool completed.
        if last.is_generic() && last.status == "DONE" && re!(r"^Task is complete\.", "i").test(&strip_step_timestamps(last.content.as_deref().unwrap_or(""))) {
            return TaskStatus::Done;
        }
        let has_pending_tool_calls = last.is_planner() && !last.tool_calls.is_empty();
        if let Some(message_at) = latest_parent_message_at
            && summary.latest_input_at.is_none_or(|input_at| message_at >= input_at)
            && !has_pending_tool_calls
            // No newer transcript steps.
            && summary.updated_at.is_none_or(|updated_at| message_at >= updated_at - 1000.0)
            && !matches!(last.status.as_str(), "RUNNING" | "PENDING")
            && !last.failed()
        {
            return TaskStatus::Done;
        }
    } else if latest_parent_message_at.is_some() {
        return TaskStatus::Done;
    }
    if worker_live { TaskStatus::Running } else { TaskStatus::Stopped }
}

struct Entry<'a> {
    step: &'a TranscriptStep,
    suffix: &'static str,
    kind: &'static str,
    title: &'static str,
}

impl Entry<'_> {
    fn text(self, text: String) -> Value {
        obj! {
            "id": format!("s{}_{}", number_text(self.step.step_index), self.suffix), "kind": self.kind, "title": self.title, "text": text,
            "status": normalize_step_status(&self.step.status), "createdAt" ?: self.step.created_at,
        }
    }
}

/// `EngineTaskDetailEntry[]`
pub(super) fn build_transcript_entries(steps: &[TranscriptStep]) -> Vec<Value> {
    let step_by_index: HashMap<u64, &TranscriptStep> = steps.iter().map(|step| (step_key(step.step_index), step)).collect();
    let mut consumed_generic: HashSet<u64> = HashSet::new();
    let mut entries: Vec<Value> = Vec::new();
    let entry = |step, suffix, kind, title| Entry { step, suffix, kind, title };
    let stripped = |content: &str| strip_internal_log_uri_lines(&strip_step_timestamps(content));

    for step in steps {
        let content = step.content.as_deref().unwrap_or("");
        let failed = step.failed();
        match step.kind.as_str() {
            "USER_INPUT" => {
                let prompt = clean_multiline(&extract_user_request_entry(content).0, MAX_DETAIL_ENTRY_TEXT_CHARS);
                if !prompt.is_empty() {
                    entries.push(entry(step, "prompt", "system", "Prompt").text(prompt));
                }
            }
            "SYSTEM_MESSAGE" => {
                let (text, is_delegated_message) = extract_user_request_entry(content);
                let body = clean_multiline(&text, MAX_DETAIL_ENTRY_TEXT_CHARS);
                if !body.is_empty() && !re!("^The following is a <SYSTEM_MESSAGE>", "i").test(&body) {
                    let title = match (is_delegated_message, step.step_index == 0.0) {
                        (true, true) => "Prompt",
                        (true, false) => "Message",
                        _ => "System",
                    };
                    entries.push(entry(step, "sys", "system", title).text(body));
                }
            }
            "PLANNER_RESPONSE" => {
                let thought = step.thinking.as_deref().map(|text| clean_multiline(text, MAX_DETAIL_ENTRY_TEXT_CHARS)).unwrap_or_default();
                if !thought.is_empty() {
                    entries.push(entry(step, "think", "thinking", "Thinking").text(thought));
                }
                for (index, call) in step.tool_calls.iter().enumerate() {
                    let paired_key = step_key(step.step_index + 1.0 + index as f64);
                    let paired = step_by_index.get(&paired_key).filter(|paired| paired.is_generic());
                    if paired.is_some() {
                        consumed_generic.insert(paired_key);
                    }
                    let output = tool_output(call, paired.and_then(|paired| paired.content.as_deref()).map(stripped));
                    entries.push(obj! {
                        "id": format!("s{}_t{index}", number_text(step.step_index)), "kind": "tool", "toolName": head16(&call.name, 128),
                        "title": clean_single_line(&summarize_tool_call(call), 300),
                        "status": normalize_step_status(&paired.map_or(step, |paired| paired).status), "output" ?: output,
                        "createdAt" ?: paired.and_then(|paired| paired.created_at).or(step.created_at),
                    });
                }
                let text = step.text().map(|text| clean_multiline(text, MAX_DETAIL_ENTRY_TEXT_CHARS)).unwrap_or_default();
                if !text.is_empty() {
                    let (kind, title) = if failed { ("error", "Error") } else { ("message", "Output") };
                    entries.push(entry(step, "msg", kind, title).text(text));
                }
            }
            "GENERIC" if !consumed_generic.contains(&step_key(step.step_index)) => {
                let text = clean_multiline(&stripped(content), MAX_DETAIL_ENTRY_TEXT_CHARS);
                if !text.is_empty() {
                    let (kind, title) = if failed { ("error", "Error") } else { ("system", "Step") };
                    entries.push(entry(step, "gen", kind, title).text(text));
                }
            }
            _ => {}
        }
    }
    entries.drain(..entries.len().saturating_sub(MAX_DETAIL_ENTRIES));
    entries
}

/// What a tool call gave back, from its own step or its arguments.
fn tool_output(call: &TranscriptToolCall, paired_content: Option<String>) -> Option<String> {
    let clean = |text: &str| Some(clean_multiline(text, MAX_DETAIL_ENTRY_OUTPUT_CHARS)).filter(|text| !text.is_empty());
    let output = paired_content.and_then(|content| clean(&content));
    let says = |pattern: &tb_js::Regex| output.as_deref().is_none_or(|output| pattern.test(output));
    let better = match call.name.as_str() {
        "finish" if says(&re!(r"^Task is complete\.", "i")) => call.arg("result").and_then(|result| clean(&result_text(result, true))),
        "send_message" if says(&re!(r"^Message sent(?:\s+to\b.*)?$", "i")) => call.arg("Message").and_then(Value::as_str).and_then(clean),
        _ => None,
    };
    better.or(output)
}
