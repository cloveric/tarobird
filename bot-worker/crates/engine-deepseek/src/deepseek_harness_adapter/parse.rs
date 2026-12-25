//! Reads what the harness sends. Nothing here keeps state.
use std::rc::Rc;

use indexmap::IndexMap;
use tb_engine_api::{AdapterUsage, FileChange, ToolResult};
use tb_engine_kit::adapter_usage::add_usage;
use tb_engine_kit::recorded_diff::{PatchSide, whole_file_patch};
use tb_engine_kit::turn_retry::EngineRetryReason;
use tb_engine_kit::usage_pricing::deep_seek_usage_at;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{JsError, Value, json, re};

use super::configuration::DeepSeekHarnessModelSelection;
use crate::clock;
use crate::deepseek_app_tools::GoalRef;
use crate::deepseek_harness_protocol::{RPC_ERROR, RpcFailure};

/// Reading a property of it gives nothing, like an empty object.
pub(super) const NOTHING: &Value = &Value::Null;

pub(super) fn object(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| value.is_object())
}

/// Turns, steps and sequence numbers. They are whole in every real message.
pub(super) fn whole(value: &Value, key: &str) -> Option<i64> {
    value.f64_prop(key).map(|number| number as i64)
}

/// The text of a property when it is not empty.
pub(super) fn some_text(value: &Value, key: &str) -> Option<String> {
    value.str_prop(key).filter(|text| !text.is_empty()).map(str::to_owned)
}

pub(super) fn abort_error() -> JsError {
    JsError::class(&["AbortError", "Error"], "DeepSeek Harness turn was aborted")
}

pub(super) struct ToolCall {
    pub name: String,
    /// Absent when the call carried no arguments at all.
    pub input: Option<Value>,
}

/// Arguments arrive as JSON text; what is not JSON stays text.
pub(super) fn parse_json_value(value: Option<&Value>) -> Option<Value> {
    match value? {
        Value::String(text) => Some(tb_js::json::parse(text).unwrap_or_else(|_| Value::String(text.clone()))),
        other => Some(other.clone()),
    }
}

#[derive(Clone)]
pub(super) struct Usage {
    /// The model that answered, which may differ from the selected one; empty
    /// when the harness names it in a way that cannot be read.
    pub source: Option<DeepSeekHarnessModelSelection>,
    pub observed_at: i64,
    input: f64,
    output: f64,
    cache_read: f64,
    cache_write: f64,
}

pub(super) fn parse_usage(value: Option<&Value>) -> Option<Usage> {
    let value = value?;
    Some(Usage {
        source: None,
        observed_at: clock::now_ms(),
        input: value.f64_prop("inputTokens")?,
        output: value.f64_prop("outputTokens")?,
        cache_read: value.f64_prop("cacheReadTokens").unwrap_or(0.0),
        cache_write: value.f64_prop("cacheWriteTokens").unwrap_or(0.0),
    })
}

pub(super) fn aggregate_usage<'a>(usages: impl Iterator<Item = &'a Usage>, selected: Option<&DeepSeekHarnessModelSelection>) -> Option<AdapterUsage> {
    usages.fold(None, |total, usage| {
        let step = AdapterUsage {
            input_tokens: usage.input as u64,
            output_tokens: usage.output as u64,
            cached_tokens: Some((usage.cache_read + usage.cache_write) as u64),
            ..AdapterUsage::default()
        };
        // This provider publishes no separate write price.
        let model = usage.source.as_ref().or(selected).filter(|_| usage.cache_write == 0.0);
        let priced = match model {
            Some(model) => deep_seek_usage_at(step, model.provider.as_deref(), model.model.as_deref(), usage.observed_at),
            None => step,
        };
        add_usage(total, Some(priced))
    })
}

/// Harness 0.2.1 LLM failure codes that its own retry policy treats as
/// transient. QUOTA, ACCOUNT_QUOTA, credentials, context and EMPTY_RESPONSE stay fatal.
pub fn deepseek_transient_retry_reason(failure: &Value) -> Option<EngineRetryReason> {
    let status = failure.f64_prop("status");
    match failure.str_prop("code")? {
        "RATE_LIMIT" => Some(EngineRetryReason::RateLimit),
        "SERVER" if status == Some(503.0) || status == Some(529.0) => Some(EngineRetryReason::Capacity),
        "SERVER" | "TRANSPORT" | "TIMEOUT" => Some(EngineRetryReason::Connection),
        _ => None,
    }
}

fn blocks(content: Option<&Value>) -> impl Iterator<Item = &Value> {
    content.and_then(Value::as_array).into_iter().flatten().filter(|block| block.is_object())
}

/// Texts of one kind of block, one per line.
fn joined(content: Option<&Value>, kind: &str) -> String {
    let texts: Vec<_> = blocks(content)
        .filter(|block| block.str_prop("type") == Some(kind))
        .filter_map(|block| block.str_prop("text"))
        .filter(|text| !text.is_empty())
        .collect();
    texts.join("\n")
}

