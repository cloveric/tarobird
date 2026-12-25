//! `src/codex/antigravity-scoped-events.ts`: the work of subagents and
//! workflows, streamed from the files `agy` writes about them.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use indexmap::{IndexMap, IndexSet};
use tb_engine_api::{EngineStreamEvent, EventSink, Origin, RunScope, ScopeKind, Scoped, ScopedEvent, TaskStatus, TextEvent, ToolResult, ToolUse};
use tb_js::object_order::entries;
use tb_js::string::{head16, is_uuid, trim};
use tb_js::{Map, Promise, Value, re, timer};

use crate::antigravity_tasks::{
    ParsedWorkflowAgent, SubagentMeta, TranscriptStep, WorkflowChildValidation, antigravity_subagent_task_id, antigravity_workflow_agent_task_id,
    clean_multiline, derive_child_summary, file_names, infer_completion_status, is_background_task_start_notice, is_safe_segment, late_workflow_started_at,
    on_blocking_thread, parse_workflow_log, read_bounded_text, read_parent_messages, read_session_transcript, read_subagent_meta_files, resolve_session_dir,
    resolve_subagent_status, resolve_system_path, result_text, step_key, strip_internal_log_uri_lines, strip_step_timestamps, validate_workflow_child,
};

const MAX_TRACKED_SCOPES: usize = 32;
const MAX_RETIRED_IDS: usize = 512;
const WORKFLOW_MTIME_SKEW_MS: f64 = 2_000.0;
const MAX_TRANSCRIPT_TAIL_BYTES: u64 = 256 * 1024;
const MAX_WORKFLOW_LOG_BYTES: u64 = 256 * 1024;
const MAX_STEP_OUTPUT_BYTES: u64 = 64 * 1024;
const MAX_MONITOR_IDLE_MS: f64 = 30.0 * 60_000.0;
const MAX_EMITTED_KEYS_PER_SCOPE: usize = 512;
const MAX_PENDING_MS: f64 = 30_000.0;
const DEFAULT_POLL_INTERVAL_MS: u64 = 600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Subagent,
    WorkflowAgent,
}

/// What was already emitted of a transcript step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Emitted {
    Thinking(u64),
    ToolUse(u64, usize),
    ToolResult(u64, usize),
    Message(u64),
    FinalPreview,
}

impl Emitted {
    fn step(self) -> Option<f64> {
        match self {
            Self::Thinking(step) | Self::ToolUse(step, _) | Self::ToolResult(step, _) | Self::Message(step) => Some(f64::from_bits(step)),
            Self::FinalPreview => None,
        }
    }
}

struct TrackedChild {
    conversation_id: String,
    scope: RunScope,
    task_id: String,
    emit: EventSink,
    source: Source,
    workflow_task_key: Option<String>,
    workflow_started_at: Option<f64>,
    emitted_keys: RefCell<IndexSet<Emitted>>,
    /// Highest step index whose keys were evicted from `emitted_keys`; those steps count as already emitted.
    evicted_through_step: Cell<f64>,
    /// Last transcript size seen; any growth counts as activity even when it emits nothing.
    transcript_size: Cell<Option<u64>>,
    emitted_assistant_text: Cell<bool>,
    closed: Cell<bool>,
    last_change_at: Cell<f64>,
    last_known_status: Cell<TaskStatus>,
    result_preview: RefCell<Option<String>>,
}

impl TrackedChild {
    /// Whether this is new.
    fn mark(&self, key: Emitted) -> bool {
        let mut keys = self.emitted_keys.borrow_mut();
        if !keys.insert(key) {
            return false;
        }
        // Long runs evict the oldest keys instead of refusing new events; evicted steps stay suppressed via the watermark.
        while keys.len() > MAX_EMITTED_KEYS_PER_SCOPE {
            let Some(oldest) = keys.shift_remove_index(0) else { break };
            if let Some(step) = oldest.step().filter(|step| *step >= 0.0) {
                self.evicted_through_step.set(self.evicted_through_step.get().max(step));
            }
        }
        true
    }
}

