//! Tool panels and the plan panel of a run card.
use tb_engine_api::Locale;
use tb_js::Value;
use tb_js::json::ValueExt;
use tb_js::string::{head16, is_space, join_present, len16, trim};
use tb_locale::host_t;

use super::state::{CoreToolEntry, TOOL_OUTPUT_MAX, ToolStatus};
use super::text::{shorten_path, truncate};
use crate::elements::{Panel, collapsible_panel};

const COLLAPSE_TOOL_THRESHOLD: usize = 3;
const TOOL_HEADER_SUMMARY_MAX: usize = 80;
const TOOL_INPUT_FIELD_MAX: usize = 600;
const TOOL_BODY_TOTAL_MAX: usize = 2500;

/// The panels of consecutive tools while the run goes on.
pub(super) fn render_tool_group(tools: &[&CoreToolEntry], locale: Locale, elements: &mut Vec<Value>) {
    if tools.len() < COLLAPSE_TOOL_THRESHOLD {
        elements.extend(tools.iter().map(|tool| tool_panel(tool, locale)));
    } else if let Some((latest, prior)) = tools.split_last() {
        elements.push(collapsed_tool_summary(prior, locale));
        elements.push(tool_panel(latest, locale));
    }
}

fn tool_panel(tool: &CoreToolEntry, locale: Locale) -> Value {
    let body = tool_body(tool, locale);
    collapsible_panel(Panel {
        title: tool_header(tool),
        expanded: tool.status == ToolStatus::Running,
        color: if tool.status == ToolStatus::Error { "red" } else { "blue" },
        body: if body.is_empty() { format!("_{}_", host_t!(locale, "无输出")) } else { body },
    })
}

fn collapsed_tool_summary(tools: &[&CoreToolEntry], locale: Locale) -> Value {
    let lines: Vec<String> = tools.iter().map(|tool| format!("- {}", tool_header(tool))).collect();
    collapsible_panel(Panel { title: format!("{} ({})", host_t!(locale, "工具调用"), tools.len()), expanded: false, color: "blue", body: lines.join("\n") })
}

pub(super) fn tool_header(tool: &CoreToolEntry) -> String {
    let icon = match tool.status {
        ToolStatus::Done => "✅",
        ToolStatus::Error => "❌",
        ToolStatus::Running => "⏳",
    };
    let (name, summary) = (format_tool_name(&tool.tool_name), tool.summary());
    if summary.is_empty() { format!("{icon} **{name}**") } else { format!("{icon} **{name}** — {summary}") }
}

/// MCP tools arrive as `mcp__server__tool`; show them as a readable
/// "🔌 server · tool".
fn format_tool_name(name: &str) -> String {
    let Some(rest) = name.strip_prefix("mcp__") else { return name.to_owned() };
    match rest.split_once("__") {
        Some((server, tool)) if !server.is_empty() => format!("🔌 {} · {tool}", server.replace('_', " ")),
        _ => format!("🔌 {}", rest.replace("__", " · ")),
    }
}

fn tool_body(tool: &CoreToolEntry, locale: Locale) -> String {
    // TodoWrite is Claude's plan/checklist — render it as ☐/✅ items, not a raw
    // JSON dump or a useless "todos updated" output.
    if tool.tool_name == "TodoWrite" {
        return tool.tool_input.as_ref().map(todo_list).unwrap_or_default();
    }
    let mut parts = Vec::new();
    let input = render_tool_input(tool);
    if !input.is_empty() {
        parts.push(input);
    }
    match tool.output.as_deref().filter(|output| !trim(output).is_empty()) {
        Some(output) => {
            let shown = truncate(output, TOOL_OUTPUT_MAX);
            // Annotate the output with its line count (computed from the full
            // output, so it stays accurate even when the shown block is
            // truncated).
            let lines = output.trim_end_matches('\n').bytes().filter(|byte| *byte == b'\n').count() + 1;
            let meta = if lines > 1 { format!(" · {}", host_t!(locale, "{0} 行", lines)) } else { String::new() };
            let title = if tool.status == ToolStatus::Error { "Error" } else { "Output" };
            parts.push(format!("**{title}**{meta}\n```\n{shown}\n```"));
        }
        None if tool.status == ToolStatus::Running => parts.push(format!("_{}_", host_t!(locale, "运行中…"))),
        None => {}
    }
    let body = parts.join("\n\n");
    if len16(&body) <= TOOL_BODY_TOTAL_MAX { body } else { format!("{}…", head16(&body, TOOL_BODY_TOTAL_MAX)) }
}

fn completed(todos: &[Value]) -> usize {
    todos.iter().filter(|todo| todo.str_prop("status") == Some("completed")).count()
}

