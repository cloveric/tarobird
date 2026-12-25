//! Reading what Kimi says in text: errors, retry notices, the output of its
//! task tools, its configuration options.
use indexmap::IndexMap;
use tb_engine_api::errors::{kimi_prompt_busy, kimi_prompt_failure, kimi_turn_failed};
use tb_engine_api::{EngineStreamEvent, Locale};
use tb_engine_kit::acp_connection::request_error_code;
use tb_engine_kit::turn_retry::engine_retry_reason;
use tb_js::json::{ValueExt, stringify};
use tb_js::string::{head16, trim, trim_start};
use tb_js::{JsError, Value, hash, re};
use tb_locale::host_t;

use super::MAX_ACP_ERROR_DETAILS_CHARS;

pub fn render_deferred_settings_notice(task_count: usize, locale: Locale) -> String {
    let locale = locale.as_str();
    if task_count == 1 {
        host_t!(locale, "⏳ 新的引擎设置已记录，但本会话还有 1 个后台任务在跑，会在它结束后的下一轮生效（本轮仍用当前设置）。想立刻生效可发 /reset 开新会话。")
    } else {
        host_t!(
            locale,
            "⏳ 新的引擎设置已记录，但本会话还有 {0} 个后台任务在跑，会在它们结束后的下一轮生效（本轮仍用当前设置）。想立刻生效可发 /reset 开新会话。",
            task_count
        )
    }
}

pub fn instruction_fingerprint(instructions: Option<&str>) -> String {
    hash::sha256_hex(instructions.unwrap_or_default())
}

fn read_acp_error_details(error: &JsError) -> Option<String> {
    let data = error.get("data")?;
    let details = trim(data.str_prop("details")?);
    (!details.is_empty()).then(|| head16(details, MAX_ACP_ERROR_DETAILS_CHARS).to_owned())
}

/// `new Error(message, { cause })` with the name of the error before it.
fn renamed(error: &JsError, message: String) -> JsError {
    let base = if error.is("RequestError") { JsError::class(&["RequestError"], message) } else { JsError::new(message) };
    base.with_cause(error.clone())
}

pub fn normalize_kimi_acp_error(error: &JsError) -> JsError {
    let details = read_acp_error_details(error);
    // Native ACP 2.5 returns only this bare error when its account is absent.
    // Preserve engine identity for Host/mobile guidance, without launching login
    // or executing the command/env advertised by terminal-auth automatically.
    if error.message() == "Authentication required" && details.is_none() {
        return JsError::new("Kimi Code authentication required").with_cause(error.clone());
    }
    let enriched = match details {
        Some(details) if !error.message().contains(&details) => renamed(error, format!("{}: {details}", error.message())),
        _ => error.clone(),
    };
    let message = enriched.message();
    if re!(r"ACP stdio MCP|stdio MCP server.*runtime identity", "i").test(message) && !message.contains("Kimi Code to >= 0.39.1") {
        return renamed(
            &enriched,
            format!("{message}\n\nUpgrade Kimi Code to >= 0.39.1 and retry; TaroCub intentionally keeps configured MCP servers fail-closed."),
        );
    }
    enriched
}

fn kimi_acp_error_code(error: &JsError) -> Option<String> {
    let data = error.get("data")?;
    // Kimi's native code is a bounded identifier. Free-form provider details
    // can contain credentials, URLs or tool input and stay in the private cause.
    data.str_prop("code").filter(|code| re!(r"^[a-z][a-z0-9_.-]{0,95}$").test(code)).map(str::to_owned)
}

pub fn normalize_kimi_prompt_error(error: &JsError, observed_work: bool) -> JsError {
    let normalized = normalize_kimi_acp_error(error);
    let code = request_error_code(error);
    let native_code = code.and_then(|_| kimi_acp_error_code(error));
    if code == Some(-32600) && native_code.as_deref() == Some("turn.agent_busy") && !observed_work {
        return kimi_prompt_busy(Some(normalized));
    }
    if observed_work {
        return kimi_turn_failed(normalized, native_code.as_deref());
    }
    match native_code {
        Some(native_code) if matches!(code, Some(-32603 | -32600)) => kimi_prompt_failure(&native_code, normalized),
        _ => normalized,
    }
}

