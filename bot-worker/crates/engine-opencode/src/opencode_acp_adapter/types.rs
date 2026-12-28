//! What the adapter remembers about its processes, turns and sub-agents.
//!
//! `Worker`, `Turn` and `Subagent` are shared and compared by identity. No
//! borrow of their cells lives longer than the statement or block that needs
//! it: events are delivered later, never from inside the adapter's own code.
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use indexmap::{IndexMap, IndexSet};
use tb_engine_api::{AdapterResponse, AdapterUsage, ApprovalHandler, EngineStreamEvent, EventSink, Locale, RunScope, UserMessageInput};
use tb_engine_kit::acp_connection::{AcpConnection, session_capability};
use tb_engine_kit::{ChildProcess, TextTail};
use tb_js::abort::ListenerGuard;
use tb_js::context::Snapshot;
use tb_js::timer::Timer;
use tb_js::{AbortController, Deferred, JsError, Promise, Value, next_turn};
use tb_protocol::approval_mode::ApprovalMode;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::shells::BackgroundShell;

/// `this.chain = this.chain.then(work)`: the work runs in order, never inside
/// the call that added it, so a receiver cannot reenter the adapter.
pub struct Tail(RefCell<Promise<()>>);

impl Default for Tail {
    fn default() -> Self {
        Self(RefCell::new(Promise::resolved(())))
    }
}

impl Tail {
    pub fn then(&self, work: impl Future<Output = ()> + 'static) -> Promise<()> {
        let done = Deferred::new();
        let next = done.promise();
        let previous = self.0.replace(next.clone());
        let queued = !previous.is_settled();
        tokio::task::spawn_local(Snapshot::current().bind(async move {
            let _ = previous.await;
            if queued {
                // As in the original, what another chain has ready goes first.
                next_turn().await;
            }
            work.await;
            done.resolve(());
        }));
        next
    }

    /// Hands an event to its receiver. An observer's error never breaks the
    /// processing of the ACP stream.
    pub fn deliver(&self, handler: EventSink, event: EngineStreamEvent) -> Promise<()> {
        self.then(async move {
            let _ = handler(event).await;
        })
    }

    pub fn current(&self) -> Promise<()> {
        self.0.borrow().clone()
    }

    /// Also waits for what is queued meanwhile.
    pub async fn drained(&self) {
        loop {
            let last = self.current();
            let _ = last.clone().await;
            if self.current().same(&last) {
                return;
            }
        }
    }
}

/// A timer that every update of a turn moves on. Only the deadline changes
/// then; the sleeping task finds the new one when it wakes.
#[derive(Default)]
pub struct Watchdog(RefCell<Option<(Rc<Cell<Instant>>, JoinHandle<()>)>>);

impl Watchdog {
    pub fn arm(&self, ms: u64, expired: impl FnOnce() + 'static) {
        let at = Instant::now() + Duration::from_millis(ms);
        let mut running = self.0.borrow_mut();
        if let Some((deadline, task)) = running.as_ref()
            && !task.is_finished()
        {
            deadline.set(at);
            return;
        }
        let deadline = Rc::new(Cell::new(at));
        let task = tokio::task::spawn_local(Snapshot::current().bind({
            let deadline = deadline.clone();
            async move {
                loop {
                    let at = deadline.get();
                    tokio::time::sleep_until(at).await;
                    if deadline.get() <= at {
                        break;
                    }
                }
                expired();
            }
        }));
        *running = Some((deadline, task));
    }

