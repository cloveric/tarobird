//! `src/state/board-store.ts`, the operations the worker calls.
//!
//! Every write is one step of the store's queue and one transaction on a
//! blocking thread; the closures below run there. Audit lines follow the
//! commit, before the call returns.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rusqlite::params;
use tb_js::json::{Map, Value, ValueExt, number_text, parse, safe_integer, stringify};
use tb_js::promise::{Chain, Promise};
use tb_js::string::{head16, len16, trim};
use tb_js::{JsError, Res, bail, hash, number, obj, path, re, time, z};
use tb_state::audit_log::{AuditEvent, append_audit_event};
use tb_state::secret_redaction::redact_secrets;

use crate::board_store_schema::{board_store_state_schema, board_task_actor_schema};
use crate::sqlite::{Database, Row};
use crate::sqlite_kanban_repository::{SqliteKanbanRepository, id_number, read_state, write_state};

pub use crate::board_store_schema::{
    BoardArtifact, BoardChecklistItem, BoardEvent, BoardRecord, BoardReviewGate, BoardSettings, BoardStoreState, BoardTaskActor, BoardTaskExecution,
    BoardTaskPriority, BoardTaskRecord, BoardTaskRun, BoardTaskRunStatus, BoardTaskStatus, BoardTaskWorkspace, BoardTaskWorkspaceMode, BoardWipLimits,
};

const MAX_BOARD_SUMMARY_CHARS: usize = 4000;
const MAX_BOARD_PLAN_TASKS: usize = 50;
const DEFAULT_WIP_LIMITS: BoardWipLimits = BoardWipLimits { global: 3.0, per_assignee: 1.0, per_conversation: 1.0 };

