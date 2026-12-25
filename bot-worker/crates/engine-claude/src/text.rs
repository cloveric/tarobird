//! The pure helpers at the top of `src/codex/claude-stream-adapter.ts`.
use tb_engine_api::{
    AdapterUsage, ApprovalDecision, ApprovalRequest, ApprovalScopes, ControlOutcome, Engine, FileChange, Locale, NativeInputControlResult, ToolResult,
    WebSource,
};
use tb_engine_kit::error_classification::{FailureCategory, classify_failure};
use tb_engine_kit::recorded_diff::{PatchSide, whole_file_patch};
use tb_engine_kit::secret_redaction::redact_secrets;
use tb_engine_kit::turn_retry::EngineRetryReason;
use tb_js::json::{Map, ValueExt, number_text, safe_integer, stringify};
use tb_js::string::{head16, len16, locale_compare, trim};
use tb_js::{JsError, Value, obj, re};
use tb_locale::background_task_header::render_background_task_header;
use tb_locale::host_t;

use crate::turn_recovery::is_claude_no_response_placeholder;

const MAX_MCP_SERVER_WARNINGS: usize = 20;
const MAX_MCP_SERVER_WARNING_CHARS: usize = 2_000;

/// `request_marker_lists_v1` uuid lists; anything else carries none.
pub fn marker_list<'a>(value: Option<&'a Value>, single: Option<&'a Value>) -> Vec<&'a str> {
    match value.and_then(Value::as_array) {
        Some(items) => items.iter().filter_map(Value::as_str).take(64).collect(),
        None => single.and_then(Value::as_str).filter(|uuid| !uuid.is_empty()).into_iter().collect(),
    }
}

/// The task id of a blocking call Claude moved to the background mid-run
/// (2.1.309: for a waiting message, or by the Ctrl+B-equivalent request).
pub fn backgrounded_task_id(result: Option<&Value>) -> Option<String> {
    let result = result?;
    if result.bool_prop("backgroundedToDeliverMessage") != Some(true) && result.bool_prop("backgroundedByUser") != Some(true) {
        return None;
    }
    result.str_prop("backgroundTaskId").filter(|id| !id.is_empty()).map(|id| head16(id, 200).to_owned())
}

/// `/^\s*\{\s*"type"\s*:/`: a plausible Claude stream-json event line (so a
/// large-but-valid event isn't hard-failed at the 1 MiB cap meant for non-JSON
/// runaway output).
pub fn looks_like_claude_stream_json_line(value: &str) -> bool {
    let rest = tb_js::string::trim_start(value);
    let rest = rest.strip_prefix('{').map(tb_js::string::trim_start).and_then(|rest| rest.strip_prefix("\"type\""));
    rest.is_some_and(|rest| tb_js::string::trim_start(rest).starts_with(':'))
}

pub const REPLACED_BEFORE_WRITE: &str = "ClaudeWorkerReplacedBeforeWriteError";

/// The worker was replaced while a prompt waited, before anything was written.
pub fn replaced_before_write() -> JsError {
    JsError::class(&[REPLACED_BEFORE_WRITE], "Claude engine process was replaced before this message was sent")
}

pub fn sum_usage(a: Option<AdapterUsage>, b: Option<AdapterUsage>) -> Option<AdapterUsage> {
    let (Some(a), Some(b)) = (&a, &b) else { return a.or(b) };
    Some(AdapterUsage {
        input_tokens: a.input_tokens + b.input_tokens,
        output_tokens: a.output_tokens + b.output_tokens,
        cached_tokens: (a.cached_tokens.is_some() || b.cached_tokens.is_some()).then(|| a.cached_tokens.unwrap_or(0) + b.cached_tokens.unwrap_or(0)),
        cost_usd: (a.cost_usd.is_some() || b.cost_usd.is_some()).then(|| a.cost_usd.unwrap_or(0.0) + b.cost_usd.unwrap_or(0.0)),
        ..AdapterUsage::default()
    })
}

