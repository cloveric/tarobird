//! Antigravity's own task list: the `task.md` artifact, the `update_steps`
//! tool and ACP plans, as the plan the App shows.
use tb_engine_api::{PlanItem, PlanStatus};
use tb_js::json::ValueExt;
use tb_js::string::{head16, trim};
use tb_js::{Value, re};
use tb_protocol::run_plan::{MAX_RUN_PLAN_ITEM_CHARS, MAX_RUN_PLAN_ITEMS};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AntigravityTaskPlanSummary {
    pub todos: Vec<PlanItem>,
    pub total: usize,
    pub completed: usize,
    pub truncated: bool,
}

impl AntigravityTaskPlanSummary {
    fn add(&mut self, content: &str, status: PlanStatus) {
        self.total += 1;
        self.completed += usize::from(status == PlanStatus::Completed);
        if self.todos.len() < MAX_RUN_PLAN_ITEMS {
            self.todos.push(PlanItem { content: head16(content, MAX_RUN_PLAN_ITEM_CHARS).to_owned(), status });
        }
    }

    fn finished(mut self) -> Self {
        self.truncated = self.total > self.todos.len();
        self
    }
}

/// `is_task_artifact` is always true for a value of this type.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AntigravityTaskPlanExtraction {
    pub markdown: Option<String>,
    pub todos: Vec<PlanItem>,
    /// Total and completed, only when the list was cut.
    pub truncated: Option<(usize, usize)>,
}

impl AntigravityTaskPlanExtraction {
    fn of(parsed: AntigravityTaskPlanSummary, markdown: Option<String>) -> Self {
        let truncated = parsed.truncated.then_some((parsed.total, parsed.completed));
        Self { markdown, todos: parsed.todos, truncated }
    }
}

/// What is already known about the tool call an update belongs to.
#[derive(Clone, Debug, Default)]
pub struct ExtractAntigravityTaskPlanOptions<'a> {
    pub tool_kind: Option<&'a str>,
    pub tool_name: Option<&'a str>,
    pub tool_title: Option<&'a str>,
    pub tool_status: Option<&'a str>,
    pub tool_raw_input: Option<&'a Value>,
    pub tool_diff_new_text: Option<&'a str>,
    pub already_task_artifact: bool,
}

fn as_record(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| value.is_object())
}

/// A string with something in it besides white space.
fn filled<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record.str_prop(key).filter(|text| !trim(text).is_empty())
}

fn lower(value: Option<&str>) -> Option<String> {
    value.map(|value| trim(value).to_lowercase()).filter(|value| !value.is_empty())
}

fn mentions_update_steps(text: &str) -> bool {
    re!(r"\bupdate[\s_-]*steps\b", "i").test(text)
}

fn has_structured_steps_payload(steps: &[Value]) -> bool {
    steps.iter().any(|item| ["title", "content", "text"].iter().any(|key| filled(item, key).is_some()) && filled(item, "status").is_some())
}

fn normalize_path(raw: &str) -> String {
    raw.replace('\\', "/")
}

fn is_task_edit_tool(kind: Option<&str>, name: Option<&str>) -> bool {
    match lower(kind) {
        Some(kind) => kind == "edit",
        None => lower(name).is_some_and(|name| matches!(name.as_str(), "write_file" | "edit_file")),
    }
}

fn is_task_artifact_path(candidate: &str, session_id: &str, has_artifact_metadata: bool) -> bool {
    let normalized = normalize_path(candidate);
    let lower = trim(&normalized).to_lowercase();
    let is_task_file = lower.ends_with("/task.md") || lower == "task.md" || (has_artifact_metadata && re!(r"\stask\.md$").test(&lower));
    if !is_task_file {
        return false;
    }
    let clean_session = trim(&normalize_path(session_id)).to_lowercase();
    (!clean_session.is_empty() && lower.ends_with(&format!("/{clean_session}/task.md")))
        || re!(r"(?:^|[\/\s])\.gemini\/antigravity(?:-cli)?\/brain\/[^/\s]+\/task\.md$").test(&lower)
        || has_artifact_metadata
}

