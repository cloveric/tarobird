//! `src/codex/claude-native-control.ts`
//!
//! Host-originated Claude Code stream-json controls on one worker process.
//!
//! Verified against Claude Code 2.1.307 (bundled schema plus isolated probes,
//! docs/client/claude-native-control-2026-10-23.md): `system/init.capabilities`,
//! `command_lifecycle` for uuid-stamped user messages, `interrupt`,
//! `cancel_async_message`, `stop_task`, `task_started` / `task_updated` /
//! `task_notification` and the `background_tasks_changed` level signal.
//! Every caller gates on an advertised capability; nothing is inferred from a
//! version string. This module never writes user text.
//!
//! Claude Code 2.1.309 additionally advertises `interrupt_send_now_v1` (an
//! `interrupt` with `send_now:true` and a `message_uuid` answers
//! `send_now: delivering|stopped|nothing_waiting`; a CLI without it treats the
//! same request as a plain Stop) and `request_marker_lists_v1` (the uuids a
//! model request carries, on `system/status "requesting"` and on reply frames),
//! both verified with isolated 2.1.309 probes.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};

use indexmap::{IndexMap, IndexSet};
use tb_engine_api::TaskStatus;
use tb_js::json::{Map, ValueExt};
use tb_js::string::head16;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{Deferred, JsError, Promise, Value, obj, re};

use crate::clock::now_ms;

pub const CLAUDE_INTERRUPT_RECEIPT: &str = "interrupt_receipt_v1";
pub const CLAUDE_MESSAGE_LIFECYCLE: &str = "msg_lifecycle_v1";
pub const CLAUDE_INTERRUPT_SEND_NOW: &str = "interrupt_send_now_v1";
pub const CLAUDE_REQUEST_MARKER_LISTS: &str = "request_marker_lists_v1";
/// `get_usage` with `detached` is answered apart from the input: later messages and interrupts do not wait for it.
pub const CLAUDE_USAGE_DETACHED: &str = "get_usage_detached_v1";

const REQUEST_PREFIX: &str = "tarobot-ctl-";
const MAX_TRACKED_COMMANDS: usize = 256;
/// Live (written, queued or started) commands are never forgotten below this:
/// the soft bound only sheds settled history.
const HARD_MAX_TRACKED_COMMANDS: usize = 1024;
const MAX_TRACKED_TASKS: usize = 512;
/// Matches the shared snapshot bound; the host trims live plus ended to it.
const MAX_ENDED_TASKS: usize = 128;

/// The answer time of a control request without a bound of its own.
pub const CONTROL_ACK_TIMEOUT_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudeCommandState {
    Written,
    Queued,
    Started,
    Completed,
    Cancelled,
    Discarded,
    Refused,
}

impl ClaudeCommandState {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "queued" => Self::Queued,
            "started" => Self::Started,
            "completed" => Self::Completed,
            "cancelled" => Self::Cancelled,
            "discarded" => Self::Discarded,
            "refused" => Self::Refused,
            _ => return None,
        })
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Discarded | Self::Refused)
    }
}

pub fn is_terminal_command_state(state: Option<ClaudeCommandState>) -> bool {
    state.is_some_and(ClaudeCommandState::is_terminal)
}

/// A native task of this worker. `background: false` is a blocking call of
/// the running turn (a foreground subagent or a long foreground shell).
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeNativeTask {
    pub task_id: String,
    /// `bash`, `agent`, `workflow`, `monitor` or `other`.
    pub kind: &'static str,
    pub description: String,
    pub subagent_type: Option<String>,
    pub tool_use_id: Option<String>,
    pub parent_task_id: Option<String>,
    pub background: bool,
    /// `pending`, `running` or `paused` while it is live.
    pub status: &'static str,
    /// How it ended; `None` while it is live.
    pub ended: Option<TaskStatus>,
    pub started_at: i64,
    pub updated_at: i64,
    /// `task_progress.summary`: the CLI's own one-line status, when it sends one.
    pub progress: Option<String>,
}

