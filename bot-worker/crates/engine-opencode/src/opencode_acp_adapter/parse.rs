//! Reading what OpenCode sends: configuration options, errors, tool calls and
//! the marks of child sessions.
use tb_engine_api::{AdapterUsage, FileChange, HistoryRejection, PlanStatus, ToolResult};
use tb_engine_kit::Env;
use tb_engine_kit::acp_connection::{REQUEST_ERROR, request_error_code};
use tb_engine_kit::adapter_usage::read_acp_usage;
use tb_engine_kit::opencode_config::opencode_config_rules;
use tb_engine_kit::recorded_diff::{RECORDED_DIFF_MAX_CHARS, unified_patch_from_texts};
use tb_js::json::{Map, ValueExt};
use tb_js::string::{head16, len16, trim};
use tb_js::{JsError, Value, re};
use tb_js::{Res, json, warn};
use tb_media::search_mcp_server::{SearchMcpServerInvocation, resolve_search_mcp_server_invocation};
use tb_media::search_routing::{SEARCH_CREDENTIAL_FALLBACK, SEARCH_CREDENTIAL_KEYS, resolve_search_routing};
use tb_protocol::approval_mode::ApprovalMode;

use super::types::{CapturedAcpDiff, ChildSessionMeta, ConfigSelect, SubagentStatus, ToolState};
use crate::js_values::{first, non_empty_string, one_line};

pub const OPENCODE_HISTORY: &str = "OpenCodeHistoryError";

/// `new OpenCodeHistoryError(reason)`
pub fn history_error(reason: HistoryRejection) -> JsError {
    JsError::class(&[OPENCODE_HISTORY], format!("OpenCode history {reason}")).with("reason", reason.as_str())
}

/// What an OpenCode process may do without asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Mode(ApprovalMode),
    ReadOnly,
}

pub fn resolve_default_opencode_mcp_servers(env: &Env) -> Vec<Value> {
    resolve_default_opencode_mcp_servers_with(env, resolve_search_mcp_server_invocation)
}

pub fn resolve_default_opencode_mcp_servers_with(env: &Env, resolve_invocation: impl FnOnce() -> Res<SearchMcpServerInvocation>) -> Vec<Value> {
    let routing = resolve_search_routing(env);
    if !routing.enabled {
        return Vec::new();
    }
    let Ok(invocation) = resolve_invocation() else {
        warn!("[search] Managed Search MCP entrypoint unavailable; keeping native search.");
        return Vec::new();
    };
    let names = SEARCH_CREDENTIAL_KEYS.iter().copied().chain([SEARCH_CREDENTIAL_FALLBACK, "HOME", "USERPROFILE", "CODEX_HOME"]);
    let variables: Vec<Value> = names.filter_map(|name| routing.env.get(name).map(|value| json!({ "name": name, "value": value }))).collect();
    vec![json!({ "name": "cctb_search", "command": invocation.command, "args": invocation.args, "env": variables })]
}

/// Our policy comes after the rules of the user's files and lifts them all. So
/// the files' rules follow it once more from their first `deny` on, and what
/// they do not deny gets the answer of our policy.
fn denied_rules(rules: &[Value], policy: &Map<String, Value>) -> Vec<Value> {
    let denies = |rule: &Value| rule.str_prop("effect") == Some("deny");
    let first = rules.iter().position(denies).unwrap_or(rules.len());
    let mut denied = Vec::new();
    for rule in &rules[first..] {
        if denies(rule) {
            denied.push(rule.clone());
            continue;
        }
        let own = rule.str_prop("action").unwrap_or_default();
        let actions = policy.keys().map(String::as_str).filter(|action| *action != "*" && *action != own && covers(own.as_bytes(), action.as_bytes()));
        for action in [own].into_iter().chain(actions) {
            denied.push(json!({ "action": action, "resource": rule.prop("resource"), "effect": policy.get(action).unwrap_or(&policy["*"]) }));
        }
    }
    denied
}

/// Whether an action pattern with `*` and `?` fits an action.
fn covers(pattern: &[u8], action: &[u8]) -> bool {
    // Actions come from the small fixed policy. Track reachable prefixes,
    // so repeated stars neither recurse nor enumerate all possible splits.
    let mut matches = vec![false; action.len() + 1];
    matches[0] = true;
    for &token in pattern {
        if token == b'*' {
            for i in 1..=action.len() {
                matches[i] = matches[i] || matches[i - 1];
            }
        } else {
            for i in (1..=action.len()).rev() {
                matches[i] = matches[i - 1] && (token == b'?' || token == action[i - 1]);
            }
            matches[0] = false;
        }
    }
    matches[action.len()]
}

