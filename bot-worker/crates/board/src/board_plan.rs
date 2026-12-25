//! `src/core/shared/board-plan.ts`
use tb_js::json::{Map, Value, ValueExt, parse};
use tb_js::string::trim;
use tb_js::{Res, bail, re};
use tb_locale::host_t;

use crate::board_store::{BoardPlanTaskInput, BoardReviewInput, BoardTaskPriority, ChecklistInput};

const PROMPT: &str = "把下面目标拆成一个可执行 Kanban 任务图。\n只返回 JSON，不要 Markdown，不要解释。\n字段必须匹配这个 schema：\n{0}\npriority 只能是 low/normal/high/urgent。dependsOn 使用 key，不要使用 B1 这种最终 ID。\n\n目标：{1}";

const SCHEMA: &str = r#"{"tasks":[{"key":"short-key","title":"Task title","description":"optional detail","assignee":"optional-agent","dependsOn":["short-key"],"acceptanceCriteria":["done when ..."],"checklist":["step"],"labels":["tag"],"priority":"normal","review":{"required":false}}]}"#;

pub fn render_board_plan_prompt(goal: &str, locale: &str) -> String {
    host_t(locale, PROMPT, &[SCHEMA.into(), goal.into()])
}

pub fn parse_board_plan_output(text: &str) -> Res<Vec<BoardPlanTaskInput>> {
    let parsed = parse(extract_json_object(text)?)?;
    let Value::Object(parsed) = parsed else { bail!("board planner returned invalid JSON object") };
    let tasks = match parsed.get("tasks") {
        Some(Value::Array(tasks)) if !tasks.is_empty() => tasks,
        _ => bail!("board planner returned no tasks"),
    };
    tasks.iter().enumerate().map(|(index, task)| normalize_board_plan_task(task, index)).collect()
}

fn extract_json_object(text: &str) -> Res<&str> {
    let fenced = re!(r"```(?:json)?\s*([\s\S]*?)```", "i").exec(text);
    let candidate = trim(fenced.and_then(|caps| caps.get(1)).unwrap_or(text));
    match (candidate.find('{'), candidate.rfind('}')) {
        (Some(start), Some(end)) if end >= start => Ok(&candidate[start..=end]),
        _ => bail!("board planner returned no JSON object"),
    }
}

fn trimmed(raw: &Map<String, Value>, key: &str) -> Option<String> {
    raw.get(key).and_then(Value::as_str).map(trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

fn normalize_board_plan_task(value: &Value, index: usize) -> Res<BoardPlanTaskInput> {
    let Value::Object(raw) = value else { bail!("board planner task {} is invalid", index + 1) };
    let (Some(key), Some(title)) = (trimmed(raw, "key"), trimmed(raw, "title")) else {
        bail!("board planner task {} requires key and title", index + 1);
    };
    Ok(BoardPlanTaskInput {
        key,
        title,
        description: trimmed(raw, "description"),
        assignee: trimmed(raw, "assignee"),
        priority: raw.get("priority").and_then(Value::as_str).and_then(BoardTaskPriority::from_name),
        acceptance_criteria: string_array(raw.get("acceptanceCriteria")),
        checklist: string_array(raw.get("checklist")).into_iter().map(ChecklistInput::Text).collect(),
        labels: string_array(raw.get("labels")),
        depends_on: string_array(raw.get("dependsOn")),
        review: raw
            .get("review")
            .and_then(Value::as_object)
            .map(|review| BoardReviewInput { required: review.get("required").is_some_and(ValueExt::truthy), reviewer: trimmed(review, "reviewer") }),
        ..BoardPlanTaskInput::default()
    })
}

fn string_array(value: Option<&Value>) -> Vec<String> {
    let items = value.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    items.iter().filter_map(Value::as_str).map(trim).filter(|text| !text.is_empty()).map(str::to_owned).collect()
}