fn ended_status(status: &str) -> TaskStatus {
    match status {
        "completed" => TaskStatus::Done,
        "failed" => TaskStatus::Error,
        "killed" | "stopped" => TaskStatus::Stopped,
        _ => TaskStatus::Unknown,
    }
}

pub const CONTROL_ERROR: &str = "ClaudeControlError";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlFailure {
    Rejected,
    Timeout,
    Closed,
}

fn control_error(subtype: &str, message: impl Into<String>, kind: ControlFailure) -> JsError {
    JsError::class(&[CONTROL_ERROR], message).with_data(kind).with("subtype", subtype)
}

/// Whether Claude itself answered the request with an error.
pub fn is_rejected_control(error: &JsError) -> bool {
    error.is(CONTROL_ERROR) && error.data::<ControlFailure>() == Some(&ControlFailure::Rejected)
}

struct PendingRequest {
    subtype: String,
    answer: Deferred<Value>,
    _timer: Timer,
}

struct Waiter<T> {
    id: u64,
    accept: Box<dyn Fn(&T) -> bool>,
    done: Deferred<Option<T>>,
    timer: RefCell<Option<Timer>>,
}

type Waiters<T> = RefCell<IndexMap<String, Vec<Rc<Waiter<T>>>>>;

fn task_kind(task_type: Option<&Value>) -> &'static str {
    match task_type.and_then(Value::as_str) {
        Some("local_bash") => "bash",
        Some(kind) if re!("_agent$|teammate").test(kind) => "agent",
        Some("local_workflow") => "workflow",
        Some(kind) if kind.starts_with("monitor") => "monitor",
        _ => "other",
    }
}

fn text(frame: &Value, key: &str, max: usize) -> Option<String> {
    frame.str_prop(key).filter(|value| !value.is_empty()).map(|value| head16(value, max).to_owned())
}

type Write = Box<dyn Fn(Value)>;
type OnCommand = Box<dyn Fn(&str, ClaudeCommandState)>;

struct Inner {
    write: Write,
    on_command: Option<OnCommand>,
    sequence: Cell<u64>,
    waiter_sequence: Cell<u64>,
    requests: RefCell<IndexMap<String, PendingRequest>>,
    commands: RefCell<IndexMap<String, ClaudeCommandState>>,
    command_waiters: Waiters<ClaudeCommandState>,
    tasks: RefCell<IndexMap<String, ClaudeNativeTask>>,
    ended: RefCell<IndexMap<String, ClaudeNativeTask>>,
    task_waiters: Waiters<String>,
    /// Undefined until the first `background_tasks_changed`; then REPLACE semantics.
    live_background: RefCell<Option<HashSet<String>>>,
    capabilities: RefCell<HashSet<String>>,
    closed_with: RefCell<Option<JsError>>,
}

#[derive(Clone)]
pub struct ClaudeNativeControl(Rc<Inner>);

impl ClaudeNativeControl {
    pub fn new(write: impl Fn(Value) + 'static, on_command: Option<OnCommand>) -> Self {
        Self(Rc::new(Inner {
            write: Box::new(write),
            on_command,
            sequence: Cell::new(0),
            waiter_sequence: Cell::new(0),
            requests: RefCell::default(),
            commands: RefCell::default(),
            command_waiters: RefCell::default(),
            tasks: RefCell::default(),
            ended: RefCell::default(),
            task_waiters: RefCell::default(),
            live_background: RefCell::default(),
            capabilities: RefCell::default(),
            closed_with: RefCell::default(),
        }))
    }

    pub fn has(&self, capability: &str) -> bool {
        self.0.capabilities.borrow().contains(capability)
    }

    pub fn closed(&self) -> bool {
        self.0.closed_with.borrow().is_some()
    }