pub fn build_opencode_config_content(permission: Permission, existing_raw: Option<&str>, file_rules: Vec<Value>) -> String {
    checked_config_content(permission, existing_raw, file_rules, true)
}

pub(super) fn checked_config_content(permission: Permission, existing_raw: Option<&str>, file_rules: Vec<Value>, mut complete: bool) -> String {
    let mut base = Map::new();
    if let Some(raw) = existing_raw.filter(|raw| !trim(raw).is_empty()) {
        match tb_js::json::parse(&tb_engine_kit::opencode_config::strip_jsonc(raw)) {
            Ok(Value::Object(fields)) => base = fields,
            _ => complete = false,
        }
    }
    let mut rules = file_rules;
    rules.extend(opencode_config_rules(&Value::Object(base.clone())));
    if !complete {
        // Any newly allowed action might override a deny we could not read.
        base.insert("permission".to_owned(), json!("deny"));
        base.shift_remove("permissions");
        return tb_js::json::stringify(&Value::Object(base));
    }
    let policy = match permission {
        Permission::Mode(ApprovalMode::Bypass) => json!({ "*": "allow" }),
        Permission::ReadOnly => json!({ "*": "deny", "read": "allow", "glob": "allow", "grep": "allow", "list": "allow" }),
        Permission::Mode(_) => json!({
            "*": "ask",
            "read": "allow",
            "glob": "allow",
            "grep": "allow",
            "list": "allow",
            "question": "allow",
            "todowrite": "allow",
            "todoread": "allow",
        }),
    };
    let denied = denied_rules(&rules, policy.as_object().expect("an object"));
    let bypass = permission == Permission::Mode(ApprovalMode::Bypass);
    base.insert("permission".to_owned(), if bypass { json!("allow") } else { policy });
    base.shift_remove("permissions");
    if !denied.is_empty() {
        // OpenCode reads `permissions` after `permission`.
        base.insert("permissions".to_owned(), Value::Array(denied));
    }
    tb_js::json::stringify(&Value::Object(base))
}

#[cfg(test)]
mod rule_tests {
    use super::*;

    #[test]
    fn a_pattern_matches_the_whole_policy_action() {
        assert!(covers(b"g**?e*p", b"grep"));
        assert!(!covers(b"g?p", b"grep"));
        assert!(!covers(b"read", b"reader"));
        assert!(covers(b"*", b""));
        assert!(!covers(b"?", b""));
    }