/// The content of a complete assistant message.
pub(super) struct MessageContent {
    pub text: String,
    pub reasoning: String,
    /// Such a message narrates work; it is not the final reply.
    pub calls_tools: bool,
}

impl MessageContent {
    pub fn of(data: &Value) -> Self {
        let content = data.prop("message").and_then(|message| message.prop("content"));
        Self {
            text: joined(content, "text"),
            reasoning: joined(content, "reasoning"),
            calls_tools: blocks(content).any(|block| block.str_prop("type") == Some("tool-call")),
        }
    }
}

pub(super) fn text_from_content(value: Option<&Value>) -> String {
    if let Some(Value::String(text)) = value {
        return text.clone();
    }
    let texts: Vec<_> = blocks(value)
        .filter_map(|block| match block.str_prop("type") {
            Some("text" | "reasoning") => block.str_prop("text").map(str::to_owned),
            Some("tool-result") => Some(text_from_content(block.prop("content"))).filter(|nested| !nested.is_empty()),
            _ => None,
        })
        .collect();
    texts.join("\n")
}

fn file_change(diff: &Value) -> Option<FileChange> {
    let path = diff.str_prop("path")?;
    let new_text = diff.str_prop("newText")?;
    let diff = match diff.prop("oldText")? {
        Value::Null => whole_file_patch(new_text, PatchSide::Add, None),
        Value::String(old_text) => {
            let removed = old_text.split('\n').map(|line| format!("-{line}"));
            let added = new_text.split('\n').map(|line| format!("+{line}"));
            removed.chain(added).collect::<Vec<_>>().join("\n")
        }
        _ => return None,
    };
    Some(FileChange { path: path.to_owned(), diff })
}

pub(super) fn tool_results(data: &Value, calls: &IndexMap<String, Rc<ToolCall>>, session_id: &str) -> Vec<ToolResult> {
    let message = data.prop("message").unwrap_or(NOTHING);
    let content = message.prop("content");
    let mut results: Vec<(Option<&Value>, &Value)> =
        blocks(content).filter(|block| block.str_prop("type") == Some("tool-result")).map(|block| (block.prop("content"), block)).collect();
    if results.is_empty() {
        results.push((content, NOTHING));
    }
    // Each result block owns its native call ID. Envelope fallback is only safe
    // with a single result; never finish the first parallel call by position.
    let single = results.len() == 1;
    let envelope = || message.prop("source").and_then(|source| source.str_prop("callId")).or_else(|| message.str_prop("toolCallId"));
    // Harness fs tools expose applied hunks in presentation meta, separate
    // from model-facing text. Only one result may inherit envelope metadata.
    let diffs = data.prop("meta").and_then(|meta| meta.arr_prop("diffs")).filter(|_| single);
    let failed = data.prop("error").is_some_and(|error| !matches!(error, Value::Null | Value::Bool(false)));
    results
        .into_iter()
        .filter_map(|(content, block)| {
            let call_id = block.str_prop("toolCallId").or_else(|| envelope().filter(|_| single)).filter(|id| !id.is_empty())?;
            let changes: Vec<_> = diffs.into_iter().flatten().filter_map(file_change).collect();
            Some(ToolResult {
                tool_use_id: Some(call_id.to_owned()),
                tool_name: calls.get(call_id).map(|call| call.name.clone()),
                changes: (!changes.is_empty()).then_some(changes),
                output: Some(text_from_content(content)),
                is_error: Some(block.bool_prop("isError") == Some(true) || failed),
                session_id: Some(session_id.to_owned()),
                ..ToolResult::default()
            })
        })
        .collect()
}

/// The closing message inside the notice that a sub-agent has settled.
pub(super) fn settled_report(content: Option<&Value>) -> Option<String> {
    let texts: Vec<_> = blocks(content)
        .filter(|block| block.str_prop("type") == Some("text"))
        .filter_map(|block| block.str_prop("text"))
        .map(trim)
        .filter(|text| !text.is_empty())
        .collect();
    let first = texts.first()?;
    let some = |text: String| Some(trim(&text).to_owned()).filter(|text| !text.is_empty());
    if let Some(marker) = texts.iter().position(|text| *text == "Its closing message:") {
        return some(texts[marker + 1..].join("\n"));
    }
    let rest: Vec<_> = texts[1..].iter().copied().filter(|text| *text != "It left no closing message.").collect();
    some(rest.join("\n")).or_else(|| Some((*first).to_owned()))
}

pub(super) struct GoalProjection {
    pub id: String,
    pub revision: i64,
    pub objective: String,
    /// `active`, `paused`, `blocked` or `complete`.
    pub phase: String,
    max_goal_rounds: f64,
    rounds_started: f64,
    pub created_at: f64,
    pub updated_at: f64,
}