struct TrackedWorkflow {
    task_key: String,
    step_index: Option<f64>,
    parent_call_id: Option<String>,
    emit: EventSink,
    closed: Cell<bool>,
    started_at: f64,
    last_change_at: Cell<f64>,
    status: Cell<TaskStatus>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingKind {
    Subagent,
    Workflow,
}

struct PendingDiscovery {
    kind: PendingKind,
    emit: EventSink,
    parent_call_id: Option<String>,
    role: Option<String>,
    type_name: Option<String>,
    created_at: f64,
}

fn is_sensitive_key(key: &str) -> bool {
    re!("(?:secret|token|api[_-]?key|apikey|password|passwd|authorization|cookie|credential)", "i").test(key)
}

fn redact_tool_input(value: &Value, depth: usize, tool_name: &str) -> Value {
    if depth > 4 {
        return "[nested]".into();
    }
    match value {
        Value::String(text) => clean_multiline(text, 2000).into(),
        Value::Array(items) => items.iter().take(20).map(|item| redact_tool_input(item, depth + 1, "")).collect(),
        Value::Object(record) => {
            let mut kept = Map::new();
            for (key, value) in entries(record).into_iter().take(20) {
                let names_recipient = depth == 0 && tool_name == "send_message" && key == "Recipient";
                if names_recipient && value.as_str().is_some_and(|text| is_uuid(trim(text))) {
                    continue;
                }
                let value = if is_sensitive_key(key) { "[redacted]".into() } else { redact_tool_input(value, depth + 1, "") };
                kept.insert(key.to_owned(), value);
            }
            Value::Object(kept)
        }
        value => value.clone(),
    }
}

pub fn format_antigravity_subagent_label(type_name: Option<&str>, role: Option<&str>) -> String {
    let clean = |text: Option<&str>| text.map(trim).filter(|text| !text.is_empty()).map(str::to_owned);
    let label = match (clean(type_name), clean(role)) {
        (Some(kind), Some(role)) if kind.to_lowercase() != role.to_lowercase() => format!("{kind}: {role}"),
        (kind, role) => role.or(kind).unwrap_or_else(|| "Subagent".to_owned()),
    };
    head16(&label, 500).to_owned()
}

pub fn format_antigravity_workflow_agent_label(role: &str, phase: Option<&str>, type_name: Option<&str>) -> String {
    let base = format_antigravity_subagent_label(type_name, Some(role));
    match phase.map(trim).filter(|phase| !phase.is_empty() && *phase != "Workflow") {
        Some(phase) => head16(&format!("{base} · {phase}"), 500).to_owned(),
        None => base,
    }
}

pub fn extract_subagent_conversation_id_from_output(output: Option<&str>) -> Option<String> {
    let found = re!(r#""conversationId"\s*:\s*"([A-Za-z0-9._-]{4,128})""#, "").exec(output?)?;
    Some(found.at(1).to_owned()).filter(|id| is_safe_segment(id))
}

pub fn extract_background_task_key_from_output(output: Option<&str>) -> Option<String> {
    let output = output?;
    let found = re!(r"task id:\s*[^\s/]+\/(task-\d+)", "i").exec(output);
    let found = found.or_else(|| re!(r"\/\.system_generated\/tasks\/(task-\d+)\.log", "i").exec(output))?;
    Some(found.at(1).to_owned())
}

fn is_task_key(text: &str) -> bool {
    re!(r"^task-\d+$", "").test(text)
}

fn task_key_of_log(name: &str) -> Option<&str> {
    name.strip_suffix(".log").filter(|key| is_task_key(key))
}

fn step_index_of(task_key: &str) -> Option<f64> {
    task_key.strip_prefix("task-").and_then(|digits| digits.parse().ok()).filter(|index: &f64| index.is_finite())
}

/// The path of a step's output, as the original writes the number.
fn step_folder(index: f64) -> String {
    tb_js::json::number_text(index)
}

#[derive(Clone)]
pub struct SubagentLaunch {
    pub conversation_id: Option<String>,
    pub role: Option<String>,
    pub type_name: Option<String>,
    pub parent_call_id: Option<String>,
    pub emit: EventSink,
}

pub struct ScopedMonitorOptions {
    pub brain_dir: String,
    pub get_session_id: Rc<dyn Fn() -> Option<String>>,
    pub is_worker_live: Rc<dyn Fn() -> bool>,
    pub poll_interval_ms: Option<u64>,
    /// `Date.now`; tests have their own.
    pub now: Rc<dyn Fn() -> f64>,
}

struct NewScope {
    conversation_id: String,
    label: String,
    task_id: String,
    parent_call_id: Option<String>,
    emit: EventSink,
    source: Source,
    workflow_task_key: Option<String>,
    workflow_started_at: Option<f64>,
}

struct Inner {
    options: ScopedMonitorOptions,
    children: RefCell<IndexMap<String, Rc<TrackedChild>>>,
    workflows: RefCell<IndexMap<String, Rc<TrackedWorkflow>>>,
    retired_children: RefCell<IndexSet<String>>,
    retired_workflows: RefCell<IndexMap<String, TaskStatus>>,
    pending: RefCell<Vec<PendingDiscovery>>,
    baseline_subagent_ids: RefCell<HashSet<String>>,
    baseline_task_keys: RefCell<HashSet<String>>,
    baseline: RefCell<Option<Promise<()>>>,
    timer: RefCell<Option<timer::Timer>>,
    active_poll: RefCell<Option<Promise<()>>>,
    closed: Cell<bool>,
    in_flight: RefCell<Vec<Promise<()>>>,
    poll_interval_ms: u64,
}

/// Tails Antigravity's on-disk child transcripts (`invoke_subagent`) and workflow logs
/// (`run_workflow`) for children spawned by this live worker, emitting standard
/// `type: "scoped"` engine events so TaroBird renders them in the exact same inline
/// `BackgroundTaskGroup` + `BackgroundTaskDock` + `RunDetails` UI as Claude Code.
#[derive(Clone)]
pub struct AntigravityScopedMonitor(Rc<Inner>);

/// What one look at a workflow found.
struct WorkflowReading {
    log: Option<WorkflowLogReading>,
    output: Option<String>,
}

struct WorkflowLogReading {
    mtime_ms: f64,
    has_output: bool,
    /// Only those whose conversation belongs to the workflow.
    agents: Vec<ParsedWorkflowAgent>,
}

impl AntigravityScopedMonitor {
    pub fn new(options: ScopedMonitorOptions) -> Self {
        let poll_interval_ms = options.poll_interval_ms.unwrap_or(DEFAULT_POLL_INTERVAL_MS);
        Self(Rc::new(Inner {
            options,
            children: RefCell::default(),
            workflows: RefCell::default(),
            retired_children: RefCell::default(),
            retired_workflows: RefCell::default(),
            pending: RefCell::default(),
            baseline_subagent_ids: RefCell::default(),
            baseline_task_keys: RefCell::default(),
            baseline: RefCell::default(),
            timer: RefCell::default(),
            active_poll: RefCell::default(),
            closed: Cell::new(false),
            in_flight: RefCell::default(),
            poll_interval_ms,
        }))
    }

    /// Capture pre-existing subagents/workflows once so resumed sessions never retroactively emit old tasks.
    pub fn prepare_baseline(&self) -> Promise<()> {
        let inner = &self.0;
        if inner.closed.get() {
            return Promise::resolved(());
        }
        if let Some(baseline) = inner.baseline.borrow().clone() {
            return baseline;
        }
        let session_dir = (inner.options.get_session_id)().and_then(|id| resolve_session_dir(&inner.options.brain_dir, &id));
        let Some(session_dir) = session_dir else { return Promise::resolved(()) };
        let state = inner.clone();
        let baseline = Promise::start(async move {
            let names = on_blocking_thread(move || {
                let names = |folder| resolve_system_path(&session_dir, &[folder]).map(|path| file_names(&path)).unwrap_or_default();
                (names("subagents"), names("tasks"))
            });
            let (subagents, tasks) = names.await.unwrap_or_default();
            state.baseline_subagent_ids.borrow_mut().extend(subagents.iter().filter_map(|name| name.strip_suffix(".json")).map(str::to_owned));
            state.baseline_task_keys.borrow_mut().extend(tasks.iter().filter_map(|name| task_key_of_log(name)).map(str::to_owned));
            Ok(())
        });
        *inner.baseline.borrow_mut() = Some(baseline.clone());
        baseline
    }

    pub fn track_subagent_launch(&self, input: SubagentLaunch) {
        let inner = &self.0;
        if inner.closed.get() || input.type_name.as_deref().is_some_and(|name| trim(name).to_lowercase() == "swarm") {
            return;
        }
        let Some(session_id) = (inner.options.get_session_id)() else { return };

        let known = input.conversation_id.as_deref().filter(|id| is_safe_segment(id) && id.to_lowercase() != session_id.to_lowercase());
        if let Some(conversation_id) = known {
            inner.remove_pending(PendingKind::Subagent, input.parent_call_id.as_deref());
            inner.open_child_scope(NewScope {
                conversation_id: conversation_id.to_owned(),
                label: format_antigravity_subagent_label(input.type_name.as_deref(), input.role.as_deref()),
                task_id: antigravity_subagent_task_id(&session_id, conversation_id),
                parent_call_id: input.parent_call_id,
                emit: input.emit,
                source: Source::Subagent,
                workflow_task_key: None,
                workflow_started_at: None,
            });
            self.schedule_poll(150);
            return;
        }

        self.prepare_baseline();
        if !inner.is_pending(PendingKind::Subagent, input.parent_call_id.as_deref()) {
            inner.push_pending(PendingDiscovery {
                kind: PendingKind::Subagent,
                emit: input.emit,
                parent_call_id: input.parent_call_id,
                role: input.role,
                type_name: input.type_name,
                created_at: inner.now(),
            });
        }
        self.schedule_poll(200);
    }

    pub fn track_workflow_launch(&self, task_key: Option<&str>, parent_call_id: Option<&str>, emit: EventSink) {
        let inner = &self.0;
        if inner.closed.get() || (inner.options.get_session_id)().is_none() {
            return;
        }
        if let Some(task_key) = task_key.filter(|key| is_task_key(key)) {
            let launched_at = parent_call_id.filter(|id| !id.is_empty()).and_then(|id| {
                let pending = inner.pending.borrow();
                let launches = pending.iter().filter(|entry| entry.kind == PendingKind::Workflow && entry.parent_call_id.as_deref() == Some(id));
                launches.map(|entry| entry.created_at).reduce(f64::min)
            });
            // Without the pending launch record (pruned after 30 s, or the call was first seen
            // already completed) "now" is when run_workflow returned, which can be after the
            // first children were created, so use the same wide margin as a log-derived start.
            let started_at = launched_at.unwrap_or_else(|| late_workflow_started_at(inner.now()));
            self.cancel_pending_workflow(parent_call_id);
            if !inner.workflows.borrow().contains_key(task_key) && !inner.retired_workflows.borrow().contains_key(task_key) {
                inner.add_workflow(task_key, parent_call_id.map(str::to_owned), emit, started_at, inner.now());
            }
            self.schedule_poll(200);
            return;
        }

        self.prepare_baseline();
        if !inner.is_pending(PendingKind::Workflow, parent_call_id) {
            inner.push_pending(PendingDiscovery {
                kind: PendingKind::Workflow,
                emit,
                parent_call_id: parent_call_id.map(str::to_owned),
                role: None,
                type_name: None,
                created_at: inner.now(),
            });
        }
        self.schedule_poll(250);
    }

    /// Remove any pending workflow discovery for a run_workflow call that failed or finished synchronously.
    pub fn cancel_pending_workflow(&self, parent_call_id: Option<&str>) {
        self.0.remove_pending(PendingKind::Workflow, parent_call_id);
    }

    pub fn has_active_scopes(&self) -> bool {
        let inner = &self.0;
        let now = inner.now();
        !inner.closed.get()
            && (inner.children.borrow().values().any(|child| !child.closed.get() && now - child.last_change_at.get() < MAX_MONITOR_IDLE_MS)
                || inner.workflows.borrow().values().any(|workflow| !workflow.closed.get() && now - workflow.last_change_at.get() < MAX_MONITOR_IDLE_MS))
    }

    /// Wait briefly for any pending poll flush; used by tests and clean shutdown.
    pub async fn poll_now(&self) {
        let inner = &self.0;
        loop {
            if inner.closed.get() {
                return;
            }
            let Some(active) = inner.active_poll.borrow().clone() else { break };
            let _ = active.await;
        }
        let _ = self.run_poll().await;
    }

    /// Everything still open ends with `final_status`, `stopped` or `unknown`.
    pub async fn close(&self, final_status: TaskStatus) {
        let inner = &self.0;
        if !inner.closed.replace(true) {
            inner.timer.take();
            inner.pending.borrow_mut().clear();
            for workflow in std::mem::take(&mut *inner.workflows.borrow_mut()).into_values() {
                workflow.closed.set(true);
            }
            let children: Vec<_> = inner.children.borrow().values().cloned().collect();
            for child in children {
                if !child.closed.replace(true) {
                    inner.emit_status(&child, final_status);
                }
            }
            inner.children.borrow_mut().clear();
        }
        let in_flight = inner.in_flight.borrow().clone();
        for delivery in in_flight {
            let _ = delivery.await;
        }
    }

    fn schedule_poll(&self, delay_ms: u64) {
        let inner = &self.0;
        if inner.closed.get() || inner.timer.borrow().is_some() {
            return;
        }
        let weak = Rc::downgrade(inner);
        let timer = timer::set_timeout(delay_ms, move || {
            if let Some(inner) = weak.upgrade() {
                inner.timer.take();
                Self(inner).poll_tick();
            }
        });
        *inner.timer.borrow_mut() = Some(timer);
    }

    /// One poll at a time; `active_poll` is this one until it ends.
    fn run_poll(&self) -> Promise<()> {
        let monitor = self.clone();
        let done = tb_js::Deferred::new();
        let run = done.promise();
        *self.0.active_poll.borrow_mut() = Some(run.clone());
        let ended = run.clone();
        tb_js::spawn(async move {
            monitor.0.serialized_poll().await;
            monitor.0.active_poll.borrow_mut().take_if(|active| active.same(&ended));
            done.resolve(());
        });
        run
    }

    fn poll_tick(&self) {
        if self.0.closed.get() || self.0.active_poll.borrow().is_some() {
            return;
        }
        let (monitor, run) = (self.clone(), self.run_poll());
        tb_js::spawn(async move {
            let _ = run.await;
            if !monitor.0.closed.get() && monitor.0.has_more_work() {
                monitor.schedule_poll(monitor.0.poll_interval_ms);
            }
        });
    }
}

impl Inner {
    fn now(&self) -> f64 {
        (self.options.now)()
    }

    fn is_pending(&self, kind: PendingKind, parent_call_id: Option<&str>) -> bool {
        let Some(id) = parent_call_id.filter(|id| !id.is_empty()) else { return false };
        self.pending.borrow().iter().any(|entry| entry.kind == kind && entry.parent_call_id.as_deref() == Some(id))
    }

    fn push_pending(&self, entry: PendingDiscovery) {
        let mut pending = self.pending.borrow_mut();
        pending.push(entry);
        let excess = pending.len().saturating_sub(MAX_TRACKED_SCOPES);
        pending.drain(..excess);
    }

    fn remove_pending(&self, kind: PendingKind, parent_call_id: Option<&str>) {
        let Some(id) = parent_call_id.filter(|id| !id.is_empty()) else { return };
        self.pending.borrow_mut().retain(|entry| entry.kind != kind || entry.parent_call_id.as_deref() != Some(id));
    }

    fn has_pending(&self, kind: PendingKind) -> bool {
        self.pending.borrow().iter().any(|entry| entry.kind == kind)
    }

    fn add_workflow(&self, task_key: &str, parent_call_id: Option<String>, emit: EventSink, started_at: f64, now: f64) {
        let workflow = TrackedWorkflow {
            task_key: task_key.to_owned(),
            step_index: step_index_of(task_key),
            parent_call_id,
            emit,
            closed: Cell::new(false),
            started_at,
            last_change_at: Cell::new(now),
            status: Cell::new(TaskStatus::Running),
        };
        self.workflows.borrow_mut().insert(task_key.to_owned(), Rc::new(workflow));
    }

    fn retire_child(&self, conversation_id: &str) {
        self.children.borrow_mut().shift_remove(conversation_id);
        let mut retired = self.retired_children.borrow_mut();
        retired.shift_remove(conversation_id);
        retired.insert(conversation_id.to_owned());
        let excess = retired.len().saturating_sub(MAX_RETIRED_IDS);
        retired.drain(..excess);
    }

    fn retire_workflow(&self, task_key: &str, final_status: TaskStatus) {
        self.workflows.borrow_mut().shift_remove(task_key);
        let mut retired = self.retired_workflows.borrow_mut();
        retired.shift_remove(task_key);
        retired.insert(task_key.to_owned(), final_status);
        let excess = retired.len().saturating_sub(MAX_RETIRED_IDS);
        retired.drain(..excess);
    }

    async fn serialized_poll(self: &Rc<Self>) {
        if self.closed.get() {
            return;
        }
        let baseline = self.baseline.borrow().clone();
        if let Some(baseline) = baseline {
            let _ = baseline.await;
        }
        if !self.closed.get() {
            self.poll_once().await;
        }
    }

    fn open_child_scope(self: &Rc<Self>, input: NewScope) {
        let NewScope { conversation_id, label, task_id, parent_call_id, emit, source, workflow_task_key, workflow_started_at } = input;
        if self.children.borrow().contains_key(&conversation_id)
            || self.retired_children.borrow().contains(&conversation_id)
            || self.children.borrow().len() >= MAX_TRACKED_SCOPES
        {
            return;
        }
        let scope = RunScope {
            id: task_id.clone(),
            kind: ScopeKind::Subagent,
            parent_id: None,
            parent_call_id: parent_call_id.filter(|id| !id.is_empty()).map(|id| head16(&id, 512).to_owned()),
            label: Some(head16(&label, 512).to_owned()),
        };
        let child = Rc::new(TrackedChild {
            conversation_id: conversation_id.clone(),
            scope,
            task_id,
            emit,
            source,
            workflow_task_key,
            workflow_started_at,
            emitted_keys: RefCell::default(),
            evicted_through_step: Cell::new(-1.0),
            transcript_size: Cell::new(None),
            emitted_assistant_text: Cell::new(false),
            closed: Cell::new(false),
            last_change_at: Cell::new(self.now()),
            last_known_status: Cell::new(TaskStatus::Running),
            result_preview: RefCell::default(),
        });
        self.children.borrow_mut().insert(conversation_id, child.clone());
        self.emit_status(&child, TaskStatus::Running);
    }

    fn emit_status(self: &Rc<Self>, child: &TrackedChild, status: TaskStatus) {
        self.emit_scoped(child, ScopedEvent::ScopeStatus { status: status.as_str().to_owned(), text: None });
    }

    /// Presentation delivery failure never breaks worker execution.
    fn emit_scoped(self: &Rc<Self>, child: &TrackedChild, event: ScopedEvent) {
        let delivery = (child.emit)(EngineStreamEvent::Scoped(Box::new(Scoped {
            scope: child.scope.clone(),
            root_scope: None,
            origin: Origin::Bound,
            event,
            task_id: Some(child.task_id.clone()),
            detached: true,
            conversation_work: false,
        })));
        if delivery.is_settled() {
            return;
        }
        self.in_flight.borrow_mut().push(delivery.clone());
        let inner: Weak<Self> = Rc::downgrade(self);
        tb_js::spawn(async move {
            let _ = delivery.clone().await;
            if let Some(inner) = inner.upgrade() {
                inner.in_flight.borrow_mut().retain(|entry| !entry.same(&delivery));
            }
        });
    }

    fn has_more_work(&self) -> bool {
        // Prune stale pending discoveries after 30s if no matching files ever appeared.
        let now = self.now();
        self.pending.borrow_mut().retain(|entry| now - entry.created_at <= MAX_PENDING_MS);
        !self.pending.borrow().is_empty()
            || self.workflows.borrow().values().any(|workflow| !workflow.closed.get())
            || self.children.borrow().values().any(|child| !child.closed.get())
    }

    async fn poll_once(self: &Rc<Self>) {
        let brain_dir = &self.options.brain_dir;
        let Some(session_id) = (self.options.get_session_id)() else { return };
        let Some(session_dir) = resolve_session_dir(brain_dir, &session_id) else { return };

        let now = self.now();
        let worker_live = (self.options.is_worker_live)();
        let folder = session_dir.clone();
        let read = on_blocking_thread(move || (read_parent_messages(&folder), read_subagent_meta_files(&folder))).await;
        let Some((messages, metas)) = read.filter(|_| !self.closed.get()) else { return };

        let mut latest_message_by_sender: HashMap<&str, f64> = HashMap::new();
        let mut latest_content_by_sender: HashMap<&str, &str> = HashMap::new();
        let mut completion_by_task_key: HashMap<&str, &str> = HashMap::new();
        for message in &messages {
            let sender = message.sender.as_str();
            if latest_message_by_sender.get(sender).is_none_or(|previous| message.timestamp >= *previous) {
                latest_message_by_sender.insert(sender, message.timestamp);
                let content = trim(&message.content);
                if !content.is_empty() {
                    latest_content_by_sender.insert(sender, content);
                }
            }
            let key = sender.strip_prefix(session_id.as_str()).and_then(|rest| rest.strip_prefix('/'));
            if let Some(key) = key.filter(|key| is_task_key(key)) {
                completion_by_task_key.insert(key, &message.content);
            }
        }

        // 1. Resolve any pending subagent/workflow launches discovered via newly created files.
        self.discover_subagents(&session_id, &metas);
        self.discover_workflows(&session_dir, now).await;

        // 2. Poll tracked workflows to discover parallel child agents and workflow completion.
        let mut latest_workflow_agent: HashMap<String, (ParsedWorkflowAgent, TaskStatus)> = HashMap::new();
        let workflows: Vec<_> = self.workflows.borrow().values().cloned().collect();
        for workflow in workflows {
            if workflow.closed.get() {
                self.retire_workflow(&workflow.task_key, workflow.status.get());
                continue;
            }
            let reading = self.read_workflow(&session_id, &session_dir, &workflow).await;
            if self.closed.get() {
                return;
            }
            let finished = reading.output.as_deref().filter(|output| !trim(output).is_empty() && !is_background_task_start_notice(output));
            let status = if let Some(content) = completion_by_task_key.get(workflow.task_key.as_str()) {
                infer_completion_status(true, content)
            } else if let Some(output) = finished {
                infer_completion_status(true, output)
            } else if reading.log.as_ref().is_some_and(|log| log.has_output) {
                TaskStatus::Done
            } else if worker_live {
                TaskStatus::Running
            } else {
                TaskStatus::Stopped
            };
            workflow.status.set(status);

            if let Some(log) = reading.log {
                workflow.last_change_at.set(workflow.last_change_at.get().max(log.mtime_ms));
                for agent in log.agents {
                    let Some(conversation_id) = agent.conversation_id.clone() else { continue };
                    self.open_child_scope(NewScope {
                        conversation_id: conversation_id.clone(),
                        label: format_antigravity_workflow_agent_label(&agent.role, Some(&agent.phase), agent.type_name.as_deref()),
                        task_id: antigravity_workflow_agent_task_id(&session_id, &workflow.task_key, &agent.key),
                        parent_call_id: workflow.parent_call_id.clone(),
                        emit: workflow.emit.clone(),
                        source: Source::WorkflowAgent,
                        workflow_task_key: Some(workflow.task_key.clone()),
                        workflow_started_at: Some(workflow.started_at),
                    });
                    let child = self.children.borrow().get(&conversation_id).cloned();
                    if let Some(child) = child {
                        child.last_known_status.set(agent.status);
                        if agent.result_preview.as_ref().is_some_and(|preview| !preview.is_empty()) {
                            child.result_preview.borrow_mut().clone_from(&agent.result_preview);
                        }
                    }
                    latest_workflow_agent.insert(conversation_id, (agent, status));
                }
            }

            if status != TaskStatus::Running {
                workflow.closed.set(true);
                self.retire_workflow(&workflow.task_key, status);
            }
        }

        // 3. Stream new transcript steps and check terminal states for every open tracked child.
        let children: Vec<_> = self.children.borrow().values().cloned().collect();
        for child in children {
            if child.closed.get() {
                self.retire_child(&child.conversation_id);
                continue;
            }
            let (brain, parent, id) = (brain_dir.clone(), session_id.clone(), child.conversation_id.clone());
            let workflow_start = (child.source == Source::WorkflowAgent).then_some(child.workflow_started_at);
            let read = on_blocking_thread(move || {
                if let Some(started_at) = workflow_start {
                    match validate_workflow_child(&brain, &parent, Some(&id), started_at, &HashSet::new()) {
                        WorkflowChildValidation::Reject => return Err(()),
                        WorkflowChildValidation::Allow { readable: false } => return Ok(None),
                        WorkflowChildValidation::Allow { readable: true } => {}
                    }
                }
                Ok(read_session_transcript(&brain, &id, MAX_TRANSCRIPT_TAIL_BYTES))
            });
            let read = read.await.unwrap_or(Ok(None));
            if self.closed.get() || child.closed.get() {
                continue;
            }
            let Ok(transcript) = read else {
                self.end_child(&child, TaskStatus::Stopped);
                continue;
            };
            if let Some(transcript) = &transcript
                && child.transcript_size.get().is_none_or(|size| transcript.size > size)
            {
                child.transcript_size.set(Some(transcript.size));
                child.last_change_at.set(now);
            }
            let steps = transcript.map(|transcript| transcript.steps).unwrap_or_default();
            if self.emit_new_transcript_steps(&child, &steps) {
                child.last_change_at.set(now);
            }

            let mut subagent_final_output = None;
            let status = if child.source == Source::Subagent {
                let id = child.conversation_id.as_str();
                // The last file about a conversation is the one that counts.
                let meta = metas.iter().rev().find(|meta| meta.conversation_id == id).cloned().unwrap_or_else(|| SubagentMeta {
                    conversation_id: id.to_owned(),
                    type_name: None,
                    role: None,
                    state: "SUBAGENT_STATE_ALIVE".to_owned(),
                    spawn_step_index: None,
                    mtime_ms: child.last_change_at.get(),
                });
                let summary = derive_child_summary(&steps);
                let status = resolve_subagent_status(&meta, &summary, latest_message_by_sender.get(id).copied(), worker_live);
                subagent_final_output = latest_content_by_sender.get(id).map(|content| (*content).to_owned()).or(summary.output);
                status
            } else {
                let latest = latest_workflow_agent.get(&child.conversation_id);
                let status = latest.map_or(child.last_known_status.get(), |(agent, _)| agent.status);
                let task_key = child.workflow_task_key.as_deref().unwrap_or("");
                let parent = latest.map(|(_, status)| *status);
                let parent = parent.or_else(|| self.workflows.borrow().get(task_key).map(|workflow| workflow.status.get()));
                let parent = parent.or_else(|| self.retired_workflows.borrow().get(task_key).copied()).unwrap_or(TaskStatus::Running);
                match (status, parent) {
                    (TaskStatus::Running, TaskStatus::Error | TaskStatus::Done) => parent,
                    (TaskStatus::Running, TaskStatus::Running) if worker_live => status,
                    (TaskStatus::Running, _) => TaskStatus::Stopped,
                    _ => status,
                }
            };

            if status != TaskStatus::Running {
                // Emit final result preview as assistant_text when child finished via finish() or send_message with no text output.
                let preview = child.result_preview.borrow().clone();
                let preview = preview.or_else(|| subagent_final_output.filter(|_| !child.emitted_assistant_text.get()));
                if status == TaskStatus::Done
                    && let Some(preview) = preview.filter(|preview| !preview.is_empty())
                    && child.emitted_keys.borrow_mut().insert(Emitted::FinalPreview)
                {
                    let text = clean_multiline(&preview, 2000);
                    if !text.is_empty() {
                        child.emitted_assistant_text.set(true);
                        self.emit_scoped(&child, ScopedEvent::AssistantText(TextEvent { text, ..TextEvent::default() }));
                    }
                }
                self.end_child(&child, status);
            } else if now - child.last_change_at.get() > MAX_MONITOR_IDLE_MS {
                self.end_child(&child, TaskStatus::Unknown);
            }
        }

        // Agents can keep streaming without rewriting the parent task log. Check
        // for idle workflows only after this poll has processed those transcripts.
        let workflows: Vec<_> = self.workflows.borrow().values().cloned().collect();
        for workflow in workflows {
            if workflow.closed.get() || now - workflow.last_change_at.get() <= MAX_MONITOR_IDLE_MS {
                continue;
            }
            let has_active_child = self.children.borrow().values().any(|child| {
                !child.closed.get()
                    && child.workflow_task_key.as_deref() == Some(workflow.task_key.as_str())
                    && now - child.last_change_at.get() <= MAX_MONITOR_IDLE_MS
            });
            if !has_active_child {
                workflow.closed.set(true);
                self.retire_workflow(&workflow.task_key, workflow.status.get());
            }
        }
    }

    fn end_child(self: &Rc<Self>, child: &TrackedChild, status: TaskStatus) {
        child.closed.set(true);
        self.emit_status(child, status);
        self.retire_child(&child.conversation_id);
    }

    fn discover_subagents(self: &Rc<Self>, session_id: &str, metas: &[SubagentMeta]) {
        for meta in metas {
            let id = &meta.conversation_id;
            if self.children.borrow().contains_key(id)
                || self.retired_children.borrow().contains(id)
                || self.baseline_subagent_ids.borrow().contains(id)
                || meta.type_name.as_deref().is_some_and(|name| name.to_lowercase() == "swarm")
            {
                continue;
            }
            let matched = {
                let mut pending = self.pending.borrow_mut();
                let same_role = |entry: &PendingDiscovery| match (&entry.role, &meta.role) {
                    (Some(wanted), Some(role)) => wanted.is_empty() || role.is_empty() || wanted.to_lowercase() == role.to_lowercase(),
                    _ => true,
                };
                let is_subagent = |entry: &PendingDiscovery| entry.kind == PendingKind::Subagent;
                let index = pending.iter().position(|entry| is_subagent(entry) && same_role(entry));
                index.or_else(|| pending.iter().position(is_subagent)).map(|index| pending.remove(index))
            };
            let Some(matched) = matched else { continue };
            self.open_child_scope(NewScope {
                conversation_id: id.clone(),
                label: format_antigravity_subagent_label(
                    meta.type_name.as_deref().or(matched.type_name.as_deref()),
                    meta.role.as_deref().or(matched.role.as_deref()),
                ),
                task_id: antigravity_subagent_task_id(session_id, id),
                parent_call_id: matched.parent_call_id,
                emit: matched.emit,
                source: Source::Subagent,
                workflow_task_key: None,
                workflow_started_at: None,
            });
        }
    }

    async fn discover_workflows(self: &Rc<Self>, session_dir: &str, now: f64) {
        if !self.has_pending(PendingKind::Workflow) {
            return;
        }
        let is_known = |key: &str| {
            self.workflows.borrow().contains_key(key) || self.retired_workflows.borrow().contains_key(key) || self.baseline_task_keys.borrow().contains(key)
        };
        let mut known: HashSet<String> = self.baseline_task_keys.borrow().clone();
        known.extend(self.workflows.borrow().keys().chain(self.retired_workflows.borrow().keys()).cloned());
        let folder = session_dir.to_owned();
        let logs = on_blocking_thread(move || {
            let names = resolve_system_path(&folder, &["tasks"]).map(|path| file_names(&path)).unwrap_or_default();
            let new = names.iter().filter_map(|name| Some((name, task_key_of_log(name).filter(|key| !known.contains(*key))?)));
            let logs = new.filter_map(|(name, key)| {
                let preview = read_bounded_text(&resolve_system_path(&folder, &["tasks", name])?, 4096, false)?;
                re!(r"^-\s*\[(?:phase|agent(?::[^\]]+)?)\]", "im").test(&preview.text).then(|| (key.to_owned(), preview.mtime_ms))
            });
            logs.collect::<Vec<_>>()
        });
        for (task_key, mtime_ms) in logs.await.unwrap_or_default() {
            if is_known(&task_key) {
                continue;
            }
            let matched = {
                let mut pending = self.pending.borrow_mut();
                let fits = |entry: &PendingDiscovery| entry.kind == PendingKind::Workflow && mtime_ms >= entry.created_at - WORKFLOW_MTIME_SKEW_MS;
                pending.iter().position(fits).map(|index| pending.remove(index))
            };
            if let Some(PendingDiscovery { parent_call_id, emit, created_at, .. }) = matched {
                self.add_workflow(&task_key, parent_call_id, emit, created_at, now);
            }
        }
    }

    async fn read_workflow(&self, session_id: &str, session_dir: &str, workflow: &TrackedWorkflow) -> WorkflowReading {
        let (brain_dir, session_id, session_dir) = (self.options.brain_dir.clone(), session_id.to_owned(), session_dir.to_owned());
        let (task_key, step_index, started_at) = (workflow.task_key.clone(), workflow.step_index, workflow.started_at);
        let reading = on_blocking_thread(move || {
            let log = resolve_system_path(&session_dir, &["tasks", &format!("{task_key}.log")]);
            let log = log.and_then(|path| read_bounded_text(&path, MAX_WORKFLOW_LOG_BYTES, false)).map(|read| {
                let parsed = parse_workflow_log(&read.text, read.truncated, read.mtime_ms);
                let own = |agent: &ParsedWorkflowAgent| {
                    agent.conversation_id.as_deref().filter(|id| !id.is_empty()).is_some_and(|id| {
                        validate_workflow_child(&brain_dir, &session_id, Some(id), Some(started_at), &HashSet::new()) != WorkflowChildValidation::Reject
                    })
                };
                WorkflowLogReading {
                    mtime_ms: parsed.mtime_ms,
                    has_output: parsed.output.as_ref().is_some_and(|output| !output.is_empty()),
                    agents: parsed.agents.into_iter().filter(own).collect(),
                }
            });
            let output = step_index.and_then(|index| resolve_system_path(&session_dir, &["steps", &step_folder(index), "output.txt"]));
            let output = output.and_then(|path| read_bounded_text(&path, MAX_STEP_OUTPUT_BYTES, false)).map(|read| read.text);
            WorkflowReading { log, output }
        });
        reading.await.unwrap_or(WorkflowReading { log: None, output: None })
    }

    /// Whether anything new was sent.
    fn emit_new_transcript_steps(self: &Rc<Self>, child: &TrackedChild, steps: &[TranscriptStep]) -> bool {
        let mut emitted = false;
        let step_by_index: HashMap<u64, &TranscriptStep> = steps.iter().map(|step| (step_key(step.step_index), step)).collect();
        for step in steps {
            if !step.is_planner() || step.step_index <= child.evicted_through_step.get() {
                continue;
            }
            let key = step_key(step.step_index);
            if let Some(thinking) = step.thinking.as_deref().filter(|text| !text.is_empty())
                && child.mark(Emitted::Thinking(key))
            {
                let text = clean_multiline(thinking, 8000);
                if !text.is_empty() {
                    self.emit_scoped(child, ScopedEvent::Thinking(TextEvent { text, delta: true, session_id: None }));
                    emitted = true;
                }
            }

            for (index, call) in step.tool_calls.iter().enumerate() {
                let tool_use_id = format!("{}:s{}:t{index}", child.scope.id, tb_js::json::number_text(step.step_index));
                let tool_name = head16(&call.name, 128);
                if child.mark(Emitted::ToolUse(key, index)) {
                    self.emit_scoped(
                        child,
                        ScopedEvent::ToolUse(ToolUse {
                            tool_name: tool_name.to_owned(),
                            tool_input: call.args.as_ref().map(|args| redact_tool_input(args, 0, &call.name)),
                            tool_use_id: Some(tool_use_id.clone()),
                            session_id: None,
                        }),
                    );
                    emitted = true;
                }

                let paired = step_by_index.get(&step_key(step.step_index + 1.0 + index as f64));
                let paired = paired.filter(|paired| paired.is_generic() && !matches!(paired.status.as_str(), "RUNNING" | "PENDING"));
                let Some(paired) = paired.filter(|_| child.mark(Emitted::ToolResult(key, index))) else { continue };
                let stripped = strip_internal_log_uri_lines(&strip_step_timestamps(paired.content.as_deref().unwrap_or("")));
                let mut output = Some(clean_multiline(&stripped, 6000)).filter(|output| !output.is_empty());
                let says = |pattern: tb_js::Regex| output.as_deref().is_some_and(|output| pattern.test(output));
                if call.name == "send_message" && says(re!(r#"^Message sent to\s+"?[0-9a-f-]{8,}"?\.?$"#, "i")) {
                    output = Some("Message sent.".to_owned());
                } else if call.name == "finish"
                    && let Some(result) = call.arg("result")
                    && (output.is_none() || says(re!(r"^Task is complete\.", "i")))
                {
                    let cleaned = clean_multiline(&result_text(result, true), 6000);
                    if !cleaned.is_empty() {
                        output = Some(cleaned);
                    }
                }
                self.emit_scoped(
                    child,
                    ScopedEvent::ToolResult(ToolResult {
                        tool_name: Some(tool_name.to_owned()),
                        tool_use_id: Some(tool_use_id),
                        output,
                        is_error: Some(paired.failed()),
                        ..ToolResult::default()
                    }),
                );
                emitted = true;
            }

            if let Some(content) = step.content.as_deref().filter(|content| !trim(content).is_empty())
                && child.mark(Emitted::Message(key))
            {
                let text = clean_multiline(content, 8000);
                if !text.is_empty() {
                    child.emitted_assistant_text.set(true);
                    self.emit_scoped(child, ScopedEvent::AssistantText(TextEvent { text, ..TextEvent::default() }));
                    emitted = true;
                }
            }
        }
        emitted
    }
}