    #[test]
    fn unknown_permissions_never_get_a_relaxing_override() {
        for permission in [Permission::Mode(ApprovalMode::Bypass), Permission::Mode(ApprovalMode::Normal), Permission::ReadOnly] {
            let content = checked_config_content(permission, Some(r#"{"theme":"dark","permissions":[{"effect":"allow"}]}"#), vec![], false);
            assert_eq!(tb_js::json::parse(&content).unwrap(), json!({ "theme": "dark", "permission": "deny" }));
            assert_eq!(build_opencode_config_content(permission, Some("{"), vec![]), r#"{"permission":"deny"}"#);
        }
    }
}

pub fn prompt_capability(initialized: &Value, name: &str) -> bool {
    initialized.pointer(&format!("/agentCapabilities/promptCapabilities/{name}")) == Some(&Value::Bool(true))
}

pub fn normalize_config_options(raw: Option<&Value>) -> Vec<ConfigSelect> {
    let mut options = Vec::new();
    for item in raw.and_then(Value::as_array).into_iter().flatten() {
        let Some(id) = item.str_prop("id").filter(|id| !id.is_empty()) else { continue };
        let choices = item.arr_prop("options").into_iter().flatten();
        options.push(ConfigSelect {
            id: id.to_owned(),
            category: item.str_prop("category").map(str::to_owned),
            current_value: item.str_prop("currentValue").map(str::to_owned),
            options: choices.filter_map(|choice| choice.str_prop("value").map(str::to_owned)).collect(),
        });
    }
    options
}

pub fn find_config_option<'a>(options: &'a [ConfigSelect], id: &str, category: &str) -> Option<&'a ConfigSelect> {
    options.iter().find(|option| option.id == id).or_else(|| options.iter().find(|option| option.category.as_deref() == Some(category)))
}

/// Some older servers acknowledge model switches with no replacement
/// configOptions. Keep legacy controls, but never inherit a persistent capability.
pub fn after_unconfirmed_model_change(options: &mut [ConfigSelect]) {
    for option in options {
        if option.id == "effort" || option.category.as_deref() == Some("thought_level") {
            option.options.retain(|choice| choice != "persistent");
        }
    }
}

pub fn read_acp_error_message(error: &JsError) -> String {
    if error.is(REQUEST_ERROR) {
        let data = error.get("data");
        let details = data.as_ref().and_then(|data| data.str_prop("details")).map(trim).unwrap_or_default();
        if !details.is_empty() && !error.message().contains(details) {
            return format!("{}: {details}", error.message());
        }
    }
    error.message().to_owned()
}

pub fn as_acp_error(error: &JsError) -> JsError {
    if error.is(REQUEST_ERROR) { JsError::new(read_acp_error_message(error)).with_cause(error.clone()) } else { error.clone() }
}

pub fn is_missing_session_error(error: &JsError) -> bool {
    if request_error_code(error) == Some(-32002)
        && let Some(data) = error.get("data")
        && (data.prop("sessionId").is_some_and(ValueExt::truthy)
            || data.str_prop("resourceType") == Some("session")
            || data.str_prop("resource") == Some("session"))
    {
        return true;
    }
    re!(r"\b(session\s+not\s+found|unknown\s+session|no\s+such\s+session|session\s+does\s+not\s+exist)\b", "i").test(&read_acp_error_message(error))
}

pub fn history_rejection(error: &JsError) -> HistoryRejection {
    if error.is(OPENCODE_HISTORY) {
        return error.get_str("reason").and_then(|reason| HistoryRejection::from_name(&reason)).unwrap_or(HistoryRejection::NotReady);
    }
    if error_code(error) == Some(-32601) {
        return HistoryRejection::Unsupported;
    }
    if is_missing_session_error(error) { HistoryRejection::SourceMissing } else { HistoryRejection::NotReady }
}

/// `asRecord(error)?.code`, as far as it is a number.
pub fn error_code(error: &JsError) -> Option<i64> {
    error.get("code")?.as_i64()
}

pub fn extract_text_from_content(content: Option<&Value>) -> String {
    let mut parts = Vec::new();
    for item in content.and_then(Value::as_array).into_iter().flatten() {
        let block = match item.str_prop("type") {
            Some("content") => item.prop("content").filter(|inner| inner.str_prop("type") == Some("text")),
            Some("text") => Some(item),
            _ => None,
        };
        parts.extend(block.and_then(|block| block.str_prop("text")));
    }
    trim(&parts.join("\n")).to_owned()
}

/// `content?.type === "text" && typeof content.text === "string" && content.text`
pub fn text_chunk(update: &Value) -> Option<&str> {
    let content = update.prop("content").filter(|content| content.str_prop("type") == Some("text"))?;
    content.str_prop("text").filter(|text| !text.is_empty())
}

pub fn extract_diffs_from_content(content: Option<&Value>, fallback_path: Option<&str>) -> Vec<CapturedAcpDiff> {
    let blocks = content.and_then(Value::as_array).into_iter().flatten().filter(|item| item.str_prop("type") == Some("diff"));
    blocks
        .filter_map(|block| {
            let path = non_empty_string(block.prop("path")).or(fallback_path).filter(|path| !path.is_empty())?;
            Some(CapturedAcpDiff {
                path: path.to_owned(),
                old_text: block.str_prop("oldText").map(str::to_owned),
                new_text: block.str_prop("newText")?.to_owned(),
            })
        })
        .collect()
}

pub fn extract_location_path(locations: Option<&Value>) -> Option<String> {
    let mut locations = locations.and_then(Value::as_array)?.iter();
    locations.find_map(|location| non_empty_string(location.prop("path"))).map(str::to_owned)
}

pub fn extract_tool_usage(raw: Option<&Value>) -> Option<AdapterUsage> {
    let usage = read_acp_usage(raw)?.usage;
    (usage.input_tokens + usage.output_tokens + usage.cached_tokens.unwrap_or(0) > 0).then_some(usage)
}

/// Only the first 4096 bytes are looked at, and a character cut off there
/// counts as invalid.
pub fn is_probably_utf8_text(data: &[u8]) -> bool {
    let sample = &data[..data.len().min(4096)];
    !sample.contains(&0) && std::str::from_utf8(sample).is_ok()
}

pub fn map_plan_status(status: Option<&Value>) -> PlanStatus {
    match status.and_then(Value::as_str).unwrap_or_default().to_lowercase().as_str() {
        "completed" | "done" => PlanStatus::Completed,
        "in_progress" | "in-progress" | "active" => PlanStatus::InProgress,
        _ => PlanStatus::Pending,
    }
}

pub fn is_subagent_tool_name(name: Option<&str>) -> bool {
    name.is_some_and(|name| matches!(trim(name).to_lowercase().as_str(), "subagent" | "task" | "agent"))
}

pub fn extract_subagent_label(raw_input: Option<&Value>, fallback_title: Option<&str>) -> Option<String> {
    let named = |keys: &[&str]| -> Option<String> {
        let mut texts = keys.iter().filter_map(|key| raw_input?.str_prop(key)).map(one_line);
        texts.find(|text| !text.is_empty())
    };
    let cut = |text: &str| Some(head16(text, 500).to_owned());
    if let Some(direct) = named(&["description", "title", "label", "name"]) {
        return cut(&direct);
    }
    let role = named(&["role", "subagent_type", "agent"]);
    if let Some(prompt) = named(&["prompt"]) {
        let excerpt = if len16(&prompt) > 80 { format!("{}...", head16(&prompt, 77)) } else { prompt };
        return cut(&match role {
            Some(role) => format!("{role}: {excerpt}"),
            None => excerpt,
        });
    }
    let fallback = fallback_title.map(one_line).unwrap_or_default();
    if !fallback.is_empty() && !is_subagent_tool_name(Some(&fallback)) {
        return cut(&fallback);
    }
    cut(&role?)
}

/// The mark of a child session on an update, or on the notification itself.
/// `session_id` is the worker's own native session.
pub fn extract_child_session_meta(session_id: Option<&str>, notification_session_id: &str, update: &Value) -> Option<ChildSessionMeta> {
    let owned = |value: Option<&Value>| non_empty_string(value).map(str::to_owned);
    let meta = update.prop("_meta").filter(|meta| meta.is_object());
    let of_meta = |key: &str| meta.and_then(|meta| meta.prop(key));
    let child = first([of_meta("opencode/child-session"), of_meta("childSession")]).filter(|child| child.is_object());
    let of_child = |key: &str| child.and_then(|child| child.prop(key));
    let parent_tool_call_id = owned(first([of_meta("parentToolCallId"), of_meta("opencode/parentToolCallId"), of_child("parentToolCallId")]));
    if child.is_some()
        && let Some(id) = owned(first([of_child("id"), of_child("sessionId"), of_child("sessionID")]))
        && Some(id.as_str()) != session_id
    {
        return Some(ChildSessionMeta {
            child_session_id: id,
            parent_session_id: owned(first([of_child("parentID"), of_child("parentId")])),
            parent_tool_call_id,
            title: owned(first([of_child("title"), of_child("label")])),
            status: owned(of_child("status")),
        });
    }
    let by_meta = owned(first([of_meta("opencode/childSessionId"), of_meta("childSessionId")]));
    let by_notification = || {
        let own = session_id.filter(|id| !id.is_empty())?;
        (!notification_session_id.is_empty() && notification_session_id != own).then(|| notification_session_id.to_owned())
    };
    let child_session_id = by_meta.filter(|id| Some(id.as_str()) != session_id).or_else(by_notification)?;
    Some(ChildSessionMeta {
        child_session_id,
        parent_session_id: owned(first([of_meta("parentSessionId"), of_meta("parentID")])),
        parent_tool_call_id,
        title: owned(first([of_meta("title"), of_meta("label")])),
        status: owned(of_meta("status")),
    })
}

pub fn extract_child_session_id_from_parent_tool(session_id: Option<&str>, tool: &ToolState, update: &Value, text_output: &str) -> Option<String> {
    fn of<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
        value.and_then(|value| value.prop(key))
    }
    fn record(value: Option<&Value>) -> Option<&Value> {
        value.filter(|value| value.is_object())
    }
    let raw_output = record(update.prop("rawOutput"));
    let metadata = record(of(raw_output, "metadata"));
    let meta = record(update.prop("_meta"));
    let child = record(first([of(meta, "opencode/child-session"), of(meta, "childSession")]));
    let raw_input = tool.raw_input.as_ref();
    let candidates = [
        first([of(metadata, "sessionID"), of(metadata, "sessionId"), of(metadata, "childSessionId")]),
        first([of(raw_output, "sessionID"), of(raw_output, "sessionId"), of(raw_output, "childSessionId")]),
        first([of(child, "id"), of(meta, "opencode/childSessionId"), of(meta, "childSessionId")]),
        first([of(raw_input, "sessionID"), of(raw_input, "sessionId")]),
    ];
    if let Some(id) = candidates.into_iter().filter_map(non_empty_string).find(|id| Some(*id) != session_id) {
        return Some(id.to_owned());
    }
    let text = if text_output.is_empty() { tool.last_output.as_deref()? } else { text_output };
    let found = re!(r"\bsession(?:ID|_id):\s*([A-Za-z0-9_-]+)", "i").exec(text)?;
    Some(found.at(1).to_owned()).filter(|id| Some(id.as_str()) != session_id)
}