    pub fn clear(&self) {
        if let Some((_, task)) = self.0.borrow_mut().take() {
            task.abort();
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.clear();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalAction {
    Set,
    Pause,
    Resume,
    Clear,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GoalState {
    pub id: Option<String>,
    pub objective: String,
    pub status: String,
    pub reason: Option<String>,
    pub rounds: Option<f64>,
    pub max_rounds: Option<f64>,
}

pub struct Wake {
    pub text: String,
    pub open_tools: HashSet<String>,
    pub timer: Option<Timer>,
    pub owner: Option<EventSink>,
    pub started_at: i64,
    pub launched_subagents: HashSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentStatus {
    Running,
    Done,
    Error,
    Stopped,
    Unknown,
}

impl SubagentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Error => "error",
            Self::Stopped => "stopped",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChildSessionMeta {
    pub child_session_id: String,
    pub parent_session_id: Option<String>,
    pub parent_tool_call_id: Option<String>,
    pub title: Option<String>,
    pub status: Option<String>,
}

#[derive(Clone)]
pub struct PendingSubagentTool {
    pub tool_call_id: String,
    pub label: Option<String>,
    pub raw_input: Option<Value>,
    pub background: bool,
    pub turn: Option<Rc<Turn>>,
}

/// One child session: a sub-agent of the parent session.
pub struct Subagent {
    pub child_session_id: String,
    pub task_id: String,
    pub root_scope: Option<RunScope>,
    pub parent_subagent_id: Option<String>,
    pub state: RefCell<SubagentState>,
    pub events: Tail,
}

pub struct SubagentState {
    pub scope: RunScope,
    pub parent_tool_call_id: Option<String>,
    pub turn: Option<Rc<Turn>>,
    pub owner: Option<EventSink>,
    pub owner_bound: bool,
    pub source_input_id: Option<String>,
    pub label: String,
    pub has_explicit_label: bool,
    pub background: bool,
    pub detached: bool,
    pub status: SubagentStatus,
    pub closed: bool,
    pub user_stopped: bool,
    pub stopped_launches: Option<IndexSet<String>>,
    pub stopped_without_parent: bool,
    pub pending_resume_ids: IndexSet<String>,
    pub stopping: bool,
    pub activation: u32,
    pub started_at: i64,
    pub updated_at: i64,
    pub finished_at: Option<i64>,
    pub last_child_update_at: i64,
    pub had_tool_call: bool,
    pub emitted_assistant_text: bool,
    pub launch_parent_message_id: Option<String>,
    pub parent_progressed_after_answer: bool,
    pub assistant_progress: String,
    pub progress: Option<String>,
    pub tools: HashMap<String, ToolState>,
    pub finished_tools: IndexSet<String>,
}

impl SubagentState {
    pub fn running(&self) -> bool {
        self.status == SubagentStatus::Running && !self.closed
    }

    pub fn belongs_to(&self, turn: &Rc<Turn>) -> bool {
        self.turn.as_ref().is_some_and(|own| Rc::ptr_eq(own, turn))
    }

    /// The parent went on after this child's last answer, so nothing more is
    /// expected of it.
    pub fn answered(&self) -> bool {
        self.parent_progressed_after_answer && self.emitted_assistant_text && self.tools.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConfigSelect {
    pub id: String,
    pub category: Option<String>,
    pub current_value: Option<String>,
    /// The values on offer.
    pub options: Vec<String>,
}

impl ConfigSelect {
    pub fn offers(&self, value: &str) -> bool {
        self.options.iter().any(|option| option == value)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CapturedAcpDiff {
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolState {
    pub name: String,
    pub title: Option<String>,
    pub raw_input: Option<Value>,
    pub status: String,
    pub emitted_use: bool,
    pub emitted_result: bool,
    pub last_output: Option<String>,
    pub location_path: Option<String>,
    pub diffs: Vec<CapturedAcpDiff>,
}

pub struct Turn {
    pub text: RefCell<String>,
    pub usage: RefCell<Option<AdapterUsage>>,
    pub cost_usd: Cell<Option<f64>>,
    /// Its answer names the cost: what comes later is counted with the next turn.
    pub cost_taken: Cell<bool>,
    pub last_cost_update: RefCell<Option<Promise<()>>>,
    /// The owner has declined an action.
    pub declined: Cell<bool>,
    pub tool_seen: Cell<bool>,
    pub last_parent_message_id: RefCell<Option<String>>,
    pub locale: Option<Locale>,
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
    pub on_engine_event: Option<EventSink>,
    pub on_approval_request: Option<ApprovalHandler>,
    pub approvals: AbortController,
    pub events: Tail,
    pub stop_requested: Cell<bool>,
    pub stop_reason: RefCell<Option<JsError>>,
    pub goal_action: Option<GoalAction>,
    pub goal_objective: Option<String>,
    pub(super) live_goal: super::live_goal::LiveGoal,
    /// OpenCode has answered the request, but the command it asked for is still
    /// running.
    pub command_runs: Cell<bool>,
    pub stop_timer: RefCell<Option<Timer>>,
    pub total_timer: RefCell<Option<Timer>>,
    pub inactivity: Watchdog,
    pub abort_cleanup: RefCell<Option<ListenerGuard>>,
    pub timeouts_disabled: bool,
    pub done: Cell<bool>,
    pub response: Deferred<AdapterResponse>,
}

impl Turn {
    pub fn new(input: &UserMessageInput, goal: Option<(GoalAction, Option<String>)>) -> Self {
        let (goal_action, goal_objective) = goal.unzip();
        Self {
            text: RefCell::default(),
            usage: RefCell::default(),
            cost_usd: Cell::new(None),
            cost_taken: Cell::new(false),
            last_cost_update: RefCell::default(),
            declined: Cell::new(false),
            tool_seen: Cell::new(false),
            last_parent_message_id: RefCell::default(),
            locale: input.locale,
            on_progress: input.on_progress.clone(),
            on_engine_event: input.on_engine_event.clone(),
            on_approval_request: input.on_approval_request.clone(),
            approvals: AbortController::new(),
            events: Tail::default(),
            stop_requested: Cell::new(false),
            stop_reason: RefCell::default(),
            goal_action,
            goal_objective: goal_objective.flatten(),
            live_goal: super::live_goal::LiveGoal::new(
                input.on_live_goal.clone().filter(|_| matches!(goal_action, Some(GoalAction::Set | GoalAction::Resume))),
            ),
            command_runs: Cell::new(false),
            stop_timer: RefCell::default(),
            total_timer: RefCell::default(),
            inactivity: Watchdog::default(),
            abort_cleanup: RefCell::default(),
            timeouts_disabled: input.disable_runtime_timeout,
            done: Cell::new(false),
            response: Deferred::new(),
        }
    }

    /// Whether the user has seen anything of this turn's answer.
    pub fn has_output(&self) -> bool {
        self.tool_seen.get() || !tb_js::string::trim(&self.text.borrow()).is_empty()
    }

    pub fn emit(&self, event: EngineStreamEvent) {
        if let Some(handler) = self.on_engine_event.clone() {
            self.events.deliver(handler, event);
        }
    }
}

/// One `opencode acp` process with the one native session it serves.
pub struct Worker {
    pub child: ChildProcess,
    connection: OnceCell<AcpConnection>,
    /// The `initialize` response; `null` until it arrived.
    pub initialized: RefCell<Value>,
    pub session_id: RefCell<Option<String>>,
    pub workspace_path: String,
    pub approval_mode: ApprovalMode,
    pub launch_key: String,
    pub config_options: RefCell<Vec<ConfigSelect>>,
    pub default_model: RefCell<Option<String>>,
    pub goal: RefCell<Option<GoalState>>,
    /// Whether `goal` is what OpenCode has: not yet for a session of an earlier process.
    pub goal_known: Cell<bool>,
    pub applied_instructions: RefCell<Option<String>>,
    pub announce_session: Cell<bool>,
    /// When this process opened its session.
    pub opened_at: Cell<i64>,
    /// No conversation returns to this session through this process.
    pub released: Cell<bool>,
    pub turn: RefCell<Option<Rc<Turn>>>,
    pub last_turn_handler: RefCell<Option<EventSink>>,
    pub wake: RefCell<Option<Wake>>,
    pub reserved: Cell<bool>,
    /// A cancelled caller can leave a config write in flight on this shared ACP session.
    pub config_drain: RefCell<Option<Promise<()>>>,
    pub tools: RefCell<IndexMap<String, ToolState>>,
    pub finished_tools: RefCell<IndexSet<String>>,
    pub subagents: RefCell<IndexMap<String, Rc<Subagent>>>,
    pub subagent_by_task_id: RefCell<HashMap<String, Rc<Subagent>>>,
    pub subagent_by_parent_tool_id: RefCell<HashMap<String, Rc<Subagent>>>,
    pub pending_subagent_tools: RefCell<IndexMap<String, PendingSubagentTool>>,
    /// The commands of the shell calls that have not returned, by call.
    pub shell_calls: RefCell<HashMap<String, String>>,
    pub shells: RefCell<Vec<Rc<BackgroundShell>>>,
    pub pending_permissions: Cell<u32>,
    /// `(used, size)`
    pub context_usage: Cell<Option<(u64, u64)>>,
    /// The session began in this process, so its cost counts from zero until a
    /// baseline is saved.
    pub fresh_cost_ledger: Cell<bool>,
    pub stderr_tail: RefCell<TextTail>,
    pub last_activity_at: Rc<Cell<i64>>,
    pub removed: Cell<bool>,
    /// Set while the process starts; rejecting it ends the start.
    pub reject_start: RefCell<Option<Deferred<Value>>>,
    pub closing: RefCell<Option<Promise<()>>>,
    pub exited: Cell<bool>,
    pub failure: RefCell<Option<JsError>>,
}

impl Worker {
    pub fn new(child: ChildProcess, workspace: &str, approval_mode: ApprovalMode, launch_key: String, reject_start: Deferred<Value>) -> Self {
        Self {
            child,
            connection: OnceCell::new(),
            initialized: RefCell::new(Value::Null),
            session_id: RefCell::default(),
            workspace_path: workspace.to_owned(),
            approval_mode,
            launch_key,
            config_options: RefCell::default(),
            default_model: RefCell::default(),
            goal: RefCell::default(),
            goal_known: Cell::new(false),
            applied_instructions: RefCell::default(),
            announce_session: Cell::new(false),
            opened_at: Cell::new(0),
            released: Cell::new(false),
            turn: RefCell::default(),
            last_turn_handler: RefCell::default(),
            wake: RefCell::default(),
            reserved: Cell::new(false),
            config_drain: RefCell::default(),
            tools: RefCell::default(),
            finished_tools: RefCell::default(),
            subagents: RefCell::default(),
            subagent_by_task_id: RefCell::default(),
            subagent_by_parent_tool_id: RefCell::default(),
            pending_subagent_tools: RefCell::default(),
            shell_calls: RefCell::default(),
            shells: RefCell::default(),
            pending_permissions: Cell::new(0),
            context_usage: Cell::new(None),
            fresh_cost_ledger: Cell::new(false),
            stderr_tail: RefCell::new(TextTail::new(super::MAX_STDERR_TAIL_CHARS)),
            last_activity_at: Rc::new(Cell::new(tb_js::time::now_ms())),
            removed: Cell::new(false),
            reject_start: RefCell::new(Some(reject_start)),
            closing: RefCell::default(),
            exited: Cell::new(false),
            failure: RefCell::default(),
        }
    }

    pub fn set_connection(&self, connection: AcpConnection) {
        let _ = self.connection.set(connection);
    }

    /// Set right after the worker was made, before anything can use it.
    pub fn connection(&self) -> &AcpConnection {
        self.connection.get().expect("a worker is connected when it is created")
    }

    pub fn session(&self) -> Option<String> {
        self.session_id.borrow().clone().filter(|id| !id.is_empty())
    }

    pub fn is_session(&self, session_id: &str) -> bool {
        self.session_id.borrow().as_deref() == Some(session_id)
    }

    pub fn is_closing(&self) -> bool {
        self.closing.borrow().is_some()
    }

    /// Removed, being closed, or its process is gone.
    pub fn is_gone(&self) -> bool {
        self.removed.get() || self.is_closing() || self.exited.get()
    }

    pub fn is_starting(&self) -> bool {
        self.reject_start.borrow().is_some()
    }

    pub fn is_busy(&self) -> bool {
        self.turn.borrow().is_some() || self.reserved.get()
    }

    pub fn is_current_turn(&self, turn: &Rc<Turn>) -> bool {
        self.turn.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, turn))
    }

    /// `worker.turn && !worker.turn.done ? worker.turn : undefined`
    pub fn active_turn(&self) -> Option<Rc<Turn>> {
        self.turn.borrow().clone().filter(|turn| !turn.done.get())
    }

    /// Whether the agent said in `initialize` that it has this capability of
    /// `agentCapabilities.sessionCapabilities`.
    pub fn session_capability(&self, name: &str) -> bool {
        session_capability(&self.initialized.borrow(), name)
    }

    pub fn tells_child_status(&self) -> bool {
        let initialized = self.initialized.borrow();
        let meta = initialized.pointer("/agentCapabilities/_meta");
        meta.and_then(|meta| meta.get(super::CHILD_SESSION_UPDATES)) == Some(&Value::Bool(true))
    }

    pub fn subagent(&self, child_session_id: &str) -> Option<Rc<Subagent>> {
        self.subagents.borrow().get(child_session_id).cloned()
    }

    /// `[...worker.subagents.values()]`
    pub fn all_subagents(&self) -> Vec<Rc<Subagent>> {
        self.subagents.borrow().values().cloned().collect()
    }

    pub fn has_active_subagents(&self) -> bool {
        self.subagents.borrow().values().any(|sub| sub.state.borrow().running())
    }

    pub fn touch(&self) {
        self.last_activity_at.set(tb_js::time::now_ms());
    }

    pub fn unavailable(&self) -> JsError {
        self.failure.borrow().clone().unwrap_or_else(|| JsError::new("OpenCode ACP worker is no longer available"))
    }
}
