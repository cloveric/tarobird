//! What the adapter reads from OMP's frames and answers. Nothing here has a
//! state of its own.
use std::collections::HashMap;
use std::rc::Rc;

use indexmap::IndexMap;
use tb_engine_api::{AdapterUsage, GoalStatus, PlanItem, PlanStatus, TaskStatus, ThreadGoal};
use tb_engine_kit::image_mime::image_mime;
use tb_engine_kit::paths::HOST;
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::time::now_ms;
use tb_js::{JsError, Res, Value};

use tb_config::pi_models::encode_pi_model;
use tb_engine_pi::pi_turn_mapper::{PiSkippedImage, PiSkippedImageReason};

const MAX_INLINE_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

/// A text field that is not empty.
pub fn filled<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.str_prop(key).filter(|text| !text.is_empty())
}

/// The first of these fields that is not empty.
pub fn first_filled<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| filled(value, key))
}

/// A text field that is not blank, without the space around it.
fn trimmed<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.str_prop(key).map(trim).filter(|text| !text.is_empty())
}

/// `value[key] ?? undefined`
fn present<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.prop(key).filter(|value| !value.is_null())
}

pub fn omp_thinking_selector(state: &Value) -> &str {
    present(state, "configuredThinkingLevel").or_else(|| present(state, "thinkingLevel")).and_then(Value::as_str).unwrap_or("inherit")
}

/// `isDeepStrictEqual` for JSON: the order of keys does not count, and every
/// number is a double.
pub fn is_deep_strict_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.as_f64().map(f64::to_bits) == b.as_f64().map(f64::to_bits),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| is_deep_strict_equal(a, b)),
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(key, value)| b.get(key).is_some_and(|other| is_deep_strict_equal(value, other)))
        }
        _ => left == right,
    }
}

pub fn extract_message_text(message: &Value) -> String {
    match message.prop("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks.iter().filter(|block| block.str_prop("type") == Some("text")).filter_map(|block| block.str_prop("text")).collect(),
        _ => String::new(),
    }
}

/// Tokens and cost as OMP counts them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub input_tokens: f64,
    pub output_tokens: f64,
    pub cached_tokens: f64,
    pub cost_usd: f64,
}

impl Usage {
    pub fn add(&mut self, other: Self) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cached_tokens += other.cached_tokens;
        self.cost_usd += other.cost_usd;
    }

    pub fn adapter(self) -> AdapterUsage {
        AdapterUsage {
            input_tokens: self.input_tokens as u64,
            output_tokens: self.output_tokens as u64,
            cached_tokens: (self.cached_tokens > 0.0).then_some(self.cached_tokens as u64),
            cost_usd: (self.cost_usd > 0.0).then_some(self.cost_usd),
        }
    }
}

pub fn extract_message_usage(message: &Value) -> Option<Usage> {
    let usage = message.prop("usage").filter(|usage| usage.is_object())?;
    let number = |keys: [&str; 2]| keys.iter().find_map(|key| usage.f64_prop(key)).unwrap_or(0.0);
    let found = Usage {
        input_tokens: number(["input", "inputTokens"]),
        output_tokens: number(["output", "outputTokens"]),
        cached_tokens: number(["cacheRead", "cachedTokens"]),
        cost_usd: usage.prop("cost").and_then(|cost| cost.f64_prop("total")).or_else(|| usage.f64_prop("costUsd")).unwrap_or(0.0),
    };
    (found != Usage::default()).then_some(found)
}

fn is_dropped_goal_status(raw: &str) -> bool {
    matches!(raw, "dropped" | "cancelled" | "canceled")
}