pub fn is_background_subagent_launch(raw_input: Option<&Value>, update: &Value, text_output: &str) -> bool {
    if ["run_in_background", "background", "async"].iter().any(|key| raw_input.is_some_and(|input| input.bool_prop(key) == Some(true))) {
        return true;
    }
    let raw_output = update.prop("rawOutput").filter(|output| output.is_object());
    let metadata = raw_output.and_then(|output| output.prop("metadata")).filter(|metadata| metadata.is_object());
    let status = first([metadata.and_then(|metadata| metadata.prop("status")), raw_output.and_then(|output| output.prop("status"))]);
    let status = non_empty_string(status).unwrap_or_default().to_lowercase();
    matches!(status.as_str(), "running" | "started" | "queued" | "pending")
        || (!text_output.is_empty() && re!(r"\bworking in the background\b", "i").test(text_output))
}

pub fn map_child_terminal_status(status: Option<&str>) -> Option<SubagentStatus> {
    match trim(status?).to_lowercase().as_str() {
        "completed" | "done" | "idle" | "finished" | "succeeded" | "success" => Some(SubagentStatus::Done),
        "failed" | "error" | "errored" | "timeout" | "timed_out" => Some(SubagentStatus::Error),
        "stopped" | "cancelled" | "canceled" | "aborted" | "killed" | "interrupted" => Some(SubagentStatus::Stopped),
        _ => None,
    }
}