/// The retry a turn is in, and how many it had.
#[derive(Default)]
pub struct RetryProgress {
    count: u32,
    active: Option<(u32, String)>,
}

fn engine_retry(status: &str, attempt: u32, reason: String, delay_ms: u64) -> EngineStreamEvent {
    EngineStreamEvent::EngineRetry { status: status.to_owned(), attempt, reason, delay_ms, session_id: None }
}

impl RetryProgress {
    /// `kimiRetryNotice`
    pub fn notice(&mut self, update: &Value) -> Option<EngineStreamEvent> {
        // Kimi 2.9 uses a plain ACP notice with this title, not a typed retry schema.
        // Do not parse arbitrary model text or save the raw provider diagnostics.
        let title = update.str_prop("title").unwrap_or_default();
        if update.str_prop("severity") != Some("warning") || !re!(r"^Model request failed; retrying \(attempt [1-9]\d{0,3}\)$").test(title) {
            return None;
        }
        let description = head16(update.str_prop("description").unwrap_or_default(), 240);
        let delay = re!(r"^in (\d{1,6})s(?: ·|$)").exec(description).and_then(|found| found.at(1).parse::<u64>().ok());
        let reason = if re!(r"(?:^| · )429(?: ·|$)").test(description) {
            "rate-limit".to_owned()
        } else {
            engine_retry_reason(description).map_or("capacity", |reason| reason.as_str()).to_owned()
        };
        self.count += 1;
        self.active = Some((self.count, reason.clone()));
        Some(engine_retry("waiting", self.count, reason, delay.map_or(0, |seconds| seconds * 1_000)))
    }

    /// `settleKimiRetry`; `status` is `resumed`, `cancelled` or `failed`.
    pub fn settle(&mut self, status: &str) -> Option<EngineStreamEvent> {
        let (attempt, reason) = self.active.take()?;
        Some(engine_retry(status, attempt, reason, 0))
    }
}

pub fn is_slash_command(text: &str) -> bool {
    re!(r"^\/[A-Za-z0-9_-]+(?:(?::|\.)[A-Za-z0-9_.-]+)?(?:\s|$)").test(trim_start(text))
}

pub fn kimi_streams_autonomous_turns(initialized: Option<&Value>) -> bool {
    let version = initialized.and_then(|value| value.prop("agentInfo")).and_then(|info| info.str_prop("version")).unwrap_or_default();
    let Some(found) = re!(r"^(\d+)\.(\d+)\.").exec(version) else { return false };
    let number = |group| found.at(group).parse::<f64>().unwrap_or(0.0);
    number(1) > 2.0 || number(1) == 2.0 && number(2) >= 9.0
}

/// `kimiModeForApprovalMode`
pub fn kimi_mode_for_approval_mode(mode: &str) -> &'static str {
    match mode {
        "full-auto" => "yolo",
        "bypass" => "auto",
        _ => "default",
    }
}

pub fn config_option_values(option: &Value) -> Vec<&str> {
    if option.str_prop("type") != Some("select") {
        return Vec::new();
    }
    let mut values = Vec::new();
    for item in option.arr_prop("options").into_iter().flatten() {
        if item.get("value").is_some() {
            values.extend(item.str_prop("value"));
            continue;
        }
        values.extend(item.arr_prop("options").into_iter().flatten().filter_map(|grouped| grouped.str_prop("value")));
    }
    values
}

pub fn find_config_option<'a>(options: &'a [Value], category: &str, fallback_id: &str) -> Option<&'a Value> {
    options
        .iter()
        .find(|option| option.str_prop("category") == Some(category))
        .or_else(|| options.iter().find(|option| option.str_prop("id") == Some(fallback_id)))
}

/// `stringifyOutput`
pub fn stringify_output(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text.clone()),
        Value::Null => None,
        other => Some(stringify(other)),
    }
}

fn lines(text: &str) -> Vec<&str> {
    re!(r"\r?\n").split(text)
}

type Fields = IndexMap<String, String>;

fn parse_kimi_task_output_fields(output: Option<&str>) -> Fields {
    let found = lines(output.unwrap_or_default()).into_iter().filter_map(|line| re!(r"^([a-z_]+):\s*(.*)$").exec(line));
    found.map(|found| (found.at(1).to_owned(), trim(found.at(2)).to_owned())).collect()
}