/// `None` for a goal that is gone.
pub fn map_omp_goal_status(raw: Option<&str>) -> Option<GoalStatus> {
    let raw = raw.unwrap_or_default();
    if is_dropped_goal_status(raw) {
        return None;
    }
    Some(match raw {
        "active" | "running" | "" => GoalStatus::Active,
        "blocked" => GoalStatus::Blocked,
        "usageLimited" | "usage_limited" | "usage-limited" => GoalStatus::UsageLimited,
        "budgetLimited" | "budget_limited" | "budget-limited" => GoalStatus::BudgetLimited,
        "complete" | "completed" | "done" => GoalStatus::Complete,
        _ => GoalStatus::Paused,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UnwrappedGoal<'a> {
    /// `OmpGoalRecord`
    pub record: Option<&'a Value>,
    /// `OmpGoalModeState`
    pub state: Option<&'a Value>,
    pub enabled: Option<bool>,
    pub reason: Option<&'a str>,
}

/// OMP sends the goal itself or the state of its goal mode around it.
pub fn unwrap_omp_goal<'a>(raw_goal: Option<&'a Value>, raw_state: Option<&'a Value>) -> UnwrappedGoal<'a> {
    let raw_state = raw_state.filter(|state| !state.is_null());
    let mut found = UnwrappedGoal {
        record: None,
        state: raw_state,
        enabled: raw_state.and_then(|state| state.bool_prop("enabled")),
        reason: raw_state.and_then(|state| state.str_prop("reason")),
    };
    if let Some(goal) = raw_goal.filter(|goal| goal.is_object()) {
        if goal.prop("goal").is_some() && goal.prop("objective").is_none() {
            found.state = found.state.or(Some(goal));
            found.enabled = goal.bool_prop("enabled").or(found.enabled);
            found.reason = goal.str_prop("reason").or(found.reason);
            found.record = present(goal, "goal");
        } else if goal.str_prop("objective").is_some() {
            found.record = Some(goal);
        }
    }
    if found.record.is_none() {
        found.record = raw_state.and_then(|state| state.prop("goal")).filter(|goal| goal.str_prop("objective").is_some());
    }
    found.reason = found.reason.filter(|reason| !reason.is_empty());
    found
}

pub fn to_codex_thread_goal(thread_id: &str, raw_goal: Option<&Value>, raw_state: Option<&Value>) -> Option<ThreadGoal> {
    let UnwrappedGoal { record, state, .. } = unwrap_omp_goal(raw_goal, raw_state);
    let record = record?;
    let objective = record.str_prop("objective").filter(|objective| !trim(objective).is_empty())?;
    let raw_status = state.and_then(|state| present(state, "status")).or_else(|| present(record, "status"));
    let status = map_omp_goal_status(raw_status.and_then(Value::as_str))?;
    let own = |names: [&str; 2]| names.iter().find_map(|name| present(record, name)).and_then(Value::as_f64);
    let live = |name: &str| state.and_then(|state| state.f64_prop(name));
    let now = now_ms() as f64;
    Some(ThreadGoal {
        thread_id: thread_id.to_owned(),
        objective: objective.to_owned(),
        status,
        token_budget: own(["tokenBudget", "token_budget"]).map(|budget| budget as u64),
        tokens_used: live("tokensUsed").or_else(|| own(["tokensUsed", "tokens_used"])).unwrap_or(0.0) as u64,
        usage_scope: None,
        time_used_seconds: live("timeUsedSeconds").or_else(|| own(["timeUsedSeconds", "time_used_seconds"])).unwrap_or(0.0),
        created_at: own(["createdAt", "created_at"]).unwrap_or(now),
        updated_at: own(["updatedAt", "updated_at"]).unwrap_or(now),
    })
}

/// The provider and the id of the state's model.
pub fn omp_state_model(state: &Value) -> Option<(&str, &str)> {
    let model = state.prop("model")?;
    filled(model, "provider").zip(filled(model, "id"))
}

pub fn omp_speed_model(state: &Value) -> Option<String> {
    omp_state_model(state).map(|(provider, id)| encode_pi_model(provider, id))
}

pub fn omp_model_service_tiers(state: &Value) -> Option<Vec<String>> {
    let tiers = state.prop("model")?.arr_prop("serviceTiers")?;
    Some(tiers.iter().filter_map(Value::as_str).map(|tier| trim(tier).to_lowercase()).filter(|tier| !tier.is_empty()).collect())
}

pub fn omp_fast_mode_supported(state: &Value) -> Option<bool> {
    state.bool_prop("fastModeSupported")
}

pub fn is_omp_state_busy(state: &Value) -> bool {
    let truthy = |key: &str| state.prop(key).is_some_and(ValueExt::truthy);
    let queued = present(state, "queuedMessageCount").or_else(|| present(state, "pendingMessageCount"));
    truthy("isStreaming")
        || truthy("isCompacting")
        || queued.and_then(Value::as_f64).is_some_and(|count| count > 0.0)
        || state.bool_prop("hasPendingAsyncWork") == Some(true)
        || state.bool_prop("isSettled") == Some(false)
}

/// The answer to `get_entries`. An answer without one fails here, where the
/// original fails when it looks at it.
#[derive(Clone, Debug)]
pub struct Entries(Rc<Value>);

impl Entries {
    pub fn read(answer: Rc<Value>) -> Res<Self> {
        if answer.is_null() {
            return Err(JsError::type_error("Cannot read properties of undefined (reading 'leafId')"));
        }
        Ok(Self(answer))
    }

    pub fn list(&self) -> &[Value] {
        self.0.arr_prop("entries").map_or(&[], Vec::as_slice)
    }

    pub fn has_list(&self) -> bool {
        self.0.arr_prop("entries").is_some()
    }

    pub fn leaf_id(&self) -> Option<&str> {
        self.0.str_prop("leafId")
    }

    /// `leafId === null`: the session has no history.
    pub fn is_empty_history(&self) -> bool {
        matches!(self.0.prop("leafId"), Some(Value::Null))
    }

    fn entry(&self, index: usize) -> BranchEntry {
        BranchEntry { id: entry_id(&self.list()[index]).to_owned(), source: Some((self.0.clone(), index)) }
    }

    /// The entries from the root to the active leaf.
    pub fn active_branch(&self) -> Vec<BranchEntry> {
        let entries = self.list();
        let ids = entries.iter().map(|entry| (entry_id(entry), entry.str_prop("parentId")));
        active_entry_branch(entries.len(), ids, self.leaf_id()).into_iter().map(|index| self.entry(index)).collect()
    }
}

pub fn entry_id(entry: &Value) -> &str {
    entry.str_prop("id").unwrap_or_default()
}

/// One entry of the active branch. Its content stays in the answer it came
/// with; of entries before the turn only the id is known.
#[derive(Clone, Debug)]
pub struct BranchEntry {
    pub id: String,
    source: Option<(Rc<Value>, usize)>,
}

impl BranchEntry {
    fn value(&self) -> Option<&Value> {
        let (answer, index) = self.source.as_ref()?;
        answer.arr_prop("entries")?.get(*index)
    }

    pub fn message(&self) -> Option<&Value> {
        self.value()?.prop("message")
    }

    pub fn parent_id(&self) -> Option<&str> {
        self.value()?.str_prop("parentId")
    }

    pub fn is_user_message(&self) -> bool {
        self.value().is_some_and(|entry| {
            entry.str_prop("type") == Some("message") && entry.prop("message").and_then(|message| message.str_prop("role")) == Some("user")
        })
    }
}

/// The positions of the entries from the root to the leaf; empty when the
/// entries do not form such a path.
fn active_entry_branch<'a>(count: usize, entries: impl Iterator<Item = (&'a str, Option<&'a str>)>, leaf_id: Option<&'a str>) -> Vec<usize> {
    let Some(leaf_id) = leaf_id.filter(|leaf| !leaf.is_empty() && count > 0) else { return Vec::new() };
    let mut by_id = HashMap::with_capacity(count);
    for (index, (id, parent)) in entries.enumerate() {
        if by_id.insert(id, (index, parent)).is_some() {
            return Vec::new();
        }
    }
    let mut path = Vec::new();
    let mut current = Some(leaf_id);
    while let Some(id) = current.filter(|id| !id.is_empty()) {
        // Taking an entry out also notices a loop.
        let Some((index, parent)) = by_id.remove(id) else { return Vec::new() };
        path.push(index);
        current = parent;
    }
    path.reverse();
    path
}

/// Ids and parents of the entries before the turn, without their content.
#[derive(Debug, Default)]
pub struct PriorEntries {
    parents: IndexMap<String, Option<String>>,
    count: usize,
    last: Option<String>,
}

impl PriorEntries {
    pub fn read(entries: &[Value]) -> Self {
        let parent = |entry: &Value| entry.str_prop("parentId").map(str::to_owned);
        Self {
            parents: entries.iter().map(|entry| (entry_id(entry).to_owned(), parent(entry))).collect(),
            count: entries.len(),
            last: entries.last().map(|entry| entry_id(entry).to_owned()),
        }
    }

    pub fn contains(&self, id: &str) -> bool {
        self.parents.contains_key(id)
    }

    /// The id of the last append, even when the active leaf is elsewhere.
    pub fn cursor(&self) -> Option<&str> {
        self.last.as_deref().filter(|id| !id.is_empty())
    }

    /// The active branch of these entries and the ones appended since.
    pub fn branch_with(&self, tail: &Entries) -> Vec<BranchEntry> {
        let (known, added) = (self.parents.len(), tail.list());
        if known != self.count {
            return Vec::new();
        }
        let before = self.parents.iter().map(|(id, parent)| (id.as_str(), parent.as_deref()));
        let after = added.iter().map(|entry| (entry_id(entry), entry.str_prop("parentId")));
        let path = active_entry_branch(known + added.len(), before.chain(after), tail.leaf_id());
        let entry = |index: usize| match self.parents.get_index(index) {
            Some((id, _)) => BranchEntry { id: id.clone(), source: None },
            None => tail.entry(index - known),
        };
        path.into_iter().map(entry).collect()
    }
}

pub fn resolve_after_turn_leaf_id(branch: &[BranchEntry], user_anchor_index: usize) -> &str {
    let next = branch.iter().skip(user_anchor_index + 1).position(BranchEntry::is_user_message);
    let end = next.map_or(branch.len() - 1, |offset| user_anchor_index + offset);
    &branch[end].id
}

#[derive(Debug, Default)]
pub struct PreparedAttachments {
    /// `PiImageContent[]`
    pub images: Vec<Value>,
    pub extra_files: Vec<String>,
    pub skipped_images: Vec<PiSkippedImage>,
}

pub async fn prepare_attachments(files: &[String], model_accepts_images: bool) -> PreparedAttachments {
    let mut prepared = PreparedAttachments::default();
    for file in files {
        if let Some(mime) = image_mime(&HOST.extname(file).to_lowercase()) {
            let reason = if model_accepts_images {
                match read_image(file).await {
                    Ok(data) => {
                        prepared.images.push(tb_js::obj! { "type": "image", "data": data, "mimeType": mime });
                        continue;
                    }
                    Err(reason) => reason,
                }
            } else {
                PiSkippedImageReason::ModelHasNoVision
            };
            prepared.skipped_images.push(PiSkippedImage { file: file.clone(), reason });
        }
        prepared.extra_files.push(file.clone());
    }
    prepared
}

async fn read_image(file: &str) -> Result<String, PiSkippedImageReason> {
    use PiSkippedImageReason::{TooLarge, Unreadable};
    let info = tb_js::fs::stat(file).await.map_err(|_| Unreadable)?;
    if !info.is_file {
        return Err(Unreadable);
    }
    if info.size > MAX_INLINE_IMAGE_BYTES {
        return Err(TooLarge);
    }
    tb_js::fs::read(file).await.map(tb_js::hash::base64).map_err(|_| Unreadable)
}

#[derive(Debug, Default, PartialEq)]
pub struct AskSelection {
    pub selected_options: Vec<String>,
    pub custom_input: Option<String>,
}

#[derive(Debug, Default, PartialEq)]
pub struct AskResponse<'a> {
    pub answers: HashMap<&'a str, &'a str>,
    pub object_selections: HashMap<&'a str, AskSelection>,
}