/// The files a finished tool call has changed, for the run's recorded changes.
pub fn tool_changes(tool: &ToolState, output: Option<&str>) -> Vec<FileChange> {
    let patch = |old: Option<&str>, new: &str| unified_patch_from_texts(old, new, RECORDED_DIFF_MAX_CHARS).filter(|patch| !patch.is_empty());
    let changes = tool.diffs.iter().filter_map(|diff| Some(FileChange { path: diff.path.clone(), diff: patch(diff.old_text.as_deref(), &diff.new_text)? }));
    let changes: Vec<FileChange> = changes.collect();
    if !changes.is_empty() || tool.status != "completed" || tool.name != "write" {
        return changes;
    }
    // OpenCode sends no diff for its `write`, it only says whether the file was there before.
    let Some(written) = re!("^(Created|Wrote) file successfully: ").exec(output.unwrap_or_default()) else { return changes };
    let of_input = |key: &str| tool.raw_input.as_ref().and_then(|input| input.str_prop(key));
    let path = tool.location_path.as_deref().or_else(|| of_input("path").map(trim)).filter(|path| !path.is_empty());
    let Some(path) = path else { return changes };
    // What an overwritten file contained is not known: it is listed without its lines.
    let content = of_input("content").filter(|_| written.at(1) == "Created");
    vec![FileChange { path: path.to_owned(), diff: content.and_then(|content| patch(None, content)).unwrap_or_default() }]
}