    /// Sends one control request and resolves with its success payload, an
    /// object. The request is written before this returns.
    pub fn request(&self, subtype: &str, fields: Map<String, Value>, timeout_ms: u64) -> Promise<Value> {
        if let Some(closed) = &*self.0.closed_with.borrow() {
            return Promise::rejected(control_error(subtype, closed.message(), ControlFailure::Closed));
        }
        let sequence = self.0.sequence.get() + 1;
        self.0.sequence.set(sequence);
        let request_id = format!("{REQUEST_PREFIX}{sequence}");
        let answer = Deferred::new();
        let timer = {
            let (inner, id, subtype) = (Rc::downgrade(&self.0), request_id.clone(), subtype.to_owned());
            set_timeout(timeout_ms, move || {
                let Some(pending) = inner.upgrade().and_then(|inner| inner.requests.borrow_mut().shift_remove(&id)) else { return };
                pending.answer.reject(control_error(&subtype, format!("Claude {subtype} was not acknowledged"), ControlFailure::Timeout));
            })
        };
        self.0.requests.borrow_mut().insert(request_id.clone(), PendingRequest { subtype: subtype.to_owned(), answer: answer.clone(), _timer: timer });
        let mut request = fields;
        request.insert("subtype".to_owned(), subtype.into());
        (self.0.write)(obj! { "type": "control_request", "request_id": request_id, "request": request });
        answer.promise()
    }

    /// Registers a uuid this host wrote, before its first lifecycle frame.
    pub fn track(&self, uuid: &str) {
        self.0.commands.borrow_mut().insert(uuid.to_owned(), ClaudeCommandState::Written);
        loop {
            let oldest = {
                let mut commands = self.0.commands.borrow_mut();
                if commands.len() <= MAX_TRACKED_COMMANDS {
                    break;
                }
                // Only settled history is shed: every written, queued or started command
                // stays attributable. Past the hard bound the oldest one goes as a last resort.
                let settled = commands.values().position(|state| state.is_terminal());
                let Some(index) = settled.or((commands.len() > HARD_MAX_TRACKED_COMMANDS).then_some(0)) else { break };
                commands.shift_remove_index(index)
            };
            if let Some((oldest, _)) = oldest {
                settle_waiters(&self.0.command_waiters, &oldest, None);
            }
        }
    }

    /// Whether one more uuid fits the soft bound without growing past it (new
    /// native input is refused rather than admitted beyond it).
    pub fn can_track(&self) -> bool {
        let commands = self.0.commands.borrow();
        commands.len() < MAX_TRACKED_COMMANDS || commands.values().any(|state| state.is_terminal())
    }

    pub fn command_state(&self, uuid: &str) -> Option<ClaudeCommandState> {
        self.0.commands.borrow().get(uuid).copied()
    }

    /// Resolves with the first state in `states` (or a terminal one), or `None` on timeout/close.
    pub fn wait_for_command(&self, uuid: &str, states: &'static [ClaudeCommandState], timeout_ms: u64) -> Promise<Option<ClaudeCommandState>> {
        let accept = move |state: &ClaudeCommandState| states.contains(state) || state.is_terminal();
        let current = self.command_state(uuid);
        match current {
            Some(state) if accept(&state) => Promise::resolved(Some(state)),
            None => Promise::resolved(None),
            Some(_) if self.closed() => Promise::resolved(None),
            Some(_) => wait(&self.0, |inner| &inner.command_waiters, uuid, timeout_ms, Box::new(accept)),
        }
    }

    pub fn forget(&self, uuid: &str) {
        self.0.commands.borrow_mut().shift_remove(uuid);
    }

    pub fn list_tasks(&self) -> Vec<ClaudeNativeTask> {
        self.0.tasks.borrow().values().cloned().collect()
    }

    /// The most recent tasks that ended on this process, oldest first.
    pub fn ended_tasks(&self) -> Vec<ClaudeNativeTask> {
        self.0.ended.borrow().values().cloned().collect()
    }