fn filled(fields: &Fields, key: &str) -> Option<String> {
    fields.get(key).filter(|value| !value.is_empty()).cloned()
}

#[derive(Clone, Debug, PartialEq)]
pub struct BackgroundTaskOutput {
    pub task_id: String,
    pub description: Option<String>,
    pub subagent_id: Option<String>,
    pub subagent_name: Option<String>,
}

pub fn parse_kimi_background_task_output(output: Option<&str>) -> Option<BackgroundTaskOutput> {
    let fields = parse_kimi_task_output_fields(output);
    let task_id = filled(&fields, "task_id")?;
    (fields.get("automatic_notification").map(String::as_str) == Some("true")).then(|| BackgroundTaskOutput {
        task_id,
        description: filled(&fields, "description"),
        subagent_id: filled(&fields, "agent_id"),
        subagent_name: filled(&fields, "actual_subagent_type"),
    })
}

fn compact_tool_name(name: &str) -> String {
    re!(r"[\s_-]+", "g").replace_all(name, "").to_lowercase()
}

/// `(task id, reason)`
pub fn parse_kimi_stopped_task_output(tool_name: &str, output: Option<&str>) -> Option<(String, Option<String>)> {
    if compact_tool_name(tool_name) != "taskstop" {
        return None;
    }
    let fields = parse_kimi_task_output_fields(output);
    let task_id = filled(&fields, "task_id")?;
    let status = filled(&fields, "status")?.to_lowercase();
    matches!(status.as_str(), "killed" | "stopped" | "cancelled" | "canceled").then(|| (task_id, filled(&fields, "reason")))
}

#[derive(Clone, Debug, PartialEq)]
pub struct WaitForTask {
    pub task_id: String,
    pub status: String,
    pub description: Option<String>,
    /// `source: "finished"`; otherwise `completed_during_wait`.
    pub finished: bool,
}

const KIMI_WAIT_FOR_TERMINAL_STATUSES: [&str; 8] = ["completed", "failed", "killed", "lost", "timed_out", "cancelled", "canceled", "stopped"];

fn parse_kimi_wait_for_fields(block: &str) -> Fields {
    let found = lines(block).into_iter().filter_map(|line| re!(r"^([A-Za-z][A-Za-z0-9_]*):\s*(.*)$").exec(line));
    found.map(|found| (found.at(1).replace('_', "").to_lowercase(), trim(found.at(2)).to_owned())).collect()
}

struct WaitForSection {
    name: String,
    start: usize,
    content_start: usize,
}

fn kimi_wait_for_sections(output: &str) -> Vec<WaitForSection> {
    let marker = re!(r"^\[([a-z_]+)\]\r?$", "gm");
    let sections = marker.find_iter(output).map(|found| WaitForSection {
        name: found.at(1).to_owned(),
        start: found.start(),
        content_start: found.end() + usize::from(output[found.end()..].starts_with('\n')),
    });
    sections.collect()
}

fn parse_kimi_wait_for_task_block(block: &str, finished: bool) -> Option<WaitForTask> {
    let fields = parse_kimi_wait_for_fields(block);
    let task_id = filled(&fields, "taskid")?;
    let status = fields.get("status").map(|status| status.to_lowercase()).unwrap_or_default();
    KIMI_WAIT_FOR_TERMINAL_STATUSES.contains(&status.as_str()).then(|| WaitForTask { task_id, status, description: filled(&fields, "description"), finished })
}

fn slice_after_kimi_wait_for_output<'a>(output: &'a str, section: &WaitForSection, finished_fields: &Fields) -> Option<&'a str> {
    let preview_bytes = finished_fields.get("outputpreviewbytes").filter(|bytes| re!(r"^\d+$").test(bytes))?;
    let preview_bytes = preview_bytes.parse::<u64>().ok().filter(|bytes| *bytes <= 9_007_199_254_740_991)? as usize;
    let content = &output[section.content_start..];
    let unconsumed = match content.strip_prefix("[no output available]") {
        Some(rest) if preview_bytes == 0 => rest,
        _ => content.get(preview_bytes..)?,
    };
    if !unconsumed.is_empty() && !re!(r"^\r?\n").test(unconsumed) {
        return None;
    }
    let breaks = re!(r"^(?:\r?\n)+").exec(unconsumed).map_or(0, |found| found.end());
    Some(&unconsumed[breaks..])
}