/// Parse Markdown task list items and total/completed counts from Antigravity's
/// `task.md` artifact, ignoring fenced code blocks. Supports `- [ ]` (pending),
/// `- [/]` / `- [-]` / `- [~]` (in_progress), and `- [x]` / `- [X]` (completed).
pub fn parse_antigravity_task_markdown_summary(markdown: &str) -> AntigravityTaskPlanSummary {
    let mut summary = AntigravityTaskPlanSummary::default();
    let mut fence: Option<char> = None;
    for line in markdown.split('\n') {
        let raw_line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(found) = re!(r"^(`{3,}|~{3,})").exec(trim(raw_line)) {
            let marker = found.at(1).chars().next();
            match fence {
                None => fence = marker,
                open if open == marker => fence = None,
                _ => {}
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let Some(found) = re!(r"^\s*(?:[-*+]|\d+[.)])\s+\[([ xX/~-])\]\s+(.+?)\s*$").exec(raw_line) else { continue };
        let content = re!(r"\s*<!--[\s\S]*?-->\s*", "g").replace_all(found.at(2), " ");
        let content = trim(&content);
        if content.is_empty() {
            continue;
        }
        let status = match found.at(1) {
            "x" | "X" => PlanStatus::Completed,
            "/" | "~" | "-" => PlanStatus::InProgress,
            _ => PlanStatus::Pending,
        };
        summary.add(content, status);
    }
    summary.finished()
}

pub fn parse_structured_step_items(entries: Option<&Value>) -> AntigravityTaskPlanSummary {
    let mut summary = AntigravityTaskPlanSummary::default();
    for entry in entries.and_then(Value::as_array).into_iter().flatten() {
        let Some(text) = ["content", "title", "text"].iter().find_map(|key| filled(entry, key)).map(trim) else { continue };
        let raw_status = entry.str_prop("status").map(|status| re!(r"[\s-]+", "g").replace_all(&trim(status).to_lowercase(), "_"));
        let marked = |mark: &str, known: bool| if known { text.to_owned() } else { format!("[{mark}] {text}") };
        match raw_status.as_deref().unwrap_or("pending") {
            "completed" | "done" | "finished" | "success" | "succeeded" => summary.add(text, PlanStatus::Completed),
            "skipped" | "cancelled" | "canceled" => {
                summary.add(&marked("skipped", re!(r"^\[skipped\]\b", "i").test(text)), PlanStatus::Completed);
            }
            "in_progress" | "inprogress" | "running" | "active" | "working" => summary.add(text, PlanStatus::InProgress),
            // Keep strict runPlanItemSchema compatibility ("pending" | "in_progress" | "completed")
            // while never counting failed steps as completed and preserving explicit failure state.
            "failed" | "error" => summary.add(&marked("failed", re!(r"^\[failed\]\b", "i").test(text)), PlanStatus::Pending),
            _ => summary.add(text, PlanStatus::Pending),
        }
    }
    summary.finished()
}

/// Parse native ACP `plan` sessionUpdate entries with exact total/completed counts.
pub fn parse_acp_plan_summary(entries: Option<&Value>) -> AntigravityTaskPlanSummary {
    parse_structured_step_items(entries)
}

/// Inspect an ACP `tool_call` / `tool_call_update` payload for Antigravity's
/// internal `task.md` artifact updates (written via `write_file` / `edit_file`).
pub fn extract_antigravity_task_plan(
    update: &Value,
    session_id: &str,
    previous_markdown: Option<&str>,
    options: &ExtractAntigravityTaskPlanOptions,
) -> Option<AntigravityTaskPlanExtraction> {
    let effective_kind = filled(update, "kind").or(options.tool_kind);
    let effective_name = filled(update, "name").or(options.tool_name);
    let normalized_name = lower(effective_name).unwrap_or_default();
    let normalized_kind = lower(effective_kind);
    let raw_input = as_record(update.prop("rawInput")).or_else(|| as_record(update.prop("args"))).or_else(|| as_record(options.tool_raw_input));
    let raw_status = update.str_prop("status").or(options.tool_status);
    let input = |key: &str| raw_input.and_then(|input| input.prop(key));
    let input_text = |key: &str| input(key).and_then(Value::as_str);

    // Antigravity CLI native checklist tool (`update_steps({ steps: [{ title, status }] })`).
    let steps = input("steps").and_then(Value::as_array);
    let is_update_steps = mentions_update_steps(&normalized_name)
        || steps.is_some_and(|steps| {
            let title_candidate = format!("{} {}", update.str_prop("title").unwrap_or(""), options.tool_title.unwrap_or(""));
            mentions_update_steps(&title_candidate)
                || (!is_task_edit_tool(effective_kind, effective_name)
                    && matches!(normalized_kind.as_deref(), None | Some("other" | "think" | "plan"))
                    && has_structured_steps_payload(steps))
        });
    if is_update_steps {
        if raw_status.is_some_and(|status| trim(status).to_lowercase() == "failed") {
            return Some(AntigravityTaskPlanExtraction::default());
        }
        return Some(AntigravityTaskPlanExtraction::of(parse_structured_step_items(input("steps")), None));
    }

    if options.already_task_artifact {
        if normalized_kind.is_some_and(|kind| kind != "edit") {
            return None;
        }
    } else if !is_task_edit_tool(effective_kind, effective_name) {
        return None;
    }

    let content = || update.arr_prop("content").into_iter().flatten();
    let is_task_artifact = options.already_task_artifact || {
        let has_artifact_metadata = as_record(input("ArtifactMetadata")).is_some();
        let locations = update.arr_prop("locations").into_iter().flatten();
        content()
            .chain(locations)
            .filter_map(|item| item.str_prop("path"))
            .chain(["Path", "path"].iter().filter_map(|key| input_text(key)))
            .chain(update.str_prop("title"))
            .chain(options.tool_title)
            .any(|candidate| is_task_artifact_path(candidate, session_id, has_artifact_metadata))
    };
    if !is_task_artifact {
        return None;
    }
    if raw_status.is_some_and(|status| trim(status).to_lowercase() != "completed") {
        return Some(AntigravityTaskPlanExtraction::default());
    }

    let diff = content().filter(|item| item.str_prop("type") == Some("diff")).filter_map(|item| item.str_prop("newText")).next_back();
    let markdown = diff
        .or(options.tool_diff_new_text)
        .map(str::to_owned)
        .or_else(|| {
            let content = input_text("Content")?;
            let previous = previous_markdown.filter(|_| input("Append") == Some(&Value::Bool(true)));
            Some(format!("{}{content}", previous.unwrap_or("")))
        })
        .or_else(|| {
            let (previous, target, replacement) = (previous_markdown?, input_text("Target")?, input_text("Replacement")?);
            (!target.is_empty() && previous.contains(target)).then(|| previous.replace(target, replacement))
        })
        .or_else(|| apply_edits(previous_markdown?, input("Edits")?.as_array().filter(|edits| !edits.is_empty())?));
    let Some(markdown) = markdown else { return Some(AntigravityTaskPlanExtraction::default()) };
    let parsed = parse_antigravity_task_markdown_summary(&markdown);
    Some(AntigravityTaskPlanExtraction::of(parsed, Some(markdown)))
}

/// Match edit_file's multi-edit contract: locate every Target against the
/// original text (non-overlapping) and apply all replacements atomically.
fn apply_edits(previous: &str, edits: &[Value]) -> Option<String> {
    let mut spans: Vec<(usize, usize, &str)> = Vec::new();
    for edit in edits {
        let field = |upper: &str, lower: &str| edit.str_prop(upper).or_else(|| edit.str_prop(lower));
        let target = field("Target", "target").filter(|target| !target.is_empty())?;
        let replacement = field("Replacement", "replacement")?;
        let before = spans.len();
        spans.extend(previous.match_indices(target).map(|(start, found)| (start, start + found.len(), replacement)));
        if spans.len() == before {
            return None;
        }
    }
    spans.sort_by_key(|(start, _, _)| *start);
    if spans.windows(2).any(|pair| pair[1].0 < pair[0].1) {
        return None;
    }
    let mut built = String::with_capacity(previous.len());
    let mut cursor = 0;
    for (start, end, replacement) in spans {
        built.push_str(&previous[cursor..start]);
        built.push_str(replacement);
        cursor = end;
    }
    built.push_str(&previous[cursor..]);
    Some(built)
}