fn with_notice(text: &str, locale: Option<Locale>, notice: &str) -> String {
    if trim(text).is_empty() { text.to_owned() } else { format!("{text}\n\n{}", host_t(locale, notice, &[])) }
}

/// The answer streamed before Claude cut its turn for a send-now input stays
/// as shown; this says why it ends mid-way.
pub fn with_send_now_cut_notice(text: &str, locale: Option<Locale>) -> String {
    with_notice(text, locale, "（Claude 为立即发送的消息中断了以上回答。）")
}

/// A cut answer whose send-now input then did not run (stopped or never started).
pub fn with_interrupted_answer_notice(text: &str, locale: Option<Locale>) -> String {
    with_notice(text, locale, "（以上回答在中途被中断。）")
}

pub fn control_result(outcome: ControlOutcome, result: Option<&str>, reason: Option<&str>) -> NativeInputControlResult {
    NativeInputControlResult { outcome, result: result.map(str::to_owned), reason: reason.map(str::to_owned) }
}

/// A Claude error answer to a native input control: nothing was done.
pub fn native_control_rejection(error: &JsError) -> NativeInputControlResult {
    let unsupported = re!("unsupported|not supported|unrecognized", "i").test(error.message());
    control_result(ControlOutcome::Rejected, None, Some(if unsupported { "unsupported" } else { "stale" }))
}

pub fn with_dropped_steer_notice(text: &str, dropped: usize, locale: Option<Locale>) -> String {
    if dropped == 0 {
        return text.to_owned();
    }
    let notice = host_t(locale, "（运行中补充的 {0} 条消息未进入本轮，如仍需要请重新发送。）", &[dropped.into()]);
    if text.is_empty() { notice } else { format!("{text}\n\n{notice}") }
}

/// Claude Code 2.1.337 ends a turn in auto permission mode with `is_error` when
/// auto mode could not check some of the actions Claude tried. The turn itself
/// finished and only those actions did not run, so it keeps its reply and gains
/// a note naming them. Returns that note, or `None` for any other result.
pub fn claude_auto_mode_unchecked_notice(frame: &Value, locale: Option<Locale>) -> Option<String> {
    if frame.str_prop("type") != Some("result") || frame.bool_prop("is_error") != Some(true) || frame.str_prop("subtype") != Some("success") {
        return None;
    }
    let errors = frame.arr_prop("errors").filter(|errors| !errors.is_empty())?;
    // Any other error keeps the turn failed.
    let lines: Vec<&str> = errors.iter().map(|line| line.as_str().filter(|line| line.contains("[auto_mode_unchecked]"))).collect::<Option<_>>()?;
    let denials: Vec<&Value> =
        frame.arr_prop("permission_denials").into_iter().flatten().filter(|denial| denial.prop("auto_mode_unchecked").is_some()).collect();
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for name in denials.iter().filter_map(|denial| denial.str_prop("tool_name")).filter(|name| !name.is_empty()) {
        match counts.iter_mut().find(|(known, _)| *known == name) {
            Some((_, count)) => *count += 1,
            None => counts.push((name, 1)),
        }
    }
    let message = lines.join(" ");
    let tools = if counts.is_empty() {
        re!(r"did not run:\s*(.+?)\.\s*To run them").exec(&message).map(|caps| trim(caps.at(1)).to_owned()).unwrap_or_default()
    } else {
        counts.iter().map(|(name, count)| if *count > 1 { format!("{name} ×{count}") } else { (*name).to_owned() }).collect::<Vec<_>>().join(", ")
    };
    // Claude itself drops "try again" when no check is available in this session.
    let no_retry = denials.iter().any(|denial| denial.str_prop("auto_mode_unchecked") == Some("no_check_in_session"))
        || (denials.is_empty() && !re!("try again", "i").test(&message));
    Some(match (tools.is_empty(), no_retry) {
        (false, true) => host_t(locale, "（自动审批无法检查以下操作，所以没有执行：{0}。需要执行的话，请换一种权限模式。）", &[tools.into()]),
        (false, false) => host_t(locale, "（自动审批无法检查以下操作，所以没有执行：{0}。需要执行的话，请重试或换一种权限模式。）", &[tools.into()]),
        (true, true) => host_t(locale, "（自动审批无法检查部分操作，所以没有执行。需要执行的话，请换一种权限模式。）", &[]),
        (true, false) => host_t(locale, "（自动审批无法检查部分操作，所以没有执行。需要执行的话，请重试或换一种权限模式。）", &[]),
    })
}

