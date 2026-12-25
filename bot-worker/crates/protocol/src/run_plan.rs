//! `src/client-protocol/run-plan.ts`
use std::borrow::Borrow;

use tb_engine_api::{PlanItem, PlanStatus};
use tb_js::json::{ValueExt, stringify};
use tb_js::string::{head16, len16, trim};
use tb_js::{Value, json, obj, schema, z};

use crate::run::{EntryKind, EntryStatus, RunEntry, RunPhase, RunSummary, native_run, run_entry_schema};

pub const MAX_RUN_PLAN_ITEMS: usize = 50;
pub const MAX_RUN_PLAN_ITEM_CHARS: usize = 320;
pub const MAX_RUN_PLAN_INPUT_CHARS: usize = 32768;

schema! {
    pub fn run_plan_item_schema() = z::object([
        ("content", z::string().min(1).max(MAX_RUN_PLAN_ITEM_CHARS as f64)),
        ("status", z::choice(["pending", "in_progress", "completed"])),
    ])
    .strict();
    fn run_plan_preview_schema() = z::object([
        ("version", z::literal(1)),
        ("runId", z::string()),
        ("revision", z::number().int().nonnegative()),
        ("seq", z::number().int().positive()),
        ("items", z::array(run_plan_item_schema()).min(1).max(MAX_RUN_PLAN_ITEMS as f64)),
        ("total", z::number().int().positive().optional()),
        ("completed", z::number().int().nonnegative().optional()),
        ("truncated", z::boolean().optional()),
    ])
    .strict()
    .super_refine(|data, context| {
        let items = data.arr_prop("items").map_or(0, Vec::len) as i64;
        let total = data.i64_prop("total");
        if total.is_some_and(|total| total < items) {
            context.add(&[], "total must be >= items.length");
        }
        if data.i64_prop("completed").is_some_and(|completed| completed > total.unwrap_or(items)) {
            context.add(&[], "completed must be <= total");
        }
    });
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedRunPlan {
    pub items: Vec<PlanItem>,
    pub total: i64,
    pub completed: i64,
    pub known_total: bool,
    pub truncated: bool,
}

fn normalize_plan_status(raw: Option<&Value>) -> PlanStatus {
    match raw.and_then(Value::as_str).map(str::to_lowercase).as_deref() {
        Some("completed" | "done") => PlanStatus::Completed,
        Some("in_progress" | "inprogress" | "running") => PlanStatus::InProgress,
        _ => PlanStatus::Pending,
    }
}

/// `record.todos ?? record.entries ?? record.plan` if that is a list.
fn extract_plan_list(record: &Value) -> Option<&Vec<Value>> {
    ["todos", "entries", "plan"].into_iter().find_map(|key| record.prop(key).filter(|list| !list.is_null()))?.as_array()
}

fn parse_plan_record(record: &Value, max_items: usize) -> ParsedRunPlan {
    let (mut items, mut parsed_total, mut parsed_completed) = (Vec::new(), 0, 0);
    for item in extract_plan_list(record).into_iter().flatten().filter(|item| item.is_object()) {
        let text = trim(item.str_prop("content").or_else(|| item.str_prop("text")).unwrap_or(""));
        if text.is_empty() {
            continue;
        }
        let status = normalize_plan_status(item.prop("status"));
        parsed_total += 1;
        parsed_completed += i64::from(status == PlanStatus::Completed);
        if items.len() < max_items {
            items.push(PlanItem { content: head16(text, MAX_RUN_PLAN_ITEM_CHARS).to_owned(), status });
        }
    }
    if items.is_empty() {
        return ParsedRunPlan::default();
    }
    let reported_total = record.i64_prop("total").filter(|total| *total >= parsed_total);
    let total = reported_total.unwrap_or(parsed_total);
    let completed =
        record.i64_prop("completed").filter(|completed| total > parsed_total && (parsed_completed..=total).contains(completed)).unwrap_or(parsed_completed);
    let more = total > items.len() as i64;
    let truncated = more || record.bool_prop("truncated") == Some(true);
    ParsedRunPlan { items, total, completed, known_total: !truncated || more, truncated }
}

pub fn parse_run_plan(raw_input: Option<&str>) -> ParsedRunPlan {
    match raw_input.and_then(|raw| json::parse(raw).ok()) {
        Some(record @ Value::Object(_)) => parse_plan_record(&record, MAX_RUN_PLAN_ITEMS),
        _ => ParsedRunPlan::default(),
    }
}

/// Serialize a plan tool input compactly so valid plans never exceed the
/// run-record input limit and break JSON parsing. When oversized, strips
/// auxiliary fields and bounds the stored items while preserving exact counts.
/// The usual limit is `MAX_RUN_PLAN_INPUT_CHARS`.
pub fn serialize_run_plan_input(value: Option<&Value>, max_chars: usize) -> String {
    let Some(value) = value else { return String::new() };
    let compact = stringify(value);
    if len16(&compact) <= max_chars || !value.is_object() {
        return compact;
    }
    let parsed = parse_plan_record(value, MAX_RUN_PLAN_ITEMS);
    if parsed.items.is_empty() {
        return compact;
    }
    let payload = |items: &[PlanItem], truncated: bool| {
        let counted = parsed.known_total || parsed.total > items.len() as i64;
        let counts = (truncated && counted).then_some((parsed.total, parsed.completed));
        stringify(&obj! {
            "todos": items,
            "total" ?: counts.map(|(total, _)| total),
            "completed" ?: counts.map(|(_, completed)| completed),
            "truncated" ?: truncated.then_some(true),
        })
    };
    let direct = payload(&parsed.items, parsed.truncated);
    if len16(&direct) <= max_chars {
        return direct;
    }
    let (mut kept, mut used) = (0, len16(&payload(&[], true)));
    for item in &parsed.items {
        used += len16(&stringify(item)) + usize::from(kept > 0);
        if used > max_chars {
            break;
        }
        kept += 1;
    }
    payload(&parsed.items[..kept], true)
}

/// Latest bounded foreground plan snapshot, kept outside strict v1 run summaries
/// so older clients continue to read nativeRun normally.
pub fn public_plan_preview<E: Borrow<RunEntry>>(entries: &[E], run: &RunSummary) -> Option<Value> {
    let mut best: Option<(i64, i64, ParsedRunPlan)> = None;
    for entry in entries.iter().map(E::borrow) {
        if entry.kind != EntryKind::Plan || entry.scope.is_some() || entry.status == EntryStatus::Error {
            continue;
        }
        if !run_entry_schema().accepts(&json!(entry)) || entry.revision > run.revision {
            continue;
        }
        let plan = parse_run_plan(entry.input.as_deref());
        // Confirmed native snapshots replace the current checklist, including an
        // empty list after the last item was removed.
        if plan.items.is_empty() && entry.name.as_deref() != Some("native-todo") {
            continue;
        }
        if best.as_ref().is_none_or(|(revision, seq, _)| (entry.revision, entry.seq) > (*revision, *seq)) {
            best = Some((entry.revision, entry.seq, plan));
        }
    }
    let (_, seq, plan) = best.filter(|(_, _, plan)| !plan.items.is_empty())?;
    let counts = (plan.truncated && plan.known_total).then_some((plan.total, plan.completed));
    Some(obj! {
        "version": 1,
        "runId": run.id,
        "revision": run.revision,
        "seq": seq,
        "items": plan.items,
        "total" ?: counts.map(|(total, _)| total),
        "completed" ?: counts.map(|(_, completed)| completed),
        "truncated" ?: plan.truncated.then_some(true),
    })
}

pub const RUN_PLAN_ACTIVITY: &str = "nativeRunPlanActivity";

schema! {
    fn run_plan_activity_schema() = z::object([
        ("messageId", z::string()),
        ("runId", z::string()),
        ("revision", z::number().int().nonnegative()),
        ("contentSeq", z::number().int().nonnegative()),
        ("contentAt", z::number().int().nonnegative()),
    ])
    .strict();
}

/// Hub-stamped original list activity for a checklist-only card revision.
/// `message` has passed `message_schema`.
pub fn run_plan_activity(message: &Value) -> Option<Value> {
    let [block] = message.arr_prop("blocks")?.as_slice() else { return None };
    let extra = block.prop("extra")?;
    if message.str_prop("authorType") != Some("bot")
        || message.str_prop("status") != Some("complete")
        || block.str_prop("type") != Some("card")
        || extra.prop("scopedRun").is_some()
    {
        return None;
    }
    let run = native_run(block).filter(|run| run.phase == RunPhase::Done)?;
    let marker = run_plan_activity_schema().ok(extra.prop(RUN_PLAN_ACTIVITY)?)?;
    let current = marker.str_prop("messageId") == message.str_prop("id")
        && marker.str_prop("runId") == Some(&run.id)
        && marker.i64_prop("revision") == Some(run.revision);
    current.then_some(marker)
}