const DEFAULT_BOARD_SETTINGS: BoardSettings = BoardSettings {
    limits: DEFAULT_WIP_LIMITS,
    lease_duration_ms: 300_000.0,
    default_timeout_ms: 1_800_000.0,
    default_max_retries: 2.0,
    retry_base_delay_ms: 30_000.0,
    circuit_breaker_threshold: 3.0,
    circuit_breaker_cooldown_ms: 300_000.0,
    consecutive_infrastructure_failures: 0.0,
    circuit_open_until: None,
    automatic_review: false,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoardReviewInput {
    pub required: bool,
    pub reviewer: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoardArtifactInput {
    pub kind: String,
    pub value: String,
}

/// A new step, or an existing one that keeps its state.
#[derive(Clone, Debug, PartialEq)]
pub enum ChecklistInput {
    Text(String),
    Item(BoardChecklistItem),
}

#[derive(Clone, Debug)]
pub struct BoardTaskInput {
    pub title: String,
    pub created_by: BoardTaskActor,
    pub board_slug: Option<String>,
    /// `triage`, `todo` or `scheduled`.
    pub status: Option<BoardTaskStatus>,
    pub parent_task_id: Option<String>,
    pub description: Option<String>,
    pub acceptance_criteria: Vec<String>,
    pub priority: Option<BoardTaskPriority>,
    pub labels: Vec<String>,
    pub checklist: Vec<String>,
    pub artifacts: Vec<BoardArtifactInput>,
    pub assignee: Option<String>,
    pub review: Option<BoardReviewInput>,
    pub scheduled_at: Option<String>,
    pub timezone: Option<String>,
    pub execution: BoardTaskExecution,
}

impl BoardTaskInput {
    pub fn new(title: impl Into<String>, created_by: BoardTaskActor) -> Self {
        Self {
            title: title.into(),
            created_by,
            board_slug: None,
            status: None,
            parent_task_id: None,
            description: None,
            acceptance_criteria: Vec::new(),
            priority: None,
            labels: Vec::new(),
            checklist: Vec::new(),
            artifacts: Vec::new(),
            assignee: None,
            review: None,
            scheduled_at: None,
            timezone: None,
            execution: BoardTaskExecution::default(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoardPlanTaskInput {
    pub key: String,
    pub title: String,
    pub board_slug: Option<String>,
    /// `triage`, `todo` or `scheduled`.
    pub status: Option<BoardTaskStatus>,
    pub parent_task_id: Option<String>,
    pub description: Option<String>,
    pub acceptance_criteria: Vec<String>,
    pub priority: Option<BoardTaskPriority>,
    pub labels: Vec<String>,
    pub checklist: Vec<ChecklistInput>,
    pub artifacts: Vec<BoardArtifactInput>,
    pub assignee: Option<String>,
    /// Keys of other tasks of the plan.
    pub depends_on: Vec<String>,
    pub review: Option<BoardReviewInput>,
    pub scheduled_at: Option<String>,
    pub timezone: Option<String>,
    pub execution: BoardTaskExecution,
}

#[derive(Clone, Debug)]
pub struct BoardPlanInput {
    pub created_by: BoardTaskActor,
    pub tasks: Vec<BoardPlanTaskInput>,
}

/// `BoardTaskEditUpdate`; `BoardTaskCardUpdate` is the same without `title`
/// and `review`. `None` leaves a field alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoardTaskEditUpdate {
    pub title: Option<String>,
    pub description: Option<String>,
    pub acceptance_criteria: Option<Vec<String>>,
    pub priority: Option<BoardTaskPriority>,
    pub labels: Option<Vec<String>>,
    pub checklist: Option<Vec<ChecklistInput>>,
    pub artifacts: Option<Vec<BoardArtifactInput>>,
    pub review: Option<BoardReviewInput>,
}

pub type BoardTaskCardUpdate = BoardTaskEditUpdate;

impl BoardTaskEditUpdate {
    /// `Object.keys(update).sort()`
    fn fields(&self) -> Vec<&'static str> {
        [
            ("acceptanceCriteria", self.acceptance_criteria.is_some()),
            ("artifacts", self.artifacts.is_some()),
            ("checklist", self.checklist.is_some()),
            ("description", self.description.is_some()),
            ("labels", self.labels.is_some()),
            ("priority", self.priority.is_some()),
            ("review", self.review.is_some()),
            ("title", self.title.is_some()),
        ]
        .into_iter()
        .filter_map(|(name, given)| given.then_some(name))
        .collect()
    }
}

/// `Partial<BoardWipLimits>`; `None` keeps the stored limit.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BoardWipLimitsPatch {
    pub global: Option<f64>,
    pub per_assignee: Option<f64>,
    pub per_conversation: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct BoardMutationOptions {
    pub actor: Option<BoardTaskActor>,
    pub expected_revision: Option<i64>,
    pub idempotency_key: Option<String>,
    /// Milliseconds; the current time if absent.
    pub now: Option<i64>,
}

impl BoardMutationOptions {
    fn timestamp(&self) -> String {
        time::iso(self.now.unwrap_or_else(time::now_ms))
    }
}

#[derive(Clone, Debug, Default)]
pub struct RecoverStaleRunsInput {
    pub older_than_ms: f64,
    /// Milliseconds; the current time if absent.
    pub now: Option<i64>,
    pub reason: Option<String>,
    pub actor: Option<BoardTaskActor>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoardCompletionResult {
    pub task: BoardTaskRecord,
    pub promoted_task_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoardReadyResult {
    pub task: BoardTaskRecord,
    pub unmet_dependencies: Vec<String>,
}

pub fn normalize_board_task_id(id: &str) -> Option<String> {
    normalize_id(id, 'B')
}

/// `/^B\d+$/i` on the trimmed, upper-cased text.
fn normalize_id(id: &str, prefix: char) -> Option<String> {
    let normalized = trim(id).to_uppercase();
    let digits = normalized.strip_prefix(prefix)?;
    (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())).then_some(normalized)
}

fn normalize_iso_date(value: &str, label: &str) -> Res<String> {
    match time::parse(value) {
        Some(ms) => Ok(time::iso(ms)),
        None => bail!("{label} must be a valid date-time"),
    }
}

pub(crate) fn default_state() -> BoardStoreState {
    BoardStoreState { next_task_id: 1.0, next_run_id: 1.0, limits: DEFAULT_WIP_LIMITS, tasks: Vec::new() }
}

fn unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values.into_iter().filter(|value| seen.insert(value.clone())).collect()
}

fn normalize_string_list(values: &[String]) -> Vec<String> {
    unique(values.iter().map(|value| redact_secrets(trim(value))).filter(|value| !value.is_empty()))
}

/// `value?.trim() ? redactSecrets(value.trim()) : undefined`
fn redacted_text(value: Option<&str>) -> Option<String> {
    value.map(trim).filter(|value| !value.is_empty()).map(redact_secrets)
}

fn trimmed(value: Option<&str>) -> Option<String> {
    value.map(trim).filter(|value| !value.is_empty()).map(str::to_owned)
}

fn normalize_artifacts(values: &[BoardArtifactInput], timestamp: &str) -> Vec<BoardArtifact> {
    values
        .iter()
        .map(|artifact| BoardArtifact {
            kind: trim(&artifact.kind).to_owned(),
            value: redact_secrets(trim(&artifact.value)),
            created_at: Some(timestamp.to_owned()),
            extra: Map::new(),
        })
        .filter(|artifact| !artifact.kind.is_empty() && !artifact.value.is_empty())
        .collect()
}

fn normalize_checklist(values: Vec<ChecklistInput>, timestamp: &str) -> Vec<BoardChecklistItem> {
    let numbered = values.into_iter().enumerate();
    let items = numbered.map(|(index, value)| match value {
        ChecklistInput::Text(text) => BoardChecklistItem {
            id: format!("C{}", index + 1),
            text: redact_secrets(trim(&text)),
            done: false,
            created_at: timestamp.to_owned(),
            completed_at: None,
            extra: Map::new(),
        },
        ChecklistInput::Item(item) => {
            BoardChecklistItem { id: normalize_id(&item.id, 'C').unwrap_or_else(|| format!("C{}", index + 1)), text: redact_secrets(trim(&item.text)), ..item }
        }
    });
    items.filter(|item| !item.text.is_empty()).collect()
}

fn as_items(items: &[BoardChecklistItem]) -> Vec<ChecklistInput> {
    items.iter().cloned().map(ChecklistInput::Item).collect()
}

fn normalize_positive_limit(value: Option<f64>, fallback: f64) -> f64 {
    value.filter(|value| value.is_finite() && *value > 0.0).map_or(fallback, f64::trunc)
}

fn normalize_non_negative_integer(value: Option<f64>, fallback: f64) -> f64 {
    value.filter(|value| value.is_finite() && *value >= 0.0).map_or(fallback, f64::trunc)
}

fn normalize_limits(limit: impl Fn(&str) -> Option<f64>) -> BoardWipLimits {
    BoardWipLimits {
        global: normalize_positive_limit(limit("global"), DEFAULT_WIP_LIMITS.global),
        per_assignee: normalize_positive_limit(limit("perAssignee"), DEFAULT_WIP_LIMITS.per_assignee),
        per_conversation: normalize_positive_limit(limit("perConversation"), DEFAULT_WIP_LIMITS.per_conversation),
    }
}

fn normalize_board_slug(value: &str) -> Res<String> {
    let slug = trim(value).to_lowercase();
    if !re!("^[a-z0-9](?:[a-z0-9-]{0,46}[a-z0-9])?$").test(&slug) {
        bail!("board slug must be 1-48 lowercase letters, numbers, or hyphens");
    }
    Ok(slug)
}

fn parse_json_object(value: &str, label: &str) -> Res<Map<String, Value>> {
    match parse(value) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => bail!("invalid {label}: expected object"),
        Err(error) => bail!("invalid {label}: {}", error.message()),
    }
}

fn redact_structured_strings(value: &Value) -> Value {
    match value {
        Value::String(text) => redact_secrets(text).into(),
        Value::Array(items) => items.iter().map(redact_structured_strings).collect(),
        Value::Object(map) => Value::Object(map.iter().map(|(key, nested)| (key.clone(), redact_structured_strings(nested))).collect()),
        other => other.clone(),
    }
}

fn normalize_board_settings(value: &Map<String, Value>) -> Res<BoardSettings> {
    let nested = value.get("limits").and_then(Value::as_object);
    let field = |key: &str| value.get(key).and_then(Value::as_f64);
    let default = &DEFAULT_BOARD_SETTINGS;
    Ok(BoardSettings {
        limits: normalize_limits(|key| field(key).or_else(|| nested?.get(key)?.as_f64())),
        lease_duration_ms: normalize_non_negative_integer(field("leaseDurationMs"), default.lease_duration_ms),
        default_timeout_ms: normalize_non_negative_integer(field("defaultTimeoutMs"), default.default_timeout_ms),
        default_max_retries: normalize_non_negative_integer(field("defaultMaxRetries"), default.default_max_retries),
        retry_base_delay_ms: normalize_non_negative_integer(field("retryBaseDelayMs"), default.retry_base_delay_ms),
        circuit_breaker_threshold: normalize_positive_limit(field("circuitBreakerThreshold"), default.circuit_breaker_threshold),
        circuit_breaker_cooldown_ms: normalize_non_negative_integer(field("circuitBreakerCooldownMs"), default.circuit_breaker_cooldown_ms),
        consecutive_infrastructure_failures: normalize_non_negative_integer(
            field("consecutiveInfrastructureFailures"),
            default.consecutive_infrastructure_failures,
        ),
        circuit_open_until: match value.get("circuitOpenUntil").and_then(Value::as_str).filter(|text| !trim(text).is_empty()) {
            Some(text) => Some(normalize_iso_date(text, "board circuit deadline")?),
            None => None,
        },
        automatic_review: value.get("automaticReview") == Some(&Value::Bool(true)),
    })
}

fn serialize_board_settings(settings: &BoardSettings, revision: i64) -> String {
    let limits = settings.limits.to_value();
    let flat = limits.as_object().cloned().unwrap_or_default();
    stringify(&obj! {
        "limits": limits,
        "leaseDurationMs": number::to_value(settings.lease_duration_ms),
        "defaultTimeoutMs": number::to_value(settings.default_timeout_ms),
        "defaultMaxRetries": number::to_value(settings.default_max_retries),
        "retryBaseDelayMs": number::to_value(settings.retry_base_delay_ms),
        "circuitBreakerThreshold": number::to_value(settings.circuit_breaker_threshold),
        "circuitBreakerCooldownMs": number::to_value(settings.circuit_breaker_cooldown_ms),
        "consecutiveInfrastructureFailures": number::to_value(settings.consecutive_infrastructure_failures),
        "circuitOpenUntil" ?: settings.circuit_open_until.as_deref(),
        "automaticReview": settings.automatic_review,
        ..flat,
        "revision": revision,
    })
}

fn board_from_row(row: &Row) -> Res<BoardRecord> {
    let raw = parse_json_object(row.text("settings_json"), &format!("settings for board {}", row.text("slug")))?;
    Ok(BoardRecord {
        id: row.int("id"),
        slug: row.string("slug"),
        revision: raw.get("revision").and_then(safe_integer).filter(|revision| *revision > 0).unwrap_or(1),
        settings: normalize_board_settings(&raw)?,
    })
}

fn require_actor(value: &Value, label: &str) -> Res<BoardTaskActor> {
    match board_task_actor_schema().safe_parse(Some(value)) {
        Ok(actor) => match redact_structured_strings(&actor.unwrap_or_default()) {
            Value::Object(map) => Ok(BoardTaskActor(map)),
            _ => bail!("invalid {label}: expected object"),
        },
        Err(issues) => bail!("invalid {label}: {}", z::zod_error(&issues).message()),
    }
}

fn parse_actor(value: &str, label: &str) -> Res<BoardTaskActor> {
    let parsed = parse(value).map_err(|error| JsError::new(format!("invalid {label}: {}", error.message())))?;
    require_actor(&parsed, label)
}

fn require_expected_revision(actual: i64, expected: Option<i64>, label: &str) -> Res {
    match expected {
        Some(expected) if expected != actual => bail!("{label} stale revision: expected {expected}, current {actual}"),
        _ => Ok(()),
    }
}

fn normalize_idempotency_key(value: Option<&str>) -> Res<Option<String>> {
    let Some(normalized) = value.map(trim).filter(|key| !key.is_empty()) else { return Ok(None) };
    if len16(normalized) > 200 {
        bail!("board idempotency key must be at most 200 characters");
    }
    Ok(Some(format!("sha256:{}", hash::sha256_hex(normalized))))
}

fn event_from_row(row: &Row) -> Res<BoardEvent> {
    let sequence = row.int("sequence");
    if let Some(actor) = row.filled("actor_json") {
        parse_actor(actor, &format!("event {sequence} actor"))?;
    }
    let payload = parse_json_object(row.text("payload_json"), &format!("event {sequence} payload"))?;
    Ok(BoardEvent {
        board_slug: row.string("board_slug"),
        task_id: row.filled("task_id").map(str::to_owned),
        run_id: row.filled("run_id").map(str::to_owned),
        event_type: row.string("event_type"),
        payload: match redact_structured_strings(&Value::Object(payload)) {
            Value::Object(map) => map,
            _ => Map::new(),
        },
    })
}

/// The strings of an array in an event's payload.
fn payload_ids(event: &BoardEvent, key: &str) -> Vec<String> {
    let ids = event.payload.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    ids.iter().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn normalize_board_summary(summary: Option<&str>) -> Option<String> {
    let trimmed = redact_secrets(trim(summary?));
    if trimmed.is_empty() {
        return None;
    }
    if len16(&trimmed) <= MAX_BOARD_SUMMARY_CHARS {
        return Some(trimmed);
    }
    Some(format!("{}...", head16(&trimmed, MAX_BOARD_SUMMARY_CHARS - 3)))
}

fn redact_in_place(value: &mut Option<String>) {
    if let Some(text) = value {
        *text = redact_secrets(text);
    }
}

fn normalize_task(mut task: BoardTaskRecord) -> BoardTaskRecord {
    if let Some(id) = normalize_board_task_id(&task.id) {
        task.id = id;
    }
    task.board_slug = trim(&task.board_slug).to_lowercase();
    if task.board_slug.is_empty() {
        task.board_slug = "main".to_owned();
    }
    if let Some(parent) = task.parent_task_id.as_deref().and_then(normalize_board_task_id) {
        task.parent_task_id = Some(parent);
    }
    task.title = redact_secrets(trim(&task.title));
    if let Some(description) = &mut task.description {
        *description = redact_secrets(trim(description));
    }
    task.acceptance_criteria = normalize_string_list(&task.acceptance_criteria);
    task.labels = normalize_string_list(&task.labels);
    task.checklist = normalize_checklist(task.checklist.into_iter().map(ChecklistInput::Item).collect(), &task.created_at);
    for artifact in &mut task.artifacts {
        artifact.value = redact_secrets(trim(&artifact.value));
    }
    task.review.reviewer = task.review.reviewer.filter(|reviewer| !reviewer.is_empty());
    task.dependencies = unique(task.dependencies.into_iter().map(|id| normalize_board_task_id(&id).unwrap_or(id)));
    for run in &mut task.runs {
        redact_in_place(&mut run.heartbeat_note);
        redact_in_place(&mut run.summary);
        redact_in_place(&mut run.error);
        redact_in_place(&mut run.log_text);
    }
    redact_in_place(&mut task.summary);
    redact_in_place(&mut task.blocked_reason);
    task.execution = normalize_execution(&task.execution);
    if task.revision <= 0 {
        task.revision = 1;
    }
    let retries = task.retry_count().max(0);
    task.extra.insert("retryCount".to_owned(), retries.into());
    task.workspace = task.workspace.map(|workspace| BoardTaskWorkspace {
        mode: workspace.mode,
        path: trimmed(workspace.path.as_deref()),
        branch: trimmed(workspace.branch.as_deref()),
    });
    task
}

fn normalize_execution(execution: &BoardTaskExecution) -> BoardTaskExecution {
    BoardTaskExecution {
        engine: trimmed(execution.engine.as_deref()),
        model: trimmed(execution.model.as_deref()),
        effort: trimmed(execution.effort.as_deref()),
        timeout_ms: execution.timeout_ms.filter(|timeout| *timeout >= 0),
        max_retries: execution.max_retries.filter(|retries| *retries >= 0),
    }
}

/// `normalizeWorkspace(workspace, { requireAbsolutePath: true })`
fn normalize_new_workspace(workspace: &BoardTaskWorkspace) -> Res<BoardTaskWorkspace> {
    let folder = trimmed(workspace.path.as_deref());
    if folder.as_deref().is_some_and(|folder| !path::is_absolute(folder)) {
        bail!("board workspace path must be absolute");
    }
    Ok(BoardTaskWorkspace { mode: workspace.mode, path: folder, branch: trimmed(workspace.branch.as_deref()) })
}

pub fn parse_board_store_state(value: &Value) -> Res<BoardStoreState> {
    let mut data = match board_store_state_schema().safe_parse(Some(value)) {
        Ok(data) => data.unwrap_or_default(),
        Err(issues) => bail!("invalid board store state: {}", z::zod_error(&issues).message()),
    };
    let tasks = match data.get_mut("tasks").map(Value::take) {
        Some(Value::Array(tasks)) => tasks,
        _ => Vec::new(),
    };
    let tasks: Vec<BoardTaskRecord> =
        tasks.into_iter().map(|task| normalize_task(BoardTaskRecord::from_value(task))).filter(|task| !task.title.is_empty()).collect();
    let max_task_number = tasks.iter().map(|task| id_number(&task.id, 'B')).fold(0.0, f64::max);
    let max_run_number = tasks.iter().flat_map(|task| &task.runs).map(|run| id_number(&run.id, 'R')).fold(0.0, f64::max);
    Ok(BoardStoreState {
        next_task_id: data.f64_prop("nextTaskId").unwrap_or(1.0).max(max_task_number + 1.0),
        next_run_id: data.f64_prop("nextRunId").unwrap_or(1.0).max(max_run_number + 1.0),
        limits: normalize_limits(|key| data.prop("limits")?.f64_prop(key)),
        tasks,
    })
}

fn clone_task(task: &BoardTaskRecord) -> BoardTaskRecord {
    normalize_task(task.clone())
}

fn is_done(tasks: &[BoardTaskRecord], id: &str) -> bool {
    tasks.iter().find(|candidate| candidate.id == id).is_some_and(|task| task.status == BoardTaskStatus::Done)
}

fn unmet_dependencies(tasks: &[BoardTaskRecord], task: &BoardTaskRecord) -> Vec<String> {
    task.dependencies.iter().filter(|dependency| !is_done(tasks, dependency)).cloned().collect()
}

fn is_schedule_due(task: &BoardTaskRecord, now: &str) -> bool {
    match task.next_retry_at().or(task.scheduled_at.as_deref()) {
        None | Some("") => true,
        Some(scheduled) => time::parse(scheduled).zip(time::parse(now)).is_some_and(|(scheduled, now)| scheduled <= now),
    }
}

fn would_create_dependency_cycle(tasks: &[BoardTaskRecord], task_id: &str, dependency_id: &str) -> bool {
    let by_task: HashMap<&str, &[String]> = tasks.iter().map(|task| (task.id.as_str(), task.dependencies.as_slice())).collect();
    // The task itself ends the search, so its new dependency is never looked at.
    let mut seen = HashSet::new();
    let mut stack = vec![dependency_id];
    while let Some(current) = stack.pop() {
        if current == task_id {
            return true;
        }
        if seen.insert(current) {
            stack.extend(by_task.get(current).copied().unwrap_or_default().iter().map(String::as_str));
        }
    }
    false
}

/// The first dependency cycle, walking nodes in the order given; ids that are
/// not nodes are skipped.
pub(crate) fn find_cycle(graph: &[(String, Vec<String>)]) -> Option<Vec<String>> {
    struct Walk<'g> {
        graph: HashMap<&'g str, &'g [String]>,
        visited: HashSet<&'g str>,
        path: Vec<&'g str>,
    }
    impl<'g> Walk<'g> {
        fn visit(&mut self, id: &'g str) -> Option<Vec<String>> {
            if let Some(start) = self.path.iter().position(|step| *step == id) {
                return Some(self.path[start..].iter().copied().chain([id]).map(str::to_owned).collect());
            }
            let dependencies = *self.graph.get(id)?;
            if self.visited.contains(id) {
                return None;
            }
            self.path.push(id);
            for dependency in dependencies {
                if let Some(cycle) = self.visit(dependency) {
                    return Some(cycle);
                }
            }
            self.path.pop();
            self.visited.insert(id);
            None
        }
    }
    let nodes = graph.iter().map(|(id, dependencies)| (id.as_str(), dependencies.as_slice())).collect();
    let mut walk = Walk { graph: nodes, visited: HashSet::new(), path: Vec::new() };
    graph.iter().find_map(|(id, _)| walk.visit(id))
}

fn find_parent_cycle(tasks: &[BoardTaskRecord]) -> Option<Vec<String>> {
    let parents: HashMap<&str, Option<&str>> = tasks.iter().map(|task| (task.id.as_str(), task.parent_task_id.as_deref())).collect();
    for task in tasks {
        let mut path: Vec<&str> = Vec::new();
        let mut current = Some(task.id.as_str());
        while let Some(id) = current.filter(|id| !id.is_empty()) {
            if let Some(start) = path.iter().position(|step| *step == id) {
                return Some(path[start..].iter().copied().chain([id]).map(str::to_owned).collect());
            }
            path.push(id);
            current = parents.get(id).copied().flatten();
        }
    }
    None
}

fn find_task(tasks: &[BoardTaskRecord], id: &str) -> Res<usize> {
    match tasks.iter().position(|candidate| candidate.id == id) {
        Some(index) => Ok(index),
        None => bail!("board task not found: {id}"),
    }
}

fn require_board_task_id(id: &str) -> Res<String> {
    match normalize_board_task_id(id) {
        Some(id) => Ok(id),
        None => bail!("invalid board task id: {id}"),
    }
}

fn require_checklist_item_id(id: &str) -> Res<String> {
    match normalize_id(id, 'C') {
        Some(id) => Ok(id),
        None => bail!("invalid board checklist item id: {id}"),
    }
}

fn require_run_id(id: &str) -> Res<String> {
    match trim(id) {
        "" => bail!("board run id is required"),
        id => Ok(id.to_owned()),
    }
}

/// The trimmed, redacted text, or `message` as the error if nothing is left.
fn require_text(text: &str, message: &str) -> Res<String> {
    match redact_secrets(trim(text)) {
        text if text.is_empty() => Err(message.into()),
        text => Ok(text),
    }
}

fn enforce_wip_limits(state: &BoardStoreState, task: &BoardTaskRecord, limits: &BoardWipLimits) -> Res {
    let running: Vec<&BoardTaskRecord> =
        state.tasks.iter().filter(|candidate| candidate.status == BoardTaskStatus::Running && candidate.board_slug == task.board_slug).collect();
    if running.len() as f64 >= limits.global {
        bail!("global WIP limit reached: {}", number_text(limits.global));
    }
    if let Some(assignee) = task.assignee.as_deref().filter(|assignee| !assignee.is_empty())
        && running.iter().filter(|candidate| candidate.assignee.as_deref() == Some(assignee)).count() as f64 >= limits.per_assignee
    {
        bail!("assignee WIP limit reached for {assignee}: {}", number_text(limits.per_assignee));
    }
    let conversation = task.created_by.conversation_key();
    if running.iter().filter(|candidate| candidate.created_by.conversation_key() == conversation).count() as f64 >= limits.per_conversation {
        bail!("conversation WIP limit reached for {conversation}: {}", number_text(limits.per_conversation));
    }
    Ok(())
}

fn promote_dependents(state: &mut BoardStoreState, completed: &str, timestamp: &str) -> Vec<String> {
    let mut promoted = Vec::new();
    for index in 0..state.tasks.len() {
        let candidate = &state.tasks[index];
        if candidate.status == BoardTaskStatus::Todo
            && candidate.dependencies.iter().any(|dependency| dependency == completed)
            && unmet_dependencies(&state.tasks, candidate).is_empty()
            && is_schedule_due(candidate, timestamp)
        {
            let candidate = &mut state.tasks[index];
            candidate.status = BoardTaskStatus::Ready;
            candidate.updated_at = timestamp.to_owned();
            promoted.push(candidate.id.clone());
        }
    }
    promoted
}

/// What `createTask` and `createPlan` share.
fn new_task(
    state: &mut BoardStoreState,
    input: &BoardPlanTaskInput,
    title: String,
    created_by: &BoardTaskActor,
    actor_label: &str,
    timestamp: &str,
) -> Res<BoardTaskRecord> {
    let scheduled_at = trimmed(input.scheduled_at.as_deref());
    let mut extra = Map::new();
    extra.insert("retryCount".to_owned(), 0.into());
    let task = BoardTaskRecord {
        id: format!("B{}", number_text(state.next_task_id)),
        board_slug: normalize_board_slug(input.board_slug.as_deref().unwrap_or("main"))?,
        parent_task_id: match input.parent_task_id.as_deref().filter(|parent| !parent.is_empty()) {
            Some(parent) => Some(require_board_task_id(parent)?),
            None => None,
        },
        title,
        status: input.status.unwrap_or(if scheduled_at.is_some() { BoardTaskStatus::Scheduled } else { BoardTaskStatus::Todo }),
        created_at: timestamp.to_owned(),
        updated_at: timestamp.to_owned(),
        completed_at: None,
        description: redacted_text(input.description.as_deref()),
        acceptance_criteria: normalize_string_list(&input.acceptance_criteria),
        priority: input.priority.unwrap_or(BoardTaskPriority::Normal),
        labels: normalize_string_list(&input.labels),
        checklist: normalize_checklist(input.checklist.clone(), timestamp),
        artifacts: normalize_artifacts(&input.artifacts, timestamp),
        review: BoardReviewGate {
            required: input.review.as_ref().is_some_and(|review| review.required),
            // Spaces alone leave an empty name, as in the original.
            reviewer: input
                .review
                .as_ref()
                .and_then(|review| review.reviewer.as_deref())
                .filter(|reviewer| !reviewer.is_empty())
                .map(|reviewer| redact_secrets(trim(reviewer))),
        },
        summary: None,
        blocked_reason: None,
        assignee: redacted_text(input.assignee.as_deref()),
        dependencies: Vec::new(),
        runs: Vec::new(),
        workspace: None,
        scheduled_at: match &scheduled_at {
            Some(at) => Some(normalize_iso_date(at, "board schedule")?),
            None => None,
        },
        timezone: trimmed(input.timezone.as_deref()),
        execution: normalize_execution(&input.execution),
        revision: 1,
        created_by: require_actor(&created_by.to_value(), actor_label)?,
        extra,
    };
    state.next_task_id += 1.0;
    Ok(task)
}

struct NewEvent<'a> {
    board_slug: &'a str,
    task_id: Option<&'a str>,
    run_id: Option<&'a str>,
    event_type: &'a str,
    actor: Option<&'a BoardTaskActor>,
    payload: Value,
    idempotency_key: Option<&'a str>,
    created_at: &'a str,
}

struct BoardAuditProjection {
    sequence: i64,
    board_slug: String,
    task_id: Option<String>,
    run_id: Option<String>,
    event_type: String,
    actor: Option<BoardTaskActor>,
    created_at: String,
}

/// One write transaction.
struct Write<'d> {
    database: &'d Database,
    projections: RefCell<Vec<BoardAuditProjection>>,
}

/// One task inside a write transaction.
struct TaskWrite<'w, 'd> {
    write: &'w Write<'d>,
    state: BoardStoreState,
    index: usize,
    options: &'w BoardMutationOptions,
    timestamp: &'w str,
}

impl<'d> Write<'d> {
    fn read(&self) -> Res<BoardStoreState> {
        read_state(self.database)
    }

    fn store(&self, state: &BoardStoreState) -> Res {
        write_state(self.database, state)
    }

    fn board(&self, slug: &str) -> Res<Option<BoardRecord>> {
        let slug = normalize_board_slug(slug)?;
        self.database.get("SELECT * FROM boards WHERE slug = ?", [slug])?.map(|row| board_from_row(&row)).transpose()
    }

    fn require_board(&self, slug: &str) -> Res<BoardRecord> {
        match self.board(slug)? {
            Some(board) => Ok(board),
            None => bail!("board not found: {slug}"),
        }
    }

    fn release_claim(&self, task_id: &str) -> Res {
        self.database.run("DELETE FROM claims WHERE task_id = ?", [task_id]).map(drop)
    }

    fn is_claimed(&self, task_id: &str) -> Res<bool> {
        Ok(self.database.get("SELECT * FROM claims WHERE task_id = ?", [task_id])?.is_some())
    }

    /// The task, unless an earlier call with the same key already did this:
    /// then the event it left.
    fn task<'w>(&'w self, id: &str, event_type: &str, options: &'w BoardMutationOptions, timestamp: &'w str) -> Res<(TaskWrite<'w, 'd>, Option<BoardEvent>)> {
        let repeated = self.find_idempotent_event(options.idempotency_key.as_deref(), event_type)?;
        let state = self.read()?;
        let index = find_task(&state.tasks, id)?;
        Ok((TaskWrite { write: self, state, index, options, timestamp }, repeated))
    }

    fn find_idempotent_event(&self, key: Option<&str>, event_type: &str) -> Res<Option<BoardEvent>> {
        let Some(key) = normalize_idempotency_key(key)? else { return Ok(None) };
        let row = self.database.get(
            "
      SELECT events.*, boards.slug AS board_slug
      FROM events
      JOIN boards ON boards.id = events.board_id
      WHERE events.idempotency_key = ?
    ",
            [key],
        )?;
        let Some(row) = row else { return Ok(None) };
        if row.text("event_type") != event_type {
            bail!("idempotency key already used for {}", row.text("event_type"));
        }
        event_from_row(&row).map(Some)
    }

    fn append_event(&self, event: NewEvent) -> Res {
        let board = self.database.get("SELECT id FROM boards WHERE slug = ?", [event.board_slug])?;
        let Some(board) = board else { bail!("board not found: {}", event.board_slug) };
        let actor = match event.actor {
            Some(actor) => Some(require_actor(&actor.to_value(), "board event actor")?),
            None => None,
        };
        let sequence = self.database.run(
            "
      INSERT INTO events (
        board_id, task_id, run_id, event_type, actor_json, payload_json, idempotency_key, created_at
      ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
    ",
            params![
                board.int("id"),
                event.task_id,
                event.run_id,
                event.event_type,
                actor.as_ref().map(|actor| stringify(&actor.0)),
                stringify(&redact_structured_strings(&event.payload)),
                normalize_idempotency_key(event.idempotency_key)?,
                event.created_at,
            ],
        )?;
        self.projections.borrow_mut().push(BoardAuditProjection {
            sequence,
            board_slug: event.board_slug.to_owned(),
            task_id: event.task_id.map(str::to_owned),
            run_id: event.run_id.map(str::to_owned),
            event_type: event.event_type.to_owned(),
            actor,
            created_at: event.created_at.to_owned(),
        });
        Ok(())
    }
}

impl TaskWrite<'_, '_> {
    fn record(&self) -> &BoardTaskRecord {
        &self.state.tasks[self.index]
    }

    fn record_mut(&mut self) -> &mut BoardTaskRecord {
        &mut self.state.tasks[self.index]
    }

    fn result(&self) -> BoardTaskRecord {
        clone_task(self.record())
    }

    fn unmet_dependencies(&self) -> Vec<String> {
        unmet_dependencies(&self.state.tasks, self.record())
    }

    fn require_revision(&self) -> Res {
        let task = self.record();
        require_expected_revision(task.revision, self.options.expected_revision, &format!("board task {}", task.id))
    }

    fn active_run_id(&self) -> Option<String> {
        self.record().active_run().map(|run| run.id.clone())
    }

    /// Counts the change; `store` follows.
    fn touch(&mut self) {
        let timestamp = self.timestamp.to_owned();
        let task = self.record_mut();
        task.revision += 1;
        task.updated_at = timestamp;
    }

    fn store(&self) -> Res {
        self.write.store(&self.state)
    }

    fn event(&self, event_type: &str, run_id: Option<&str>, payload: Value) -> Res {
        let task = self.record();
        self.write.append_event(NewEvent {
            board_slug: &task.board_slug,
            task_id: Some(&task.id),
            run_id,
            event_type,
            actor: self.options.actor.as_ref(),
            payload,
            idempotency_key: self.options.idempotency_key.as_deref(),
            created_at: self.timestamp,
        })
    }

    /// Ends the active run as failed and blocks the task.
    fn block(&mut self, reason: &str) {
        let timestamp = self.timestamp.to_owned();
        let task = self.record_mut();
        if let Some(run) = task.active_run_mut() {
            run.status = BoardTaskRunStatus::Failed;
            run.completed_at = Some(timestamp);
            run.error = Some(reason.to_owned());
        }
        task.status = BoardTaskStatus::Blocked;
        task.blocked_reason = Some(reason.to_owned());
        self.touch();
    }

    fn fail_run(&mut self, run_id: &str, error: &str) -> Res<BoardTaskRecord> {
        self.block(error);
        self.write.release_claim(&self.record().id)?;
        self.store()?;
        self.event("task.run_failed", Some(run_id), obj! { "error": error, "revision": self.record().revision })?;
        Ok(self.result())
    }

    fn complete_run(&mut self, run_id: &str, summary: Option<&str>) -> Res<BoardCompletionResult> {
        let timestamp = self.timestamp.to_owned();
        let task = self.record_mut();
        let should_review = task.review.required;
        task.status = if should_review { BoardTaskStatus::Review } else { BoardTaskStatus::Done };
        task.completed_at = (!should_review).then(|| timestamp.clone());
        task.updated_at = timestamp.clone();
        if let Some(summary) = normalize_board_summary(summary) {
            task.summary = Some(summary);
        }
        task.blocked_reason = None;
        let summary = task.summary.clone().filter(|summary| !summary.is_empty());
        if let Some(run) = task.active_run_mut() {
            run.status = if should_review { BoardTaskRunStatus::ReviewRequested } else { BoardTaskRunStatus::Done };
            run.completed_at = Some(timestamp);
            if summary.is_some() {
                run.summary = summary;
            }
        }
        let promoted = if should_review { Vec::new() } else { self.promote()? };
        self.record_mut().revision += 1;
        self.write.release_claim(&self.record().id)?;
        self.store()?;
        self.event(
            "task.run_completed",
            Some(run_id),
            obj! {
                "outcome": if should_review { "review_requested" } else { "succeeded" },
                "promotedTaskIds": promoted.clone(),
                "revision": self.record().revision,
            },
        )?;
        Ok(BoardCompletionResult { task: self.result(), promoted_task_ids: promoted })
    }

    /// Makes the tasks ready that only waited for this one.
    fn promote(&mut self) -> Res<Vec<String>> {
        let id = self.record().id.clone();
        let promoted = promote_dependents(&mut self.state, &id, self.timestamp);
        for id in &promoted {
            let index = find_task(&self.state.tasks, id)?;
            self.state.tasks[index].revision += 1;
        }
        Ok(promoted)
    }
}

struct Inner {
    repository: SqliteKanbanRepository,
    state_dir: String,
    writes: Chain,
}

#[derive(Clone)]
pub struct BoardStore(Rc<Inner>);

impl BoardStore {
    pub fn new(state_dir: &str) -> Self {
        Self(Rc::new(Inner { repository: SqliteKanbanRepository::new(state_dir), state_dir: state_dir.to_owned(), writes: Chain::new() }))
    }

    pub async fn list_tasks(&self, status: Option<BoardTaskStatus>) -> Res<Vec<BoardTaskRecord>> {
        let wanted = move |task: &&BoardTaskRecord| status.is_none_or(|status| task.status == status);
        self.0.repository.read(move |database| Ok(read_state(database)?.tasks.iter().filter(wanted).map(clone_task).collect())).await
    }

    pub async fn get_task(&self, id: &str) -> Res<Option<BoardTaskRecord>> {
        let Some(id) = normalize_board_task_id(id) else { return Ok(None) };
        self.0.repository.read(move |database| Ok(read_state(database)?.tasks.iter().find(|task| task.id == id).map(clone_task))).await
    }

    pub async fn edit_task(&self, id: &str, update: BoardTaskEditUpdate, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let fields = update.fields();
        if fields.is_empty() {
            bail!("board task edit requires at least one field");
        }
        self.mutate_task_with_event(id, "task.edited", options, move |change| {
            let timestamp = change.timestamp;
            let task = change.record_mut();
            if task.status == BoardTaskStatus::Archived {
                bail!("board task {} cannot be edited while archived", task.id);
            }
            if let Some(title) = update.title {
                task.title = require_text(&title, "board task title is required")?;
            }
            if let Some(description) = update.description {
                task.description = redacted_text(Some(&description));
            }
            if let Some(criteria) = update.acceptance_criteria {
                task.acceptance_criteria = normalize_string_list(&criteria);
            }
            if let Some(priority) = update.priority {
                task.priority = priority;
            }
            if let Some(labels) = update.labels {
                task.labels = normalize_string_list(&labels);
            }
            if let Some(checklist) = update.checklist {
                task.checklist = normalize_checklist(checklist, timestamp);
            }
            if let Some(artifacts) = update.artifacts {
                task.artifacts = normalize_artifacts(&artifacts, timestamp);
            }
            if let Some(review) = update.review {
                task.review = BoardReviewGate { required: review.required, reviewer: redacted_text(review.reviewer.as_deref()) };
            }
            Ok(obj! { "fields": fields })
        })
        .await
    }

    /// `None` takes the assignee away.
    pub async fn reassign_task(&self, id: &str, assignee: Option<&str>, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let assignee = redacted_text(assignee);
        self.mutate_task_with_event(id, "task.reassigned", options, move |change| {
            let claimed = change.write.is_claimed(&change.record().id)?;
            let task = change.record_mut();
            if claimed {
                bail!("board claim conflict for {}: release the active claim before reassigning", task.id);
            }
            if task.status == BoardTaskStatus::Archived {
                bail!("board task {} cannot be reassigned while archived", task.id);
            }
            task.assignee.clone_from(&assignee);
            Ok(obj! { "assignee": assignee })
        })
        .await
    }

    pub async fn link_dependency(&self, id: &str, dependency_id: &str, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let dependency_id = require_board_task_id(dependency_id)?;
        self.mutate_task_with_event(id, "task.dependency_linked", options, move |change| {
            let tasks = &change.state.tasks;
            let task = change.record();
            if task.id == dependency_id {
                bail!("board task cannot depend on itself");
            }
            if tasks[find_task(tasks, &dependency_id)?].board_slug != task.board_slug {
                bail!("board dependency tasks must belong to the same board");
            }
            if task.status == BoardTaskStatus::Archived {
                bail!("board task {} cannot be linked while archived", task.id);
            }
            if would_create_dependency_cycle(tasks, &task.id, &dependency_id) {
                bail!("board dependency cycle rejected: {} -> {dependency_id}", task.id);
            }
            let linked = !task.dependencies.contains(&dependency_id);
            if linked {
                change.record_mut().dependencies.push(dependency_id.clone());
            }
            if change.record().status == BoardTaskStatus::Ready && !change.unmet_dependencies().is_empty() {
                change.record_mut().status = BoardTaskStatus::Todo;
            }
            Ok(obj! { "dependencyId": dependency_id, "linked": linked, "status": change.record().status })
        })
        .await
    }

    pub async fn create_task(&self, input: BoardTaskInput, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let title = require_text(&input.title, "board task title is required")?;
        let created_by = input.created_by;
        let input = BoardPlanTaskInput {
            board_slug: input.board_slug,
            status: input.status,
            parent_task_id: input.parent_task_id,
            description: input.description,
            acceptance_criteria: input.acceptance_criteria,
            priority: input.priority,
            labels: input.labels,
            checklist: input.checklist.into_iter().map(ChecklistInput::Text).collect(),
            artifacts: input.artifacts,
            assignee: input.assignee,
            review: input.review,
            scheduled_at: input.scheduled_at,
            timezone: input.timezone,
            execution: input.execution,
            ..BoardPlanTaskInput::default()
        };
        self.enqueue_write(move |write| {
            let mut state = write.read()?;
            let key = options.idempotency_key.as_deref();
            if let Some(id) = write.find_idempotent_event(key, "task.created")?.and_then(|event| event.task_id) {
                return Ok(clone_task(&state.tasks[find_task(&state.tasks, &id)?]));
            }
            let timestamp = options.timestamp();
            let board_slug = normalize_board_slug(input.board_slug.as_deref().unwrap_or("main"))?;
            write.require_board(&board_slug)?;
            if let Some(parent) = input.parent_task_id.as_deref().filter(|parent| !parent.is_empty()) {
                let parent = find_task(&state.tasks, &require_board_task_id(parent)?)?;
                if state.tasks[parent].board_slug != board_slug {
                    bail!("board parent and child must belong to the same board");
                }
            }
            if input.status == Some(BoardTaskStatus::Scheduled) && trimmed(input.scheduled_at.as_deref()).is_none() {
                bail!("scheduled board task requires scheduledAt");
            }
            let task = new_task(&mut state, &input, title, &created_by, "board task actor", &timestamp)?;
            state.tasks.push(task.clone());
            write.store(&state)?;
            write.append_event(NewEvent {
                board_slug: &board_slug,
                task_id: Some(&task.id),
                run_id: None,
                event_type: "task.created",
                actor: options.actor.as_ref().or(Some(&created_by)),
                payload: obj! { "status": task.status, "revision": task.revision },
                idempotency_key: key,
                created_at: &timestamp,
            })?;
            Ok(clone_task(&task))
        })
        .await
    }

    pub async fn update_task_card(&self, id: &str, update: BoardTaskCardUpdate, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        self.edit_task(id, update, options).await
    }

    pub async fn append_acceptance_criterion(&self, id: &str, criterion: &str, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let criterion = require_text(criterion, "board acceptance criterion is required")?;
        self.mutate_task_with_event(id, "task.acceptance_criterion_added", options, move |change| {
            let task = change.record_mut();
            task.acceptance_criteria.push(criterion);
            task.acceptance_criteria = normalize_string_list(&task.acceptance_criteria);
            Ok(obj! { "criterionCount": task.acceptance_criteria.len() })
        })
        .await
    }

    pub async fn append_checklist_item(&self, id: &str, text: &str, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let text = require_text(text, "board checklist item text is required")?;
        self.mutate_task_with_event(id, "task.checklist_item_added", options, move |change| {
            let timestamp = change.timestamp;
            let task = change.record_mut();
            let mut items = as_items(&task.checklist);
            items.push(ChecklistInput::Text(text));
            task.checklist = normalize_checklist(items, timestamp);
            Ok(obj! { "checklistItemId": task.checklist.last().map(|item| item.id.as_str()) })
        })
        .await
    }

    pub async fn set_checklist_item_done(&self, id: &str, checklist_item_id: &str, done: bool, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let item_id = require_checklist_item_id(checklist_item_id)?;
        self.mutate_task_with_event(id, "task.checklist_item_updated", options, move |change| {
            let timestamp = change.timestamp;
            let Some(item) = change.record_mut().checklist.iter_mut().find(|candidate| candidate.id == item_id) else {
                bail!("board checklist item not found: {item_id}");
            };
            item.done = done;
            item.completed_at = done.then(|| timestamp.to_owned());
            Ok(obj! { "checklistItemId": item_id, "done": done })
        })
        .await
    }

    pub async fn get_limits(&self) -> Res<BoardWipLimits> {
        self.0.repository.read(|database| Ok(read_state(database)?.limits)).await
    }

    pub async fn set_limits(&self, limits: BoardWipLimitsPatch, options: BoardMutationOptions) -> Res<BoardWipLimits> {
        let timestamp = options.timestamp();
        self.enqueue_write(move |write| {
            let key = options.idempotency_key.as_deref();
            let repeated = write.find_idempotent_event(key, "board.legacy_limits_updated")?;
            let mut state = write.read()?;
            if let Some(repeated) = repeated {
                if repeated.board_slug != "main" {
                    bail!("idempotency key belongs to a different board limit update");
                }
                return Ok(state.limits);
            }
            state.limits = normalize_limits(|key| match key {
                "global" => limits.global.or(Some(state.limits.global)),
                "perAssignee" => limits.per_assignee.or(Some(state.limits.per_assignee)),
                _ => limits.per_conversation.or(Some(state.limits.per_conversation)),
            });
            let board = write.require_board("main")?;
            require_expected_revision(board.revision, options.expected_revision, "board main")?;
            write.store(&state)?;
            let revision = board.revision + 1;
            let settings = serialize_board_settings(&BoardSettings { limits: state.limits, ..board.settings }, revision);
            write.database.run("UPDATE boards SET settings_json = ?, updated_at = ? WHERE id = ?", params![settings, timestamp, board.id])?;
            write.append_event(NewEvent {
                board_slug: "main",
                task_id: None,
                run_id: None,
                event_type: "board.legacy_limits_updated",
                actor: options.actor.as_ref(),
                payload: obj! { "limits": state.limits.to_value(), "revision": revision },
                idempotency_key: key,
                created_at: &timestamp,
            })?;
            Ok(state.limits)
        })
        .await
    }

    /// All tasks of the plan, or none.
    pub async fn create_plan(&self, input: BoardPlanInput, options: BoardMutationOptions) -> Res<Vec<BoardTaskRecord>> {
        if input.tasks.is_empty() {
            bail!("board plan requires at least one task");
        }
        if input.tasks.len() > MAX_BOARD_PLAN_TASKS {
            bail!("board plan can create at most {MAX_BOARD_PLAN_TASKS} tasks");
        }
        self.enqueue_write(move |write| create_plan(write, &input, &options)).await
    }

    pub async fn set_task_workspace(&self, id: &str, workspace: BoardTaskWorkspace, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let workspace = normalize_new_workspace(&workspace)?;
        self.mutate_task_with_event(id, "task.workspace_updated", options, move |change| {
            let mode = workspace.mode;
            change.record_mut().workspace = (mode != BoardTaskWorkspaceMode::Default).then_some(workspace);
            Ok(obj! { "mode": mode })
        })
        .await
    }

    pub async fn approve_review(&self, id: &str, options: BoardMutationOptions) -> Res<BoardCompletionResult> {
        self.write_task(id, "task.review_approved", options, move |mut change, repeated| {
            if let Some(event) = repeated {
                if event.task_id.as_deref() != Some(&change.record().id) {
                    bail!("idempotency key belongs to a different review approval");
                }
                return Ok(BoardCompletionResult { task: change.result(), promoted_task_ids: payload_ids(&event, "promotedTaskIds") });
            }
            change.require_revision()?;
            let timestamp = change.timestamp.to_owned();
            let task = change.record_mut();
            if task.status != BoardTaskStatus::Review {
                bail!("board task {} is not in review", task.id);
            }
            task.status = BoardTaskStatus::Done;
            task.completed_at = Some(timestamp);
            change.touch();
            let promoted = change.promote()?;
            change.store()?;
            let payload = obj! { "promotedTaskIds": promoted.clone(), "revision": change.record().revision };
            change.event("task.review_approved", None, payload)?;
            Ok(BoardCompletionResult { task: change.result(), promoted_task_ids: promoted })
        })
        .await
    }

    pub async fn request_changes(&self, id: &str, reason: &str, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let reason = require_text(reason, "board review change reason is required")?;
        self.mutate_task_with_event(id, "task.review_changes_requested", options, move |change| {
            let task = change.record_mut();
            if task.status != BoardTaskStatus::Review {
                bail!("board task {} is not in review", task.id);
            }
            task.status = BoardTaskStatus::Blocked;
            task.blocked_reason = Some(reason.clone());
            Ok(obj! { "reason": reason })
        })
        .await
    }

    /// `now` in milliseconds; `options.now` wins, as in the original.
    pub async fn heartbeat_task(&self, id: &str, note: Option<&str>, now: Option<i64>, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let note = redacted_text(note);
        let options = BoardMutationOptions { now: options.now.or(now), ..options };
        self.write_task(id, "task.run_heartbeat", options, move |mut change, repeated| {
            if let Some(event) = repeated {
                if event.task_id.as_deref() != Some(&change.record().id) {
                    bail!("idempotency key belongs to a different task heartbeat");
                }
                return Ok(change.result());
            }
            change.require_revision()?;
            let timestamp = change.timestamp.to_owned();
            let task = change.record_mut();
            let Some(run) = task.active_run_mut() else { bail!("board task {} has no running run", task.id) };
            run.last_heartbeat_at = Some(timestamp);
            run.heartbeat_note = note;
            let run_id = run.id.clone();
            change.touch();
            change.store()?;
            change.event("task.run_heartbeat", Some(&run_id), obj! { "revision": change.record().revision })?;
            Ok(change.result())
        })
        .await
    }

    pub async fn recover_stale_runs(&self, input: RecoverStaleRunsInput) -> Res<Vec<BoardTaskRecord>> {
        let older_than_ms = input.older_than_ms.trunc().max(0.0);
        let now = input.now.unwrap_or_else(time::now_ms);
        let timestamp = time::iso(now);
        let reason = redacted_text(input.reason.as_deref()).unwrap_or_else(|| {
            let minutes = number::round(older_than_ms / 60_000.0);
            format!("stale board run recovered after {}m without heartbeat", number_text(minutes))
        });
        self.enqueue_write(move |write| {
            let mut state = write.read()?;
            let mut recovered = Vec::new();
            for (index, task) in state.tasks.iter_mut().enumerate() {
                let Some(run) = task.active_run_mut() else { continue };
                let last_seen = time::parse(run.last_heartbeat_at.as_deref().unwrap_or(&run.started_at));
                if last_seen.is_none_or(|seen| ((now - seen) as f64) < older_than_ms) {
                    continue;
                }
                run.status = BoardTaskRunStatus::Failed;
                run.completed_at = Some(timestamp.clone());
                run.error = Some(reason.clone());
                recovered.push((index, run.id.clone()));
                task.status = BoardTaskStatus::Blocked;
                task.blocked_reason = Some(reason.clone());
                task.revision += 1;
                task.updated_at.clone_from(&timestamp);
                write.release_claim(&task.id)?;
            }
            if recovered.is_empty() {
                return Ok(Vec::new());
            }
            write.store(&state)?;
            for (index, run_id) in &recovered {
                let task = &state.tasks[*index];
                write.append_event(NewEvent {
                    board_slug: &task.board_slug,
                    task_id: Some(&task.id),
                    run_id: Some(run_id),
                    event_type: "task.stale_run_recovered",
                    actor: input.actor.as_ref(),
                    payload: obj! { "reason": reason.as_str(), "revision": task.revision },
                    idempotency_key: None,
                    created_at: &timestamp,
                })?;
            }
            Ok(recovered.iter().map(|(index, _)| clone_task(&state.tasks[*index])).collect())
        })
        .await
    }

    pub async fn assign_task(&self, id: &str, assignee: &str, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let assignee = require_text(assignee, "board task assignee is required")?;
        self.reassign_task(id, Some(&assignee), options).await
    }

    pub async fn add_dependency(&self, id: &str, dependency_id: &str, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        self.link_dependency(id, dependency_id, options).await
    }

    pub async fn mark_ready(&self, id: &str, options: BoardMutationOptions) -> Res<BoardReadyResult> {
        self.write_task(id, "task.marked_ready", options, move |mut change, repeated| {
            let unmet_dependencies = change.unmet_dependencies();
            if let Some(event) = repeated {
                if event.task_id.as_deref() != Some(&change.record().id) {
                    bail!("idempotency key belongs to a different ready transition");
                }
                return Ok(BoardReadyResult { task: change.result(), unmet_dependencies });
            }
            change.require_revision()?;
            let status = change.record().status;
            if !matches!(status, BoardTaskStatus::Todo | BoardTaskStatus::Ready) {
                bail!("board task {} cannot be marked ready from {status}", change.record().id);
            }
            if unmet_dependencies.is_empty() && status == BoardTaskStatus::Todo {
                change.record_mut().status = BoardTaskStatus::Ready;
                change.touch();
                change.store()?;
                change.event("task.marked_ready", None, obj! { "revision": change.record().revision })?;
            }
            Ok(BoardReadyResult { task: change.result(), unmet_dependencies })
        })
        .await
    }

    pub async fn start_task(&self, id: &str, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        self.start_task_with_required_status(id, None, options).await
    }

    pub async fn start_ready_task(&self, id: &str, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        self.start_task_with_required_status(id, Some(BoardTaskStatus::Ready), options).await
    }

    async fn start_task_with_required_status(&self, id: &str, required: Option<BoardTaskStatus>, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        self.write_task(id, "task.run_started", options, move |mut change, repeated| {
            if let Some(event) = repeated {
                if event.task_id.as_deref() != Some(&change.record().id) {
                    bail!("idempotency key belongs to a different run start");
                }
                return Ok(change.result());
            }
            change.require_revision()?;
            let task = change.record();
            let (id, status) = (&task.id, task.status);
            if let Some(required) = required.filter(|required| *required != status) {
                bail!("board task {id} must be {required} before starting (current: {status})");
            }
            if task.active_run().is_some() {
                bail!("board task {id} already running");
            }
            if required.is_none() && !matches!(status, BoardTaskStatus::Todo | BoardTaskStatus::Ready) {
                bail!("board task {id} cannot be started from {status}");
            }
            if change.write.is_claimed(id)? {
                bail!("board claim conflict for {id}: use the claimed-task start operation");
            }
            let board = change.write.require_board(&task.board_slug)?;
            enforce_wip_limits(&change.state, task, &board.settings.limits)?;
            let unmet = change.unmet_dependencies();
            if !unmet.is_empty() {
                bail!("board task {id} has unmet dependencies: {}", unmet.join(", "));
            }
            let run_id = format!("R{}", number_text(change.state.next_run_id));
            change.state.next_run_id += 1.0;
            let run = BoardTaskRun::started(run_id.clone(), change.timestamp.to_owned());
            let task = change.record_mut();
            task.runs.push(run);
            task.status = BoardTaskStatus::Running;
            change.touch();
            change.store()?;
            change.event("task.run_started", Some(&run_id), obj! { "attempt": 1, "revision": change.record().revision })?;
            Ok(change.result())
        })
        .await
    }

    pub async fn fail_task(&self, id: &str, error: &str, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let id = require_board_task_id(id)?;
        let error = require_text(error, "board failure reason is required")?;
        self.write_task(&id, "task.run_failed", options, move |mut change, repeated| {
            if let Some(event) = repeated {
                if event.task_id.as_deref() != Some(&change.record().id) {
                    bail!("idempotency key belongs to a different run failure");
                }
                return Ok(change.result());
            }
            change.require_revision()?;
            let Some(run_id) = change.active_run_id() else { bail!("board task {} has no running run", change.record().id) };
            change.fail_run(&run_id, &error)
        })
        .await
    }

    /// `None` if this run is no longer the active one.
    pub async fn fail_running_run(&self, id: &str, run_id: &str, error: &str, options: BoardMutationOptions) -> Res<Option<BoardTaskRecord>> {
        let id = require_board_task_id(id)?;
        let run_id = require_run_id(run_id)?;
        let error = require_text(error, "board failure reason is required")?;
        self.write_task(&id, "task.run_failed", options, move |mut change, repeated| {
            if let Some(event) = repeated {
                if event.task_id.as_deref() != Some(&change.record().id) || event.run_id.as_deref() != Some(&run_id) {
                    bail!("idempotency key belongs to a different run failure");
                }
                return Ok(Some(change.result()));
            }
            change.require_revision()?;
            if change.active_run_id().as_deref() != Some(&run_id) {
                return Ok(None);
            }
            change.fail_run(&run_id, &error).map(Some)
        })
        .await
    }

    pub async fn block_task(&self, id: &str, reason: &str, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let id = require_board_task_id(id)?;
        let reason = require_text(reason, "board block reason is required")?;
        self.write_task(&id, "task.blocked", options, move |mut change, repeated| {
            if let Some(event) = repeated {
                if event.task_id.as_deref() != Some(&change.record().id) {
                    bail!("idempotency key belongs to a different task block");
                }
                return Ok(change.result());
            }
            change.require_revision()?;
            let task = change.record();
            if matches!(task.status, BoardTaskStatus::Done | BoardTaskStatus::Archived | BoardTaskStatus::Review) {
                bail!("board task {} cannot be blocked from {}", task.id, task.status);
            }
            let run_id = change.active_run_id();
            change.block(&reason);
            change.write.release_claim(&change.record().id)?;
            change.store()?;
            change.event("task.blocked", run_id.as_deref(), obj! { "reason": reason, "revision": change.record().revision })?;
            Ok(change.result())
        })
        .await
    }

    pub async fn unblock_task(&self, id: &str, options: BoardMutationOptions) -> Res<BoardReadyResult> {
        self.write_task(id, "task.unblocked", options, move |mut change, repeated| {
            let unmet_dependencies = change.unmet_dependencies();
            if let Some(event) = repeated {
                if event.task_id.as_deref() != Some(&change.record().id) {
                    bail!("idempotency key belongs to a different task unblock");
                }
                return Ok(BoardReadyResult { task: change.result(), unmet_dependencies });
            }
            change.require_revision()?;
            let task = change.record_mut();
            if task.status != BoardTaskStatus::Blocked {
                bail!("board task {} cannot be unblocked from {}", task.id, task.status);
            }
            task.blocked_reason = None;
            task.status = if unmet_dependencies.is_empty() { BoardTaskStatus::Ready } else { BoardTaskStatus::Todo };
            change.touch();
            change.store()?;
            let task = change.record();
            let payload = obj! { "status": task.status, "unmetDependencies": unmet_dependencies.clone(), "revision": task.revision };
            change.event("task.unblocked", None, payload)?;
            Ok(BoardReadyResult { task: change.result(), unmet_dependencies })
        })
        .await
    }

    pub async fn complete_task(&self, id: &str, summary: Option<&str>, options: BoardMutationOptions) -> Res<BoardCompletionResult> {
        let summary = summary.map(str::to_owned);
        self.write_task(id, "task.run_completed", options, move |mut change, repeated| {
            if let Some(event) = repeated {
                if event.task_id.as_deref() != Some(&change.record().id) {
                    bail!("idempotency key belongs to a different task completion");
                }
                return Ok(BoardCompletionResult { task: change.result(), promoted_task_ids: payload_ids(&event, "promotedTaskIds") });
            }
            change.require_revision()?;
            let task = change.record();
            if task.status != BoardTaskStatus::Running {
                bail!("board task {} cannot be completed from {}", task.id, task.status);
            }
            let Some(run_id) = change.active_run_id() else { bail!("board task {} has no running run", task.id) };
            change.complete_run(&run_id, summary.as_deref())
        })
        .await
    }

    /// `None` if this run is no longer the active one.
    pub async fn complete_running_run(
        &self,
        id: &str,
        run_id: &str,
        summary: Option<&str>,
        options: BoardMutationOptions,
    ) -> Res<Option<BoardCompletionResult>> {
        let id = require_board_task_id(id)?;
        let run_id = require_run_id(run_id)?;
        let summary = summary.map(str::to_owned);
        self.write_task(&id, "task.run_completed", options, move |mut change, repeated| {
            if let Some(event) = repeated {
                if event.task_id.as_deref() != Some(&change.record().id) || event.run_id.as_deref() != Some(&run_id) {
                    bail!("idempotency key belongs to a different run completion");
                }
                let promoted_task_ids = payload_ids(&event, "promotedTaskIds");
                return Ok(Some(BoardCompletionResult { task: change.result(), promoted_task_ids }));
            }
            change.require_revision()?;
            if change.active_run_id().as_deref() != Some(&run_id) || change.record().status != BoardTaskStatus::Running {
                return Ok(None);
            }
            change.complete_run(&run_id, summary.as_deref()).map(Some)
        })
        .await
    }

    pub async fn set_review_gate(&self, id: &str, review: BoardReviewInput, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let review = BoardReviewGate { required: review.required, reviewer: redacted_text(review.reviewer.as_deref()) };
        self.mutate_task_with_event(id, "task.review_gate_updated", options, move |change| {
            let payload = obj! { "required": review.required, "reviewer": review.reviewer.as_deref() };
            change.record_mut().review = review;
            Ok(payload)
        })
        .await
    }

    pub async fn approve_task(&self, id: &str, options: BoardMutationOptions) -> Res<BoardCompletionResult> {
        self.approve_review(id, options).await
    }

    pub async fn reject_task(&self, id: &str, reason: &str, options: BoardMutationOptions) -> Res<BoardTaskRecord> {
        let reason = require_text(reason, "board review rejection reason is required")?;
        self.request_changes(id, &reason, options).await
    }

    /// One change of one task with its event. `work` answers the payload.
    async fn mutate_task_with_event(
        &self,
        id: &str,
        event_type: &'static str,
        options: BoardMutationOptions,
        work: impl FnOnce(&mut TaskWrite) -> Res<Value> + Send + 'static,
    ) -> Res<BoardTaskRecord> {
        let id = require_board_task_id(id)?;
        let timestamp = options.timestamp();
        self.enqueue_write(move |write| {
            let repeated = write.find_idempotent_event(options.idempotency_key.as_deref(), event_type)?;
            if let Some(owner) = repeated.map(|event| event.task_id)
                && owner.as_deref() != Some(&id)
            {
                bail!("idempotency key already used for task {}", owner.as_deref().unwrap_or("none"));
            }
            let (mut change, repeated) = write.task(&id, event_type, &options, &timestamp)?;
            if repeated.is_some() {
                return Ok(change.result());
            }
            change.require_revision()?;
            let mut payload = work(&mut change)?;
            change.touch();
            change.store()?;
            if let Value::Object(payload) = &mut payload {
                payload.insert("revision".to_owned(), change.record().revision.into());
            }
            change.event(event_type, change.active_run_id().as_deref(), payload)?;
            Ok(change.result())
        })
        .await
    }

    /// One change of one task. `work` also gets the event an earlier call
    /// with the same idempotency key left.
    async fn write_task<T: Clone + Send + 'static>(
        &self,
        id: &str,
        event_type: &'static str,
        options: BoardMutationOptions,
        work: impl FnOnce(TaskWrite, Option<BoardEvent>) -> Res<T> + Send + 'static,
    ) -> Res<T> {
        let id = require_board_task_id(id)?;
        let timestamp = options.timestamp();
        self.enqueue_write(move |write| {
            let (change, repeated) = write.task(&id, event_type, &options, &timestamp)?;
            work(change, repeated)
        })
        .await
    }

    fn enqueue_write<T: Clone + Send + 'static>(&self, operation: impl FnOnce(&Write) -> Res<T> + Send + 'static) -> Promise<T> {
        let this = self.clone();
        self.0.writes.push(async move { this.run_write_transaction(operation).await })
    }

    async fn run_write_transaction<T: Send + 'static>(&self, operation: impl FnOnce(&Write) -> Res<T> + Send + 'static) -> Res<T> {
        let transaction = self.0.repository.transaction(move |database| {
            let write = Write { database, projections: RefCell::default() };
            let result = operation(&write)?;
            Ok((result, write.projections.into_inner()))
        });
        let (result, projections) = transaction.await?;
        for projection in projections {
            let sequence = projection.sequence;
            if let Err(error) = append_audit_event(&self.0.state_dir, projection.into_audit_event()).await {
                tb_js::warn!("Failed to project Kanban event {sequence} to the audit log: {}", error.message());
            }
        }
        Ok(result)
    }
}