impl AskResponse<'_> {
    pub fn answer(&self, question: &str) -> Option<&str> {
        self.answers.get(question).copied()
    }
}

pub fn extract_ask_response_selections(updated_input: Option<&Value>) -> AskResponse<'_> {
    let mut found = AskResponse::default();
    let Some(record) = updated_input else { return found };
    for (question, answer) in record.obj_prop("answers").into_iter().flatten() {
        if let Some(answer) = answer.as_str() {
            found.answers.insert(question, answer);
        }
    }
    for (question, selection) in record.obj_prop("selections").into_iter().flatten() {
        if !(selection.is_object() || selection.is_array()) {
            continue;
        }
        let selected = selection.arr_prop("selectedOptions").into_iter().flatten().filter_map(Value::as_str);
        found.object_selections.insert(
            question,
            AskSelection { selected_options: selected.map(str::to_owned).collect(), custom_input: trimmed(selection, "customInput").map(str::to_owned) },
        );
    }
    found
}

pub fn map_subagent_status(raw: Option<&str>) -> TaskStatus {
    match raw {
        Some("completed") => TaskStatus::Done,
        Some("failed") => TaskStatus::Error,
        Some("aborted") => TaskStatus::Stopped,
        _ => TaskStatus::Running,
    }
}

pub fn format_subagent_progress(payload: &Value) -> Option<String> {
    if let Some(progress) = payload.prop("progress") {
        if let Some(text) = progress.as_str().map(trim).filter(|text| !text.is_empty()) {
            return Some(text.to_owned());
        }
        if let Some(text) = trimmed(progress, "text").or_else(|| trimmed(progress, "lastIntent")) {
            return Some(text.to_owned());
        }
        if let Some(tool) = trimmed(progress, "currentTool") {
            return Some(format!("Running {tool}"));
        }
        if let Some(status) = trimmed(progress, "status") {
            return Some(status.to_owned());
        }
    }
    trimmed(payload, "task").map(str::to_owned)
}