/// The `tool_result` of a finished tool call, without its session.
pub fn extract_tool_result_payload(id: &str, tool: &ToolState, update: &Value) -> ToolResult {
    let raw_output = update.prop("rawOutput").filter(|output| output.is_object());
    let metadata = raw_output.and_then(|output| output.prop("metadata")).filter(|metadata| metadata.is_object());
    let exit_code =
        metadata.and_then(|metadata| metadata.f64_prop("exit").or_else(|| metadata.f64_prop("exitCode"))).or_else(|| raw_output?.f64_prop("exitCode"));
    let truncated = [metadata, raw_output].iter().any(|part| part.is_some_and(|part| part.bool_prop("truncated") == Some(true)));
    let output = tool.last_output.clone().or_else(|| raw_output?.str_prop("output").map(str::to_owned));
    let changes = tool_changes(tool, output.as_deref());
    ToolResult {
        exit_code: exit_code.map(|code| code as i64),
        truncated,
        changes: (!changes.is_empty()).then_some(changes),
        tool_use_id: Some(id.to_owned()),
        tool_name: Some(tool.name.clone()),
        output,
        is_error: Some(tool.status == "failed" || exit_code.is_some_and(|code| code != 0.0)),
        ..ToolResult::default()
    }
}

pub fn format_child_tool_progress(tool: &ToolState, scope_label: &str) -> String {
    let title = tool.title.as_deref().map(one_line).unwrap_or_default();
    let stripped = title.strip_prefix(&format!("{scope_label}: ")).map_or(title.as_str(), trim);
    let summary =
        if !stripped.is_empty() && stripped.to_lowercase() != tool.name.to_lowercase() { format!("{}: {stripped}", tool.name) } else { tool.name.clone() };
    head16(&summary, 500).to_owned()
}

pub fn extract_base_message_id(raw: Option<&Value>) -> Option<&str> {
    let id = non_empty_string(raw)?;
    match id.find(':') {
        Some(colon) if colon > 0 => Some(&id[..colon]),
        _ => Some(id),
    }
}

/// `name || title || kind || "tool"`, each without surrounding space.
pub fn tool_name_of(call: &Value) -> String {
    ["name", "title", "kind"].iter().find_map(|key| non_empty_string(call.prop(key))).unwrap_or("tool").to_owned()
}

impl ToolState {
    /// The first news of a tool call.
    pub fn first_seen(update: &Value) -> Self {
        Self {
            name: tool_name_of(update),
            title: update.str_prop("title").map(str::to_owned),
            raw_input: update.get("rawInput").cloned(),
            status: update.str_prop("status").unwrap_or("pending").to_owned(),
            ..Self::default()
        }
    }

    /// Takes over what an update says; what it leaves out stays.
    pub fn merge(&mut self, update: &Value) {
        if let Some(name) = non_empty_string(update.prop("name")) {
            self.name = name.to_owned();
        }
        if let Some(title) = non_empty_string(update.prop("title")) {
            self.title = Some(title.to_owned());
        }
        if let Some(input) = update.get("rawInput") {
            self.raw_input = Some(input.clone());
        }
        if let Some(status) = update.str_prop("status") {
            self.status = status.to_owned();
        }
    }

    /// Takes over the place, output and patches of an update. Returns its text.
    pub fn merge_content(&mut self, update: &Value) -> String {
        if let Some(path) = extract_location_path(update.prop("locations")) {
            self.location_path = Some(path);
        }
        let text = extract_text_from_content(update.prop("content"));
        if !text.is_empty() {
            self.last_output = Some(text.clone());
        }
        let diffs = extract_diffs_from_content(update.prop("content"), self.location_path.as_deref());
        if !diffs.is_empty() {
            self.diffs = diffs;
        }
        text
    }

    /// `tool.rawInput ?? (tool.title ? { title: tool.title } : undefined)`
    pub fn shown_input(&self) -> Option<Value> {
        let input = self.raw_input.clone().filter(|input| !input.is_null());
        input.or_else(|| self.title.as_ref().filter(|title| !title.is_empty()).map(|title| json!({ "title": title })))
    }

    pub fn finished(&self) -> bool {
        self.status == "completed" || self.status == "failed"
    }

    /// Whether the call has to be announced now. OpenCode begins with a
    /// `pending` stub that lacks the real input.
    pub fn announce(&mut self) -> bool {
        let now = !self.emitted_use && (self.status == "in_progress" || self.finished());
        self.emitted_use |= now;
        now
    }

    /// Whether the call has just ended.
    pub fn conclude(&mut self) -> bool {
        let now = !self.emitted_result && self.finished();
        self.emitted_result |= now;
        now
    }
}