/// The dedicated plan panel showing the latest TodoWrite/Codex plan (always
/// visible).
pub(super) fn todo_plan_panel(plan: Option<&Value>, locale: Locale, expanded: bool) -> Option<Value> {
    let plan = plan?;
    let list = todo_list(plan);
    if list.is_empty() {
        return None;
    }
    let todos = plan.arr_prop("todos").map_or(&[][..], Vec::as_slice);
    Some(collapsible_panel(Panel {
        title: format!("{} · {}/{}", host_t!(locale, "📋 计划"), completed(todos), todos.len()),
        expanded,
        color: "grey",
        body: list,
    }))
}

/// Render a TodoWrite todo list as a checklist (read-only display of Claude's
/// plan).
fn todo_list(input: &Value) -> String {
    let line = |todo: &Value| {
        let text = |key| trim(todo.str_prop(key).unwrap_or(""));
        let (content, active) = (text("content"), text("activeForm"));
        let first = |a, b| if str::is_empty(a) { b } else { a };
        if content.is_empty() && active.is_empty() {
            return None;
        }
        Some(match todo.str_prop("status") {
            Some("completed") => format!("✅ {}", first(content, active)),
            Some("in_progress") => format!("🔄 **{}**", first(active, content)),
            _ => format!("⬜ {}", first(content, active)),
        })
    };
    let lines: Vec<String> = input.arr_prop("todos").into_iter().flatten().filter_map(line).collect();
    lines.join("\n")
}

/// `value.replace(/\s+/g, " ").trim()`, no further than `max` needs it.
fn one_line(text: &str, max: usize) -> String {
    let (mut out, mut units) = (String::new(), 0);
    for ch in trim(text).chars() {
        let space = is_space(ch);
        if space && out.ends_with(' ') {
            continue;
        }
        let ch = if space { ' ' } else { ch };
        units += ch.len_utf16();
        out.push(ch);
        if units > max {
            break;
        }
    }
    truncate(&out, max)
}

pub(super) fn summarize_tool_input(name: &str, input: Option<&Value>) -> String {
    let Some(input) = input.filter(|input| input.is_object()) else { return String::new() };
    let pick = |key: &str, max: usize| one_line(input.str_prop(key).unwrap_or(""), max);
    let first = |keys: &[&str]| keys.iter().map(|key| pick(key, TOOL_HEADER_SUMMARY_MAX)).find(|text| !text.is_empty()).unwrap_or_default();
    match name {
        "CodexAgent" => {
            let count = input.arr_prop("receiverThreadIds").map_or(0, Vec::len);
            let parts = [first(&["action"]), if count > 0 { format!("×{count}") } else { String::new() }];
            join_present(&parts, " ")
        }
        "Bash" => first(&["command"]),
        "Read" | "Edit" | "Write" | "NotebookEdit" => shorten_path(&first(&["file_path"])),
        "Grep" => {
            let (pattern, path) = (pick("pattern", 40), pick("path", 30));
            if path.is_empty() { pattern } else { format!("{pattern} in {}", shorten_path(&path)) }
        }
        "Glob" => first(&["pattern"]),
        "WebFetch" => first(&["url"]),
        "WebSearch" => pick("query", 60),
        "Agent" | "Task" => first(&["description", "subagent_type"]),
        "TodoWrite" => {
            let todos = input.arr_prop("todos").map_or(&[][..], Vec::as_slice);
            if todos.is_empty() { String::new() } else { format!("{}/{}", completed(todos), todos.len()) }
        }
        _ => first(&["command", "file_path", "path", "query"]),
    }
}

fn render_tool_input(tool: &CoreToolEntry) -> String {
    let field = |key: &str| tool.tool_input.as_ref().and_then(|input| input.str_prop(key)).filter(|text| !text.is_empty());
    match tool.tool_name.as_str() {
        "Bash" => field("command").map(|command| format!("**Command**\n```bash\n{}\n```", truncate(command, TOOL_INPUT_FIELD_MAX))),
        "Read" | "Edit" | "Write" | "NotebookEdit" => field("file_path").map(|path| format!("**File** `{}`", shorten_path(path))),
        "Grep" => {
            let pattern = field("pattern").map(|pattern| format!("**Pattern** `{pattern}`"));
            let path = field("path").map(|path| format!("**Path** `{}`", shorten_path(path)));
            Some([pattern, path].into_iter().flatten().collect::<Vec<_>>().join("\n"))
        }
        "WebFetch" => field("url").map(|url| format!("**URL** {url}")),
        "WebSearch" => field("query").map(|query| format!("**Query** `{}`", truncate(query, TOOL_INPUT_FIELD_MAX))),
        _ => None,
    }
    .unwrap_or_default()
}

/// Whether a tool belongs to the process list: TodoWrite is surfaced as the
/// dedicated plan panel.
pub(super) fn listed(tool: &CoreToolEntry) -> bool {
    tool.tool_name != "TodoWrite"
}

/// `labels.processSteps(count)`
pub(super) fn steps(locale: Locale, count: usize) -> String {
    if count == 1 { host_t!(locale, "1 步") } else { host_t!(locale, "{0} 步", count) }
}