    pub fn task(&self, task_id: &str) -> Option<ClaudeNativeTask> {
        self.0.tasks.borrow().get(task_id).cloned()
    }

    /// Resolves with the terminal status once the task has ended, or `None` on timeout/close.
    pub fn wait_for_task_end(&self, task_id: &str, timeout_ms: u64) -> Promise<Option<String>> {
        if !self.0.tasks.borrow().contains_key(task_id) || self.closed() {
            return Promise::resolved(None);
        }
        wait(&self.0, |inner| &inner.task_waiters, task_id, timeout_ms, Box::new(|_| true))
    }

    /// Consumes this host's control responses and lifecycle frames (true), and
    /// observes task frames without consuming them (false).
    pub fn handle(&self, frame: &Value) -> bool {
        match frame.str_prop("type") {
            Some("control_response") => return self.handle_response(frame),
            Some("command_lifecycle") => {
                self.handle_lifecycle(frame);
                return true;
            }
            Some("system") => {}
            _ => return false,
        }
        match frame.str_prop("subtype") {
            Some("init") => {
                // Each init states the process's contract; a frame without it grants nothing.
                let capabilities = frame.arr_prop("capabilities").into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
                *self.0.capabilities.borrow_mut() = capabilities;
            }
            Some("task_started") => self.task_started(frame),
            Some("task_updated") => self.task_updated(frame),
            Some("task_progress") => self.task_progress(frame),
            Some("task_notification") => {
                if let Some(task_id) = frame.str_prop("task_id") {
                    self.task_ended(task_id, frame.str_prop("status").unwrap_or("unknown"));
                }
            }
            Some("background_tasks_changed") => self.background_level(frame),
            _ => {}
        }
        false
    }

    pub fn close(&self, error: &JsError) {
        if self.closed() {
            return;
        }
        *self.0.closed_with.borrow_mut() = Some(error.clone());
        let requests = std::mem::take(&mut *self.0.requests.borrow_mut());
        for pending in requests.into_values() {
            pending.answer.reject(control_error(&pending.subtype, error.message(), ControlFailure::Closed));
        }
        settle_all(&self.0.command_waiters);
        settle_all(&self.0.task_waiters);
        self.0.tasks.borrow_mut().clear();
        self.0.ended.borrow_mut().clear();
        *self.0.live_background.borrow_mut() = None;
    }

    fn handle_response(&self, frame: &Value) -> bool {
        let Some(response) = frame.prop("response") else { return false };
        let Some(request_id) = response.str_prop("request_id").filter(|id| id.starts_with(REQUEST_PREFIX)) else { return false };
        // A late response to a request that already timed out is still ours.
        let Some(pending) = self.0.requests.borrow_mut().shift_remove(request_id) else { return true };
        if response.str_prop("subtype") == Some("success") {
            let payload = response.prop("response").filter(|payload| payload.is_object()).cloned();
            pending.answer.resolve(payload.unwrap_or_else(|| Value::Object(Map::new())));
        } else {
            let message = response.str_prop("error").map_or_else(|| format!("Claude rejected {}", pending.subtype), |error| head16(error, 500).to_owned());
            pending.answer.reject(control_error(&pending.subtype, message, ControlFailure::Rejected));
        }
        true
    }

    fn handle_lifecycle(&self, frame: &Value) {
        let state = frame.str_prop("state").and_then(ClaudeCommandState::from_name);
        let (Some(uuid), Some(state)) = (frame.str_prop("command_uuid").filter(|uuid| !uuid.is_empty()), state) else { return };
        {
            let mut commands = self.0.commands.borrow_mut();
            // Only uuids this host wrote are tracked; other clients' and internal commands are ignored.
            let Some(current) = commands.get_mut(uuid) else { return };
            // Exactly one terminal state per worker process; a repeated 'queued'
            // (requeue after interrupt) may follow 'started' but never a terminal.
            if current.is_terminal() {
                return;
            }
            *current = state;
        }
        if let Some(on_command) = &self.0.on_command {
            on_command(uuid, state);
        }
        settle_waiters(&self.0.command_waiters, uuid, Some(state));
    }

