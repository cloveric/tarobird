//! Codex thread items as tool events for the run card. Field names vary across
//! Codex versions, so every extraction is best-effort and guarded; unknown
//! items give nothing.
use serde::Serialize;
use tb_engine_api::{AdapterUsage, FileChange, ToolProgress, ToolResult, ToolUse, WebSource};
use tb_js::json::{ValueExt, stringify};
use tb_js::string::trim;
use tb_js::{Value, json, obj};

use crate::agent_states::bounded_codex_agent_states;
use tb_engine_kit::recorded_diff::{PatchSide, whole_file_patch};
use tb_engine_kit::usage_pricing::{CodexPricing, CodexTokens, codex_usage};

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexToolItem {
    pub tool_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_input: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<Vec<FileChange>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<WebSource>>,
    pub is_error: bool,
}

impl CodexToolItem {
    pub fn started(self, session_id: Option<String>) -> ToolUse {
        ToolUse { tool_name: self.tool_name, tool_input: self.tool_input, tool_use_id: self.tool_use_id, session_id }
    }

    pub fn finished(self, session_id: Option<String>) -> ToolResult {
        ToolResult {
            exit_code: self.exit_code,
            duration_ms: self.duration_ms,
            truncated: self.truncated,
            changes: self.changes,
            sources: self.sources,
            tool_use_id: self.tool_use_id,
            tool_name: Some(self.tool_name),
            output: self.output,
            is_error: Some(self.is_error),
            session_id,
        }
    }
}

/// `(request id, tool input)` of a question the agent asked without waiting.
pub fn extract_codex_async_user_input_request(item: &Value) -> Option<(Option<String>, Value)> {
    if item.str_prop("type") != Some("agentMessage") || item.str_prop("delivery") != Some("async") {
        return None;
    }
    let questions = item.arr_prop("questions").filter(|questions| !questions.is_empty())?;
    let request_id = item.str_prop("id").filter(|id| !id.is_empty()).map(str::to_owned);
    Some((request_id, json!({ "questions": questions })))
}

/// The first of `keys` that holds a text with more than white space.
fn text<'a>(item: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| item.str_prop(key).filter(|value| !trim(value).is_empty()))
}

fn number(item: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| item.f64_prop(key))
}

/// `value ?? undefined`
fn given<'a>(item: &'a Value, key: &str) -> Option<&'a Value> {
    item.prop(key).filter(|value| !value.is_null())
}

fn output(item: &Value) -> Option<String> {
    text(item, &["output", "result"]).map(str::to_owned).or_else(|| {
        given(item, "error").or_else(|| given(item, "result")).map(|value| match value {
            Value::String(text) => text.clone(),
            value => stringify(value),
        })
    })
}

fn changes(item: &Value) -> Vec<FileChange> {
    let change = |value: &Value| {
        let (path, diff) = (value.str_prop("path")?, value.str_prop("diff")?);
        let kind = value.prop("kind").and_then(|kind| if kind.is_object() { kind.str_prop("type") } else { kind.as_str() });
        let diff = match kind {
            Some("add") => whole_file_patch(diff, PatchSide::Add, None),
            Some("delete") if !diff.is_empty() => whole_file_patch(diff, PatchSide::Delete, None),
            _ => diff.to_owned(),
        };
        Some(FileChange { path: path.to_owned(), diff })
    };
    item.arr_prop("changes").into_iter().flatten().filter_map(change).collect()
}

fn sources(item: &Value) -> Option<Vec<WebSource>> {
    let (sources, results) = (item.arr_prop("sources"), item.arr_prop("results"));
    if sources.is_none() && results.is_none() {
        return None;
    }
    let results = results.into_iter().flatten().filter(|value| value.str_prop("type") == Some("text_result"));
    let source = |value: &Value| {
        let field = |key: &str| value.str_prop(key).map(str::to_owned);
        Some(WebSource { url: field("url")?, title: field("title"), ref_id: field("ref_id") })
    };
    Some(sources.into_iter().flatten().chain(results).filter_map(source).collect())
}