impl GoalProjection {
    pub fn of(value: Option<&Value>) -> Option<Self> {
        let value = value?;
        let goal = value.prop("goal")?;
        Some(Self {
            id: some_text(goal, "id")?,
            revision: whole(goal, "revision")?,
            objective: some_text(goal, "objective")?,
            phase: some_text(goal, "phase")?,
            max_goal_rounds: goal.f64_prop("maxGoalRounds")?,
            rounds_started: value.f64_prop("roundsStarted")?,
            created_at: value.f64_prop("createdAt")?,
            updated_at: value.f64_prop("updatedAt")?,
        })
    }

    pub fn is_active(&self) -> bool {
        self.phase == "active"
    }

    pub fn reference(&self) -> GoalRef {
        GoalRef { id: self.id.clone(), revision: self.revision }
    }

    /// The projection the harness will report once it has paused this goal.
    pub fn paused(&self, revision: i64, now: i64) -> Value {
        json!({
            "goal": {
                "id": self.id, "revision": revision, "objective": self.objective, "phase": "paused",
                "maxGoalRounds": self.max_goal_rounds,
            },
            "roundsStarted": self.rounds_started,
            "createdAt": self.created_at,
            "updatedAt": now,
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct Job {
    pub id: String,
    pub kind: String,
    pub label: String,
    /// `running`, `stopping`, `completed`, `killed` or `failed`.
    pub status: String,
    pub detail: Option<String>,
    pub started_at: f64,
    pub finished_at: Option<f64>,
    /// The session log reports this job. Such a Harness also takes `job/kill`.
    pub logged: bool,
    /// The tool call still waiting for this job. Until it returns, the job is
    /// that call and no background work.
    pub call_id: Option<String>,
}

impl Job {
    pub fn of(value: &Value) -> Option<Self> {
        Self::read(value, "id", value.str_prop("status")?)
    }

    /// `job/registered` or `job/settled` of the session log.
    pub fn logged(data: &Value, registered: bool) -> Option<Self> {
        let status = if registered { "running" } else { data.str_prop("status")? };
        Some(Self { logged: true, ..Self::read(data, "jobId", status)? })
    }

    fn read(value: &Value, id: &str, status: &str) -> Option<Self> {
        if !["running", "stopping", "completed", "killed", "failed"].contains(&status) {
            return None;
        }
        Some(Self {
            id: some_text(value, id)?,
            kind: some_text(value, "kind")?,
            label: some_text(value, "label")?,
            status: status.to_owned(),
            started_at: value.f64_prop("startedAt")?,
            detail: some_text(value, "detail"),
            finished_at: value.f64_prop("finishedAt"),
            logged: false,
            call_id: None,
        })
    }

    pub fn is_live(&self) -> bool {
        matches!(self.status.as_str(), "running" | "stopping")
    }
}

pub(super) struct SessionRow {
    pub session_id: String,
    pub updated_at: f64,
    pub running: bool,
    pub blank: bool,
    pub cwd: Option<String>,
    pub title: Option<String>,
}

impl SessionRow {
    pub fn of(value: &Value) -> Option<Self> {
        let title = value.prop("projections").and_then(|projections| projections.prop("values")).and_then(|values| values.prop("title"));
        Some(Self {
            session_id: some_text(value, "sessionId")?,
            updated_at: value.f64_prop("updatedAt")?,
            running: value.bool_prop("running") == Some(true),
            blank: value.bool_prop("blank") == Some(true),
            cwd: some_text(value, "cwd"),
            title: title.and_then(|title| title.as_str().or_else(|| title.str_prop("title"))).filter(|title| !title.is_empty()).map(str::to_owned),
        })
    }
}

fn is_rpc_error(error: &JsError) -> bool {
    error.is(RPC_ERROR)
}

pub(super) fn rpc_details(error: &JsError) -> Option<&Value> {
    error.data::<RpcFailure>()?.details.as_ref()
}

pub(super) fn is_already_armed_goal_error(error: &JsError) -> bool {
    is_rpc_error(error)
        && error.has_code("internal")
        && rpc_details(error).and_then(|details| details.str_prop("goalCode")) == Some("GOAL_INVALID_TRANSITION")
        && re!("already active and armed", "i").test(error.message())
}

pub(super) fn is_legacy_command_attachment_schema_error(error: &JsError) -> bool {
    let message = error.message();
    is_rpc_error(error)
        && message.contains("fields do not match the descriptor")
        && message.contains("missing \"images\"")
        && message.contains("unexpected \"submittedAttachments\"")
}

/// `text.slice(-count)` without measuring the whole text.
pub(super) fn tail(text: &str, count: usize) -> &str {
    let mut units = 0;
    for (index, ch) in text.char_indices().rev() {
        units += ch.len_utf16();
        if units > count {
            return &text[index + ch.len_utf8()..];
        }
    }
    text
}

/// Stable object-key ordering preserves exact input grants across RPC encoding.
pub(super) fn canonical_approval_input(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(canonical_approval_input).collect()),
        Value::Object(object) => {
            let mut entries: Vec<_> = object.iter().collect();
            entries.sort_by_key(|(key, _)| *key);
            Value::Object(entries.into_iter().map(|(key, item)| (key.clone(), canonical_approval_input(item))).collect())
        }
        other => other.clone(),
    }
}