/// Appends on a line of its own.
pub fn append_assistant_text(existing: &str, next: &str) -> String {
    match (existing.is_empty(), next.is_empty()) {
        (_, true) => existing.to_owned(),
        (true, false) => next.to_owned(),
        (false, false) => format!("{existing}\n{next}"),
    }
}

pub fn read_claude_mcp_server_warnings(value: Option<&Value>) -> Vec<String> {
    let mut warnings: Vec<String> = Vec::new();
    for item in value.and_then(Value::as_array).into_iter().flatten().take(MAX_MCP_SERVER_WARNINGS) {
        let raw = match item {
            Value::String(text) => text.clone(),
            _ => {
                let field = |key| trim(item.str_prop(key).unwrap_or_default());
                let (name, message) = (field("name"), field("message"));
                let detail = if message.is_empty() { field("type") } else { message };
                if !name.is_empty() && !detail.is_empty() { format!("{name}: {detail}") } else { format!("{detail}{name}") }
            }
        };
        // Diagnostics are protocol data, not model instructions. Neutralize every
        // bracket so a malformed MCP error cannot smuggle [tool:...] or legacy
        // [send-file:...] directives into either channel's delivery parser.
        let mut warning = redact_secrets(trim(&re!(r"\s+").replace_all(&raw, " "))).replace('[', "&#91;").replace(']', "&#93;");
        if warning.is_empty() {
            continue;
        }
        if len16(&warning) > MAX_MCP_SERVER_WARNING_CHARS {
            warning = format!("{}…", head16(&warning, MAX_MCP_SERVER_WARNING_CHARS - 1));
        }
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }
    warnings
}

pub fn render_claude_mcp_warnings(warnings: &[String]) -> String {
    let label = if warnings.len() == 1 { "MCP startup warning" } else { "MCP startup warnings" };
    let lines: Vec<String> = warnings.iter().map(|warning| format!("- {warning}")).collect();
    format!("⚠️ {label}:\n{}", lines.join("\n"))
}