pub fn is_web_search_item(item: &Value) -> bool {
    matches!(item.str_prop("type"), Some("webSearch" | "web_search"))
}

/// Map a Codex app-server item to a tool event for the run card.
pub fn extract_codex_tool_item(item: &Value) -> Option<CodexToolItem> {
    let kind = item.str_prop("type")?;
    let tool_use_id = item.str_prop("id").filter(|id| !id.is_empty()).map(str::to_owned);
    let is_error = matches!(text(item, &["status"]), Some("failed" | "error" | "declined" | "cancelled"))
        || item.bool_prop("isError") == Some(true)
        || item.prop("result").and_then(|result| result.bool_prop("isError")) == Some(true)
        || given(item, "error").is_some();
    let base = CodexToolItem { tool_use_id, is_error, ..CodexToolItem::default() };
    match kind {
        "collabAgentToolCall" => {
            let action = text(item, &["tool"]);
            let receivers: Vec<&str> = item.arr_prop("receiverThreadIds").into_iter().flatten().filter_map(Value::as_str).collect();
            let description: Vec<&str> = action.iter().chain(&receivers).copied().filter(|part| !part.is_empty()).collect();
            let states = bounded_codex_agent_states(item.prop("agentsStates"));
            Some(CodexToolItem {
                tool_name: "CodexAgent".to_owned(),
                tool_input: Some(obj! {
                    "action" ?: action, "receiverThreadIds": receivers, "description": description.join(" · "),
                    "prompt" ?: text(item, &["prompt"]), "model" ?: text(item, &["model"]), "effort" ?: text(item, &["reasoningEffort"]),
                }),
                output: states.output,
                truncated: states.truncated,
                ..base
            })
        }
        "commandExecution" | "command_execution" => {
            let exit_code = number(item, &["exitCode", "exit_code"]);
            let command = text(item, &["command", "cmd"]);
            Some(CodexToolItem {
                tool_name: "Bash".to_owned(),
                tool_input: command.map(|command| obj! { "command": command, "commandActions" ?: item.arr_prop("commandActions") }),
                output: text(item, &["aggregatedOutput", "aggregated_output", "output", "stdout"]).map(str::to_owned),
                exit_code: exit_code.map(|code| code as i64),
                duration_ms: number(item, &["durationMs", "duration_ms"]),
                is_error: is_error || exit_code.is_some_and(|code| code != 0.0),
                ..base
            })
        }
        "fileChange" | "file_change" => {
            let changes = changes(item);
            let path = text(item, &["path", "file_path"]).or_else(|| changes.first().map(|change| change.path.as_str()));
            Some(CodexToolItem {
                tool_name: "Edit".to_owned(),
                tool_input: path.map(|path| json!({ "file_path": path })),
                output: text(item, &["summary", "output"]).map(str::to_owned),
                changes: (!changes.is_empty()).then_some(changes),
                ..base
            })
        }
        "mcpToolCall" | "mcp_tool_call" => {
            let tool_name = match (text(item, &["server"]), text(item, &["tool", "name"])) {
                (Some(server), Some(tool)) => format!("{server}.{tool}"),
                (None, Some(tool)) => tool.to_owned(),
                (_, None) => "MCP tool".to_owned(),
            };
            let tool_input = given(item, "arguments").or_else(|| given(item, "input")).cloned();
            Some(CodexToolItem { tool_name, tool_input, output: output(item), ..base })
        }
        "webSearch" | "web_search" => {
            let action = item.prop("action").filter(|action| action.truthy());
            Some(CodexToolItem {
                tool_name: "WebSearch".to_owned(),
                tool_input: text(item, &["query"]).map(|query| obj! { "query": query, "action" ?: action }),
                sources: sources(item),
                output: output(item),
                ..base
            })
        }
        // Codex's plan/checklist — render it like Claude's TodoWrite plan panel.
        "plan" | "update_plan" => {
            let todos = codex_plan_todos(["plan", "steps", "items"].iter().find_map(|key| given(item, key)))?;
            let tool_input = Some(json!({ "todos": todos }));
            Some(CodexToolItem { tool_name: "TodoWrite".to_owned(), tool_input, is_error: false, ..base })
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexTodo {
    pub content: String,
    pub status: String,
    pub active_form: String,
}

/// Convert Codex plan steps (`[{step, status}]`, status pending/in_progress/
/// completed) into the TodoWrite todo shape the run card's plan panel renders.
/// `None` when there is nothing usable. Field access is defensive because
/// Codex's payload shape varies across versions.
pub fn codex_plan_todos(plan: Option<&Value>) -> Option<Vec<CodexTodo>> {
    let steps = plan.and_then(|plan| plan.as_array().or_else(|| plan.arr_prop("steps")))?;
    let todos: Vec<CodexTodo> = steps
        .iter()
        .filter_map(|step| {
            let content = trim(["step", "content", "text"].iter().find_map(|key| step.str_prop(key))?).to_owned();
            let status = step.str_prop("status").unwrap_or("pending").to_owned();
            (!content.is_empty()).then(|| CodexTodo { active_form: content.clone(), content, status })
        })
        .collect();
    (!todos.is_empty()).then_some(todos)
}

/// A line of TaroBird's own about a tool that still runs, apart from its output.
pub fn progress(tool_use_id: &str, text: String, session_id: Option<String>) -> ToolProgress {
    ToolProgress { tool_use_id: tool_use_id.to_owned(), text, delta: false, session_id }
}

/// `one_request`: the counts are those of a single model call.
pub fn read_adapter_usage(usage: Option<&Value>, pricing: Option<&CodexPricing>, one_request: bool) -> Option<AdapterUsage> {
    let usage = usage?;
    let tokens = |keys: &[&str]| number(usage, keys).map(|count| count as u64);
    let input = tokens(&["inputTokens", "input_tokens", "promptTokens", "prompt_tokens"]);
    let output = tokens(&["outputTokens", "output_tokens", "completionTokens", "completion_tokens"]);
    let cached = tokens(&["cachedTokens", "cached_tokens", "cachedInputTokens", "cached_input_tokens"]);
    let cost_usd = number(usage, &["costUsd", "cost_usd"]);
    if input.is_none() && output.is_none() && cached.is_none() && cost_usd.is_none() {
        return None;
    }
    let raw = CodexTokens {
        input_tokens: input.unwrap_or(0),
        output_tokens: output.unwrap_or(0),
        cached_tokens: Some(cached.unwrap_or(0)),
        cache_write_tokens: tokens(&["cacheWriteInputTokens", "cache_write_input_tokens"]).unwrap_or(0),
        cost_usd,
    };
    // Native Codex uses cachedInputTokens. Legacy compatible servers may
    // instead send already separated cachedTokens with no inclusion signal.
    if raw.cached_tokens != Some(0) && usage.prop("cachedInputTokens").is_none() && usage.prop("cached_input_tokens").is_none() {
        return Some(AdapterUsage {
            input_tokens: raw.input_tokens,
            output_tokens: raw.output_tokens,
            cached_tokens: raw.cached_tokens,
            cost_usd,
            ..AdapterUsage::default()
        });
    }
    Some(codex_usage(raw, pricing.filter(|_| input.is_some() && output.is_some()), one_request))
}

pub fn read_turn_usage(turn: Option<&Value>, pricing: &CodexPricing) -> Option<AdapterUsage> {
    let turn = turn?;
    let read = |usage| read_adapter_usage(usage, Some(pricing), false);
    read(turn.prop("usage")).or_else(|| read(Some(turn)))
}