/// Whether `/compact` failed only because there was nothing to do.
pub fn is_omp_compaction_noop(message: &str) -> bool {
    matches!(message, "Nothing to compact (session too small)" | "Nothing to compact (session too small or already rolled over)" | "Already compacted")
}

/// The checklist a finished `todo` call left behind.
pub fn confirmed_omp_todo(result: Option<&Value>) -> Option<Vec<PlanItem>> {
    let result = result?;
    if result.bool_prop("isError") == Some(true) {
        return None;
    }
    let details = result.prop("details")?;
    let phases = details.arr_prop("phases")?;
    if !matches!(details.str_prop("storage"), Some("session" | "memory")) {
        return None;
    }
    let mut items = Vec::new();
    for phase in phases {
        phase.str_prop("name")?;
        for task in phase.arr_prop("tasks")? {
            let content = task.str_prop("content").filter(|content| !trim(content).is_empty())?;
            // Dropped tasks are no longer part of the actionable checklist. Keep
            // their native outcome in the actual tool result, never as completed.
            let status = match task.str_prop("status")? {
                "abandoned" => continue,
                "pending" => PlanStatus::Pending,
                "in_progress" => PlanStatus::InProgress,
                "completed" => PlanStatus::Completed,
                _ => return None,
            };
            items.push(PlanItem { content: content.to_owned(), status });
        }
    }
    Some(items)
}