impl BoardAuditProjection {
    fn into_audit_event(self) -> AuditEvent {
        let actor = self.actor.map(|actor| actor.0).unwrap_or_default();
        let metadata = obj! {
            "sequence": self.sequence,
            "boardSlug": self.board_slug,
            "eventType": self.event_type,
            "taskId" ?: self.task_id,
            "runId" ?: self.run_id,
        };
        AuditEvent {
            timestamp: Some(self.created_at),
            kind: "board.event".to_owned(),
            chat_id: actor.get("chatId").and_then(safe_integer),
            message_thread_id: actor.get("messageThreadId").and_then(safe_integer),
            conversation_key: actor.get("conversationKey").and_then(Value::as_str).map(str::to_owned),
            user_id: actor.get("userId").and_then(safe_integer),
            outcome: Some("success".to_owned()),
            metadata: metadata.as_object().cloned(),
            ..AuditEvent::default()
        }
    }
}

fn create_plan(write: &Write, input: &BoardPlanInput, options: &BoardMutationOptions) -> Res<Vec<BoardTaskRecord>> {
    let mut state = write.read()?;
    let key = options.idempotency_key.as_deref();
    if let Some(repeated) = write.find_idempotent_event(key, "board.plan_created")? {
        let ids = payload_ids(&repeated, "taskIds");
        if ids.is_empty() {
            bail!("idempotent board plan is incomplete");
        }
        return ids.iter().map(|id| Ok(clone_task(&state.tasks[find_task(&state.tasks, id)?]))).collect();
    }
    let timestamp = options.timestamp();
    let slugs = input.tasks.iter().map(|task| normalize_board_slug(task.board_slug.as_deref().unwrap_or("main")));
    for slug in unique(slugs.collect::<Res<Vec<_>>>()?) {
        write.require_board(&slug)?;
    }

    let first = state.tasks.len();
    let mut key_to_id: HashMap<&str, String> = HashMap::new();
    for planned in &input.tasks {
        let key = trim(&planned.key);
        let title = redact_secrets(trim(&planned.title));
        if key.is_empty() || title.is_empty() {
            bail!("board plan task requires key and title");
        }
        if key_to_id.contains_key(key) {
            bail!("duplicate board plan key: {key}");
        }
        if planned.status == Some(BoardTaskStatus::Scheduled) && trimmed(planned.scheduled_at.as_deref()).is_none() {
            bail!("scheduled board plan task requires scheduledAt: {key}");
        }
        let task = new_task(&mut state, planned, title, &input.created_by, "board plan actor", &timestamp)?;
        key_to_id.insert(key, task.id.clone());
        state.tasks.push(task);
    }
    for (index, planned) in input.tasks.iter().enumerate() {
        let ids = planned.depends_on.iter().map(|key| match key_to_id.get(trim(key)) {
            Some(id) => Ok(id.clone()),
            None => bail!("unknown board plan dependency: {key}"),
        });
        state.tasks[first + index].dependencies = unique(ids.collect::<Res<Vec<_>>>()?);
    }
    for task in &state.tasks[first..] {
        let Some(parent) = task.parent_task_id.as_deref() else { continue };
        if parent == task.id {
            bail!("board task cannot be its own parent");
        }
        if state.tasks[find_task(&state.tasks, parent)?].board_slug != task.board_slug {
            bail!("board parent and child must belong to the same board");
        }
    }
    let graph: Vec<_> = state.tasks[first..].iter().map(|task| (task.id.clone(), task.dependencies.clone())).collect();
    if let Some(cycle) = find_cycle(&graph) {
        bail!("board dependency cycle rejected: {}", cycle.join(" -> "));
    }
    if let Some(cycle) = find_parent_cycle(&state.tasks) {
        bail!("board parent cycle rejected: {}", cycle.join(" -> "));
    }
    write.store(&state)?;

    let created = &state.tasks[first..];
    let actor = options.actor.as_ref().or(Some(&input.created_by));
    for task in created {
        write.append_event(NewEvent {
            board_slug: &task.board_slug,
            task_id: Some(&task.id),
            run_id: None,
            event_type: "task.created",
            actor,
            payload: obj! { "source": "plan", "status": task.status, "revision": task.revision },
            idempotency_key: None,
            created_at: &timestamp,
        })?;
    }
    write.append_event(NewEvent {
        board_slug: &state.tasks[first].board_slug,
        task_id: None,
        run_id: None,
        event_type: "board.plan_created",
        actor,
        payload: obj! { "taskIds": created.iter().map(|task| task.id.clone()).collect::<Vec<_>>() },
        idempotency_key: key,
        created_at: &timestamp,
    })?;
    Ok(created.iter().map(clone_task).collect())
}