fn parse_kimi_wait_for_extra_tasks(output: &str) -> Vec<WaitForTask> {
    let sections = kimi_wait_for_sections(output);
    let Some(index) = sections.iter().position(|section| section.name == "completed_during_wait") else { return Vec::new() };
    let end = sections.get(index + 1).map_or(output.len(), |next| next.start);
    let block = trim(&output[sections[index].content_start..end]);
    re!(r"\r?\n---\r?\n").split(block).into_iter().filter_map(|entry| parse_kimi_wait_for_task_block(entry, false)).collect()
}

/// `None`: not the output of `WaitFor`.
pub fn parse_kimi_wait_for_output(tool_name: &str, output: Option<&str>) -> Option<Vec<WaitForTask>> {
    let output = output.filter(|output| compact_tool_name(tool_name) == "waitfor" && !output.is_empty())?;
    let sections = kimi_wait_for_sections(output);
    let header = parse_kimi_wait_for_fields(&output[..sections.first().map_or(output.len(), |section| section.start)]);
    if header.get("waitstatus").map(|status| status.to_lowercase()).as_deref() != Some("completed") {
        return Some(Vec::new());
    }
    let (Some(header_task_id), Some(first)) = (filled(&header, "taskid"), sections.first().filter(|section| section.name == "finished")) else {
        return Some(Vec::new());
    };
    let after = sections.get(1);
    let finished_block = trim(&output[first.content_start..after.map_or(output.len(), |section| section.start)]);
    let Some(finished) = parse_kimi_wait_for_task_block(finished_block, true).filter(|task| task.task_id == header_task_id) else {
        return Some(Vec::new());
    };
    let mut tasks = vec![finished];
    let authenticated_tail = match after {
        Some(section) if section.name == "output" => slice_after_kimi_wait_for_output(output, section, &parse_kimi_wait_for_fields(finished_block)),
        Some(section) => Some(&output[section.start..]),
        None => None,
    };
    for extra in authenticated_tail.map(parse_kimi_wait_for_extra_tasks).unwrap_or_default() {
        if !tasks.iter().any(|task| task.task_id == extra.task_id) {
            tasks.push(extra);
        }
    }
    Some(tasks)
}

/// The task a Kimi review prompt is about, and its status.
pub fn parse_kimi_task_turn_prompt(prompt: Option<&str>) -> (Option<String>, Option<String>) {
    let prompt = prompt.unwrap_or_default();
    let source = re!(r#"\bsource_id=(?:"([^"]+)"|'([^']+)'|([^\s>]+))"#).exec(prompt);
    let notification = re!(r#"\bid=(?:"|')task:([^:"']+):([^"']+)(?:"|')"#).exec(prompt);
    let kind = re!(r#"\btype=(?:"|')task\.([^"']+)(?:"|')"#).exec(prompt);
    let from_notification = |group| notification.as_ref().and_then(|found| found.get(group));
    let source = source.as_ref().and_then(|found| found.get(1).or_else(|| found.get(2)).or_else(|| found.get(3)));
    let status = kind.as_ref().and_then(|found| found.get(1));
    (source.or_else(|| from_notification(1)).map(str::to_owned), status.or_else(|| from_notification(2)).map(str::to_owned))
}

pub fn task_status_from_notification_type(notification_type: &str) -> String {
    let status = trim(notification_type.strip_prefix("task.").unwrap_or(notification_type));
    if status.is_empty() { "completed".to_owned() } else { status.to_owned() }
}

/// `JSON.parse(value)`, or nothing.
pub fn maybe_parse_json(value: Option<&str>) -> Option<Value> {
    value.filter(|value| !value.is_empty()).and_then(|value| tb_js::json::parse(value).ok())
}

/// `isDeepStrictEqual`
pub fn deep_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| deep_equal(a, b)),
        (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(key, value)| b.get(key).is_some_and(|other| deep_equal(value, other))),
        _ => a == b,
    }
}