    fn task_started(&self, frame: &Value) {
        let Some(task_id) = text(frame, "task_id", 200) else { return };
        {
            let mut tasks = self.0.tasks.borrow_mut();
            let previous = tasks.get(&task_id);
            if previous.is_none() && tasks.len() >= MAX_TRACKED_TASKS {
                return;
            }
            let live = self.0.live_background.borrow().as_ref().is_some_and(|live| live.contains(&task_id));
            let now = now_ms();
            let task = ClaudeNativeTask {
                kind: match (frame.prop("task_type"), previous) {
                    (None, Some(previous)) => previous.kind,
                    (task_type, _) => task_kind(task_type),
                },
                description: text(frame, "description", 500).or_else(|| previous.map(|task| task.description.clone())).unwrap_or_default(),
                subagent_type: text(frame, "subagent_type", 120).or_else(|| previous.and_then(|task| task.subagent_type.clone())),
                tool_use_id: text(frame, "tool_use_id", 200).or_else(|| previous.and_then(|task| task.tool_use_id.clone())),
                parent_task_id: text(frame, "parent_task_id", 200),
                background: frame.bool_prop("is_backgrounded") == Some(true) || previous.is_some_and(|task| task.background) || live,
                status: "running",
                ended: None,
                started_at: previous.map_or(now, |task| task.started_at),
                updated_at: now,
                progress: previous.and_then(|task| task.progress.clone()),
                task_id: task_id.clone(),
            };
            tasks.insert(task_id.clone(), task);
        }
        self.0.ended.borrow_mut().shift_remove(&task_id);
    }

    fn task_progress(&self, frame: &Value) {
        let mut tasks = self.0.tasks.borrow_mut();
        let Some(task) = text(frame, "task_id", 200).and_then(|id| tasks.get_mut(&id)) else { return };
        task.updated_at = now_ms();
        if let Some(summary) = text(frame, "summary", 300) {
            task.progress = Some(summary);
        }
    }

    fn task_updated(&self, frame: &Value) {
        let (Some(task_id), Some(patch)) = (text(frame, "task_id", 200), frame.prop("patch")) else { return };
        if !patch.is_object() {
            return;
        }
        let status = patch.str_prop("status");
        if let Some(status @ ("completed" | "failed" | "killed")) = status {
            self.task_ended(&task_id, status);
            return;
        }
        let mut tasks = self.0.tasks.borrow_mut();
        let Some(task) = tasks.get_mut(&task_id) else { return };
        task.updated_at = now_ms();
        match status {
            Some("pending") => task.status = "pending",
            Some("running") => task.status = "running",
            Some("paused") => task.status = "paused",
            _ => {}
        }
        if patch.bool_prop("is_backgrounded") == Some(true) {
            task.background = true;
        }
        if let Some(description) = text(patch, "description", 500) {
            task.description = description;
        }
    }

    fn background_level(&self, frame: &Value) {
        let Some(items) = frame.arr_prop("tasks") else { return };
        let mut level = HashSet::new();
        let missing: Vec<String> = {
            let mut tasks = self.0.tasks.borrow_mut();
            for entry in items {
                let Some(task_id) = text(entry, "task_id", 200).filter(|_| level.len() < MAX_TRACKED_TASKS) else { continue };
                level.insert(task_id.clone());
                if let Some(task) = tasks.get_mut(&task_id) {
                    task.background = true;
                    continue;
                }
                if tasks.len() >= MAX_TRACKED_TASKS || self.0.ended.borrow().contains_key(&task_id) {
                    continue;
                }
                let now = now_ms();
                let task = ClaudeNativeTask {
                    kind: task_kind(entry.prop("task_type")),
                    description: text(entry, "description", 500).unwrap_or_default(),
                    subagent_type: text(entry, "subagent_type", 120),
                    tool_use_id: None,
                    parent_task_id: text(entry, "parent_task_id", 200),
                    background: true,
                    status: "running",
                    ended: None,
                    started_at: now,
                    updated_at: now,
                    progress: None,
                    task_id: task_id.clone(),
                };
                tasks.insert(task_id, task);
            }
            tasks.values().filter(|task| task.background && !level.contains(&task.task_id)).map(|task| task.task_id.clone()).collect()
        };
        // REPLACE: a background task missing from the level has ended even if its
        // edge bookend was missed. Foreground tasks are not part of this level.
        for task_id in missing {
            self.task_ended(&task_id, "ended");
        }
        *self.0.live_background.borrow_mut() = Some(level);
    }