pub fn append_claude_mcp_warnings(text: &str, warnings: &[String]) -> String {
    if warnings.is_empty() {
        return text.to_owned();
    }
    let (text, warnings) = (trim(text), render_claude_mcp_warnings(warnings));
    if text.is_empty() { warnings } else { format!("{text}\n\n{warnings}") }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskMetadata {
    pub task_id: Option<String>,
    pub tool_use_id: Option<String>,
    pub status: Option<String>,
    pub summary: Option<String>,
    pub output_file: Option<String>,
    /// Monitor `<event>` envelopes are progress, not task completion receipts.
    pub is_monitor_event: Option<bool>,
}

pub fn render_background_task_turn_result(metadata: &TaskMetadata, text: Option<&str>) -> String {
    let text = text.map(trim).unwrap_or_default();
    // A routine Monitor expiry often has no answer, or only Claude's no-response
    // marker. Neither the monitor label nor an invented completion is a reply.
    // Keep this check scoped to Monitor reviews: ordinary quoted text is valid.
    if metadata.is_monitor_event == Some(true) && (text.is_empty() || is_claude_no_response_placeholder(text)) {
        return String::new();
    }
    if !text.is_empty() {
        return text.to_owned();
    }
    let summary = metadata.summary.as_deref().map(trim).unwrap_or_default();
    if !summary.is_empty() {
        return summary.to_owned();
    }
    // A resumed CLI may emit an empty task-origin result with no terminal
    // envelope. Absence of evidence must not turn into a fabricated completion.
    if metadata.task_id.as_deref().is_none_or(str::is_empty) && metadata.status.as_deref().is_none_or(str::is_empty) {
        return String::new();
    }
    format!("{}.", render_background_task_header(Locale::En, metadata.status.as_deref()))
}

/// Claude stream-json tool_result `content` is either a plain string or an array
/// of `{ type: "text", text }` (and occasionally other typed) blocks. Flatten it
/// into a single string so the Lark card can render the tool output.
pub fn flatten_claude_tool_result_content(content: Option<&Value>) -> Option<String> {
    let joined;
    let text = match content? {
        Value::String(text) => trim(text),
        Value::Array(items) => {
            let parts: Vec<&str> = items.iter().filter_map(|item| item.as_str().or_else(|| item.str_prop("text"))).collect();
            match parts.as_slice() {
                [] => "",
                [only] => trim(only),
                _ => {
                    joined = parts.join("\n");
                    trim(&joined)
                }
            }
        }
        _ => "",
    };
    (!text.is_empty()).then(|| text.to_owned())
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolEvidence {
    pub changes: Option<Vec<FileChange>>,
    pub sources: Option<Vec<WebSource>>,
    pub duration_ms: Option<f64>,
}

impl ToolEvidence {
    pub fn apply(self, result: ToolResult) -> ToolResult {
        ToolResult { changes: self.changes, sources: self.sources, duration_ms: self.duration_ms, ..result }
    }
}

/// SDK tool_use_result is separate from the model-facing text. Never parse
/// stdout as metadata, and only associate this envelope with a single result.
pub fn claude_tool_evidence(value: Option<&Value>) -> ToolEvidence {
    let Some(record) = value.filter(|value| value.is_object()) else { return ToolEvidence::default() };
    let position = |hunk: &Value| {
        let [old_start, old_lines, new_start, new_lines] =
            ["oldStart", "oldLines", "newStart", "newLines"].map(|key| hunk.i64_prop(key).filter(|number| *number >= 0));
        Some(format!("@@ -{},{} +{},{} @@", old_start?, old_lines?, new_start?, new_lines?))
    };
    let hunks = record.arr_prop("structuredPatch");
    let positioned = hunks.is_some_and(|hunks| hunks.iter().all(|hunk| hunk.arr_prop("lines").is_some() && position(hunk).is_some()));
    let mut diff = String::new();
    let mut first = true;
    for hunk in hunks.into_iter().flatten() {
        let Some(lines) = hunk.arr_prop("lines") else { continue };
        let header = positioned.then(|| position(hunk)).flatten();
        for line in header.as_deref().into_iter().chain(lines.iter().filter_map(Value::as_str)) {
            if !std::mem::take(&mut first) {
                diff.push('\n');
            }
            diff.push_str(line);
        }
    }
    if diff.is_empty()
        && record.str_prop("type") == Some("create")
        && let Some(content) = record.str_prop("content")
    {
        diff = whole_file_patch(content, PatchSide::Add, None);
    }
    let changes = record
        .str_prop("filePath")
        .filter(|_| record.bool_prop("staged") != Some(true) && !diff.is_empty())
        .map(|path| vec![FileChange { path: path.to_owned(), diff }]);
    let sources: Vec<WebSource> = record
        .arr_prop("results")
        .into_iter()
        .flatten()
        .filter_map(|result| result.arr_prop("content"))
        .flatten()
        .filter_map(|hit| Some(WebSource { url: hit.str_prop("url")?.to_owned(), title: hit.str_prop("title").map(str::to_owned), ref_id: None }))
        .collect();
    let duration_ms = record.f64_prop("durationMs").or_else(|| record.f64_prop("durationSeconds").map(|seconds| seconds * 1000.0));
    ToolEvidence { changes, sources: (!sources.is_empty()).then_some(sources), duration_ms: duration_ms.filter(|ms| ms.is_finite() && *ms >= 0.0) }
}

/// `(task id, status)` of a finished task, from the text of a `TaskOutput` result.
pub fn parse_claude_task_output_terminal(content: Option<&Value>) -> Option<(String, String)> {
    let text = flatten_claude_tool_result_content(content)?;
    let read = |caps: Option<tb_js::regex::Caps<'_>>| caps.map(|caps| trim(caps.at(1)).to_owned()).filter(|value| !value.is_empty());
    let task_id = read(re!(r"<task_id>\s*([^<]+?)\s*<\/task_id>", "i").exec(&text))?;
    let status = read(re!(r"<status>\s*([^<]+?)\s*<\/status>", "i").exec(&text))?.to_lowercase();
    matches!(status.as_str(), "completed" | "failed" | "stopped" | "cancelled" | "canceled").then_some((task_id, status))
}

/// `/^(completed|done|success|succeeded|failed|error|stopped|cancelled|canceled|interrupted|aborted|killed)$/`:
/// both `CLAUDE_TERMINAL_BACKGROUND_STATUS` and `TERMINAL_DISCUSSION_TASK_STATUS`.
pub fn is_terminal_background_status(status: Option<&str>) -> bool {
    matches!(
        status,
        Some("completed" | "done" | "success" | "succeeded" | "failed" | "error" | "stopped" | "cancelled" | "canceled" | "interrupted" | "aborted" | "killed")
    )
}

/// A failed command can still return its diagnostic artifact. A user stop or an ongoing
/// monitor cannot authorize delivery; a successful review is separate from command success.
pub fn is_reviewable_artifact_status(status: Option<&str>) -> bool {
    matches!(status, Some("completed" | "done" | "success" | "succeeded" | "failed" | "error"))
}

/// Monitor subscriptions can outlive a discussion and only publish updates.
pub fn is_discussion_answer_tool(name: Option<&str>) -> bool {
    matches!(name, Some("Bash" | "Agent" | "Task"))
}

pub fn is_explicit_background_tool_input(input: Option<&Value>) -> bool {
    input.is_some_and(|input| input.bool_prop("run_in_background") == Some(true))
}

pub fn task_output_task_id(name: Option<&str>, input: Option<&Value>) -> Option<String> {
    if name != Some("TaskOutput") {
        return None;
    }
    input?.str_prop("task_id").map(trim).filter(|id| !id.is_empty()).map(str::to_owned)
}

fn extract_delivery_tags(text: &str) -> Vec<String> {
    if !text.contains("[send-") {
        return Vec::new();
    }
    re!(r"\[send-(?:file|image):[^\]]+\]").find_iter(text).map(|caps| caps.at(0).to_owned()).collect()
}

pub fn has_delivery_tag(text: &str) -> bool {
    text.contains("[send-") && re!(r"\[send-(?:file|image):[^\]]+\]").test(text)
}

fn origin_kind(frame: &Value) -> Option<&str> {
    frame.prop("origin")?.str_prop("kind")
}

pub fn is_task_notification_result(frame: &Value) -> bool {
    frame.str_prop("type") == Some("result") && origin_kind(frame) == Some("task-notification")
}

pub fn to_task_notification_metadata(frame: &Value) -> TaskMetadata {
    let text = |key| frame.str_prop(key).map(str::to_owned);
    let status = text("status");
    TaskMetadata {
        task_id: text("task_id"),
        tool_use_id: text("tool_use_id"),
        is_monitor_event: status.is_some().then_some(false),
        status,
        summary: text("summary"),
        output_file: text("output_file"),
    }
}

/// The first `needle` of ASCII text at or after `from`, in any case.
fn find_ignoring_case(text: &str, needle: &str, from: usize) -> Option<usize> {
    text.as_bytes()[from..].windows(needle.len()).position(|part| part.eq_ignore_ascii_case(needle.as_bytes())).map(|at| from + at)
}

fn read_claude_task_notification_tag(text: &str, tag: &str) -> Option<String> {
    let start = find_ignoring_case(text, &format!("<{tag}>"), 0)? + tag.len() + 2;
    let end = find_ignoring_case(text, &format!("</{tag}>"), start)?;
    let value = trim(&text[start..end]);
    (!value.is_empty()).then(|| value.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&"))
}

/// Claude 2.1.228 emits the terminal envelope as a user-origin stream frame
/// before running its task-review turn, instead of the older system event.
pub fn to_user_task_notification_metadata(frame: &Value) -> Option<TaskMetadata> {
    if frame.str_prop("type") != Some("user") || origin_kind(frame) != Some("task-notification") {
        return None;
    }
    let text = match frame.prop("message").and_then(|message| message.prop("content")) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => {
            let parts: Vec<&str> = items.iter().map(|item| item.str_prop("text").or_else(|| item.str_prop("content")).unwrap_or_default()).collect();
            parts.join("\n")
        }
        _ => String::new(),
    };
    find_ignoring_case(&text, "<task-notification>", 0)?;
    let direct = to_task_notification_metadata(frame);
    let read = |value: Option<String>, tag| value.or_else(|| read_claude_task_notification_tag(&text, tag));
    let task_id = read(direct.task_id, "task-id").filter(|id| !id.is_empty())?;
    let status = read(direct.status, "status");
    Some(TaskMetadata {
        task_id: Some(task_id),
        tool_use_id: read(direct.tool_use_id, "tool-use-id"),
        is_monitor_event: Some(status.as_deref().is_none_or(str::is_empty) && find_ignoring_case(&text, "<event>", 0).is_some()),
        status,
        summary: read(direct.summary, "summary"),
        output_file: read(direct.output_file, "output-file"),
    })
}

pub fn merge_intermediate_delivery_text(result: &str, intermediate: &str) -> String {
    if intermediate.is_empty() || result.contains(intermediate) && !result.is_empty() {
        return result.to_owned();
    }
    if result.is_empty() || intermediate.contains(result) {
        return intermediate.to_owned();
    }
    let known = extract_delivery_tags(result);
    let tags = extract_delivery_tags(intermediate);
    if !tags.is_empty() && tags.iter().all(|tag| known.contains(tag)) {
        return result.to_owned();
    }
    append_assistant_text(intermediate, result)
}

fn canonical_json(value: &Value) -> String {
    match value {
        Value::Array(items) => format!("[{}]", items.iter().map(canonical_json).collect::<Vec<_>>().join(",")),
        Value::Object(record) => {
            let mut entries: Vec<_> = record.iter().collect();
            entries.sort_by(|(left, _), (right, _)| locale_compare(left, right));
            let entries: Vec<String> = entries.into_iter().map(|(key, item)| format!("{}:{}", stringify(key), canonical_json(item))).collect();
            format!("{{{}}}", entries.join(","))
        }
        other => stringify(other),
    }
}

fn first_present<'a>(value: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|key| value?.prop(key).filter(|found| !found.is_null()))
}

/// `request.input ?? request.tool_input ?? request.toolInput ?? {}`
pub fn permission_tool_input(frame: &Value) -> Value {
    first_present(frame.prop("request"), &["input", "tool_input", "toolInput"]).cloned().unwrap_or_else(|| Value::Object(Map::new()))
}

pub fn to_approval_input(frame: &Value, session_id: Option<&str>) -> ApprovalRequest {
    let request = frame.prop("request");
    let tool_name = first_present(request, &["tool_name", "toolName"]).and_then(Value::as_str).filter(|name| !trim(name).is_empty());
    ApprovalRequest {
        engine: Engine::Claude,
        tool_name: tool_name.unwrap_or("Unknown tool").to_owned(),
        tool_input: permission_tool_input(frame),
        worker_name: None,
        cwd: request.and_then(|request| request.str_prop("cwd")).map(str::to_owned),
        session_id: session_id.map(str::to_owned),
        abort_signal: None,
        permission_suggestions: first_present(request, &["permission_suggestions", "permissionSuggestions"]).and_then(Value::as_array).cloned(),
        approval_scopes: Some(ApprovalScopes { once: Some("once"), session: Some("session") }),
        supports_answer_progress: false,
    }
}

pub fn session_approval_key(request: &ApprovalRequest) -> String {
    format!("{}:{}", request.tool_name, canonical_json(&request.tool_input))
}

pub fn render_permission_response(decision: &ApprovalDecision, original_input: Value) -> Value {
    match decision {
        ApprovalDecision::Deny => obj! { "behavior": "deny", "message": "Denied by the user." },
        ApprovalDecision::DenyWith(message) => obj! { "behavior": "deny", "message": message.as_str() },
        ApprovalDecision::Allow { updated_input, .. } => {
            let input = updated_input.clone().filter(|input| !input.is_null()).unwrap_or(original_input);
            obj! { "behavior": "allow", "updatedInput": input }
        }
    }
}

pub fn is_ask_user_question_request(request: &ApprovalRequest) -> bool {
    request.tool_name == "AskUserQuestion"
}

pub fn render_claude_stream_error(frame: &Value, stderr_tail: &str) -> String {
    let result = trim(frame.str_prop("result").unwrap_or_default());
    if !result.is_empty() {
        return result.to_owned();
    }
    let stderr = trim(stderr_tail);
    if !stderr.is_empty() {
        return stderr.to_owned();
    }
    let details: Vec<String> = ["api_error_status", "subtype", "terminal_reason"]
        .into_iter()
        .filter_map(|key| {
            let value = frame.prop(key).filter(|value| value.truthy())?;
            let text = value.as_str().map(str::to_owned).or_else(|| value.as_f64().map(number_text)).unwrap_or_else(|| stringify(value));
            Some(format!("{key}={text}"))
        })
        .collect();
    if details.is_empty() { "Claude reported an error".to_owned() } else { format!("Claude reported an error ({})", details.join(", ")) }
}

/// Transient API failure of a Claude `result` frame, judged from the CLI's own
/// `api_error_status` (or its leading `API Error: NNN` line), never from streamed
/// prose or stderr. Claude reports subscription and session limits as HTTP 429
/// too, so 429 counts only as an explicit `rate_limit_error` without limit text.
pub fn claude_transient_retry_reason(frame: &Value) -> Option<EngineRetryReason> {
    let text = trim(frame.str_prop("result").unwrap_or_default());
    let status = match frame.prop("api_error_status") {
        Some(status @ Value::Number(_)) => safe_integer(status)?,
        Some(Value::String(status)) => safe_integer(&trim(status).parse::<f64>().ok()?.into())?,
        _ => re!(r"^API Error:\s*(\d{3})\b", "i").exec(text)?.at(1).parse().ok()?,
    };
    if re!(r"\b(?:hit|reached) your\b[^\n]{0,48}\blimit\b|\b(?:usage|session|weekly|monthly|spend|5-hour)[\s_-]+limit\b", "i").test(text) {
        return None;
    }
    if matches!(
        classify_failure(text),
        FailureCategory::EngineQuota | FailureCategory::Auth | FailureCategory::EngineContentPolicy | FailureCategory::EngineSettings
    ) {
        return None;
    }
    match status {
        529 => Some(EngineRetryReason::Capacity),
        429 => re!(r"\brate_limit_error\b").test(text).then_some(EngineRetryReason::RateLimit),
        500 | 502 | 503 | 504 => Some(EngineRetryReason::Connection),
        _ => None,
    }
}

pub fn render_claude_stream_exit_error(code: Option<i64>, stderr_tail: &str) -> String {
    let stderr = trim(stderr_tail);
    if !stderr.is_empty() {
        return stderr.to_owned();
    }
    format!("claude stream session exited with code {}", code.map_or_else(|| "null".to_owned(), |code| code.to_string()))
}