    fn task_ended(&self, task_id: &str, status: &str) {
        let end = ended_status(status);
        let task = self.0.tasks.borrow_mut().shift_remove(task_id);
        {
            let mut ended = self.0.ended.borrow_mut();
            if let Some(task) = task {
                ended.insert(task_id.to_owned(), ClaudeNativeTask { ended: Some(end), updated_at: now_ms(), ..task });
                while ended.len() > MAX_ENDED_TASKS {
                    ended.shift_remove_index(0);
                }
            } else if let Some(known) = ended.get_mut(task_id)
                && known.ended == Some(TaskStatus::Unknown)
                && end != TaskStatus::Unknown
            {
                // The level can drop a task before its own bookend names the outcome.
                known.ended = Some(end);
                known.updated_at = now_ms();
            }
        }
        if let Some(live) = &mut *self.0.live_background.borrow_mut() {
            live.remove(task_id);
        }
        settle_waiters(&self.0.task_waiters, task_id, Some(status.to_owned()));
    }
}

fn wait<T: Clone + 'static>(
    inner: &Rc<Inner>,
    registry: fn(&Inner) -> &Waiters<T>,
    key: &str,
    timeout_ms: u64,
    accept: Box<dyn Fn(&T) -> bool>,
) -> Promise<Option<T>> {
    let id = inner.waiter_sequence.get() + 1;
    inner.waiter_sequence.set(id);
    let waiter = Rc::new(Waiter { id, accept, done: Deferred::new(), timer: RefCell::default() });
    registry(inner).borrow_mut().entry(key.to_owned()).or_default().push(waiter.clone());
    let promise = waiter.done.promise();
    let (weak, key): (Weak<Inner>, String) = (Rc::downgrade(inner), key.to_owned());
    let timer = set_timeout(timeout_ms, move || {
        if let Some(inner) = weak.upgrade() {
            finish_waiter(registry(&inner), &key, id, None);
        }
    });
    *waiter.timer.borrow_mut() = Some(timer);
    promise
}

fn finish_waiter<T: Clone + 'static>(registry: &Waiters<T>, key: &str, id: u64, value: Option<T>) {
    let waiter = {
        let mut registry = registry.borrow_mut();
        let Some(waiters) = registry.get_mut(key) else { return };
        let Some(index) = waiters.iter().position(|waiter| waiter.id == id) else { return };
        let waiter = waiters.remove(index);
        if waiters.is_empty() {
            registry.shift_remove(key);
        }
        waiter
    };
    waiter.timer.borrow_mut().take();
    waiter.done.resolve(value);
}

fn settle_waiters<T: Clone + 'static>(registry: &Waiters<T>, key: &str, value: Option<T>) {
    let waiters = registry.borrow().get(key).cloned().unwrap_or_default();
    for waiter in waiters {
        if value.as_ref().is_none_or(|value| (waiter.accept)(value)) {
            finish_waiter(registry, key, waiter.id, value.clone());
        }
    }
}

fn settle_all<T: Clone + 'static>(registry: &Waiters<T>) {
    let keys: IndexSet<String> = registry.borrow().keys().cloned().collect();
    for key in keys {
        settle_waiters(registry, &key, None);
    }
}
