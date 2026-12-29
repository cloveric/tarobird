//! What the adapter remembers about turns, goals and sub-agents.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use indexmap::IndexMap;
use tb_engine_api::{
    AdapterResponse, AdapterUsage, ApprovalHandler, EngineStreamEvent, EventSink, RunScope, TaskStatus, ThreadGoal, ThreadGoalResponse, UserMessageInput,
};
use tb_js::abort::ListenerGuard;
use tb_js::promise::Chain;
use tb_js::timer::Timer;
use tb_js::{AbortController, AbortSignal, Deferred, Promise, Res, Value};
use tokio::time::Instant;

use super::configuration::DeepSeekHarnessModelSelection;
use super::parse::{ToolCall, Usage, abort_error, aggregate_usage};
use crate::shared_text::SharedText;

/// Which kind of run a native turn belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Owner {
    Foreground,
    Goal,
    /// The Harness itself, about a job that ended after its turn or for a goal the App did not set.
    Background,
}

/// One run's right to the native turns it started. Outlives the run itself, so
/// background work can still be reported to where it came from.
pub(super) struct Claim {
    pub owner: Owner,
    pub id: String,
    pub on_engine_event: Option<EventSink>,
    pub on_approval_request: Option<ApprovalHandler>,
    pub workspace: String,
}

impl Claim {
    fn new(owner: Owner, on_engine_event: Option<EventSink>, on_approval_request: Option<ApprovalHandler>, workspace: &str) -> Rc<Self> {
        Rc::new(Self { owner, id: tb_js::hash::uuid(), on_engine_event, on_approval_request, workspace: workspace.to_owned() })
    }
}

/// Who owns the native turns of one session.
#[derive(Default)]
pub(super) struct Routing {
    pub open_turn: Option<i64>,
    pub owners: HashMap<i64, Owner>,
    pub claims: HashMap<i64, Rc<Claim>>,
    /// Turns whose start no run has taken yet.
    pub pending_starts: HashSet<i64>,
    /// Turns whose first input named their owner.
    pub origins: HashSet<i64>,
}

/// `turn:step`
pub(super) type Step = (i64, i64);

/// How much of one assistant message has been shown.
pub(super) struct Shown {
    pub attempt_id: Rc<str>,
    pub text: RefCell<SharedText>,
    pub reasoning: RefCell<SharedText>,
    pub complete: Cell<bool>,
}

impl Shown {
    pub fn started(attempt_id: Rc<str>) -> Rc<Self> {
        Rc::new(Self { attempt_id, text: RefCell::default(), reasoning: RefCell::default(), complete: Cell::new(false) })
    }

    pub fn finished(text: &str, reasoning: &str) -> Rc<Self> {
        Rc::new(Self {
            attempt_id: "".into(),
            text: RefCell::new(SharedText::new(text)),
            reasoning: RefCell::new(SharedText::new(reasoning)),
            complete: Cell::new(true),
        })
    }
}

/// What a run or a sub-agent has shown, and the calls it made.
#[derive(Default)]
pub(super) struct Transcript {
    pub prefixes: RefCell<HashMap<Step, Rc<Shown>>>,
    pub chunked: RefCell<HashSet<Step>>,
    pub reasoning_chunked: RefCell<HashSet<Step>>,
    /// In the order they were made.
    pub calls: RefCell<IndexMap<String, Rc<ToolCall>>>,
}

impl Transcript {
    pub fn shown(&self, step: Step) -> Option<Rc<Shown>> {
        self.prefixes.borrow().get(&step).cloned()
    }

    /// The presentation of an attempt, new when another one was shown before.
    /// `None` when the message is complete.
    pub fn attempt(&self, step: Step, attempt_id: &Rc<str>) -> Option<Rc<Shown>> {
        if let Some(shown) = self.shown(step) {
            if shown.complete.get() {
                return None;
            }
            if shown.attempt_id == *attempt_id {
                return Some(shown);
            }
        }
        let shown = Shown::started(attempt_id.clone());
        self.prefixes.borrow_mut().insert(step, shown.clone());
        Some(shown)
    }

    pub fn call(&self, call_id: Option<&str>) -> Option<Rc<ToolCall>> {
        self.calls.borrow().get(call_id?).cloned()
    }

    pub fn clear(&self) {
        let dropped = (self.prefixes.take(), self.chunked.take(), self.reasoning_chunked.take(), self.calls.take());
        drop(dropped);
    }
}

pub(super) type TimerSlot = RefCell<Option<Timer>>;

/// `clearTimeout(slot); slot = undefined`
pub(super) fn clear(slot: &TimerSlot) {
    drop(slot.take());
}

/// One user message on its way through the harness.
pub(super) struct PendingTurn {
    pub claim: Rc<Claim>,
    pub session_id: String,
    pub input: UserMessageInput,
    pub workspace: String,
    pub result: Deferred<AdapterResponse>,
    pub abort: AbortController,
    pub transcript: Transcript,
    /// Sequence number of the `user/message` event that carries this prompt's own request id.
    pub history_input_seq: Cell<Option<i64>>,
    /// Sequence number of the last `turn/end` of a turn this prompt owned.
    pub history_turn_end_seq: Cell<Option<i64>>,
    pub text: RefCell<String>,
    pub final_text: RefCell<Option<String>>,
    pub emitted_session: Cell<bool>,
    pub input_seen: Cell<bool>,
    pub turns_started: Cell<i64>,
    /// Whether any native turn of this prompt has ended.
    pub ended_a_turn: Cell<bool>,
    pub active_turns: RefCell<HashSet<i64>>,
    /// The model the harness confirmed for this turn.
    pub pricing_model: Option<DeepSeekHarnessModelSelection>,
    pub usage_by_step: RefCell<IndexMap<Step, Usage>>,
    pub outstanding_calls: RefCell<HashSet<String>>,
    pub office_timers: RefCell<HashMap<String, Timer>>,
    /// Approvals the App is waiting for, per tool call.
    pub office_waits: RefCell<HashMap<String, Rc<Cell<usize>>>>,
    pub live_jobs: RefCell<HashSet<String>>,
    pub live_subagents: RefCell<HashSet<String>>,
    pub needs_background_review: Cell<bool>,
    pub background_lost: Cell<bool>,
    pub saw_background: Cell<bool>,
    pub awaiting_review: Cell<bool>,
    pub settling: Cell<bool>,
    pub settled: Cell<bool>,
    pub prompt_admission: RefCell<Option<Promise<Value>>>,
    pub cancellation: RefCell<Option<Promise<()>>>,
    pub settle_timer: TimerSlot,
    pub agent_error_timer: TimerSlot,
    pub background_timer: TimerSlot,
    pub hard_timeout: TimerSlot,
    pub inactivity_timeout: TimerSlot,
    pub abort_listener: RefCell<Option<ListenerGuard>>,
    pub last_activity: Cell<Instant>,
}

impl PendingTurn {
    pub fn usage(&self) -> Option<AdapterUsage> {
        aggregate_usage(self.usage_by_step.borrow().values(), self.pricing_model.as_ref())
    }

    pub fn new(session_id: &str, input: UserMessageInput, workspace: String, pricing_model: Option<DeepSeekHarnessModelSelection>) -> Self {
        Self {
            claim: Claim::new(Owner::Foreground, input.on_engine_event.clone(), input.on_approval_request.clone(), &workspace),
            session_id: session_id.to_owned(),
            input,
            workspace,
            result: Deferred::new(),
            abort: AbortController::new(),
            transcript: Transcript::default(),
            history_input_seq: Cell::new(None),
            history_turn_end_seq: Cell::new(None),
            text: RefCell::default(),
            final_text: RefCell::default(),
            emitted_session: Cell::new(false),
            input_seen: Cell::new(false),
            turns_started: Cell::new(0),
            ended_a_turn: Cell::new(false),
            active_turns: RefCell::default(),
            pricing_model,
            usage_by_step: RefCell::default(),
            outstanding_calls: RefCell::default(),
            office_timers: RefCell::default(),
            office_waits: RefCell::default(),
            live_jobs: RefCell::default(),
            live_subagents: RefCell::default(),
            needs_background_review: Cell::new(false),
            background_lost: Cell::new(false),
            saw_background: Cell::new(false),
            awaiting_review: Cell::new(false),
            settling: Cell::new(false),
            settled: Cell::new(false),
            prompt_admission: RefCell::default(),
            cancellation: RefCell::default(),
            settle_timer: RefCell::default(),
            agent_error_timer: RefCell::default(),
            background_timer: RefCell::default(),
            hard_timeout: RefCell::default(),
            inactivity_timeout: RefCell::default(),
            abort_listener: RefCell::default(),
            last_activity: Cell::new(Instant::now()),
        }
    }

    pub fn is_aborted(&self) -> bool {
        self.abort.signal().is_aborted()
    }

    pub fn has_active_turns(&self) -> bool {
        !self.active_turns.borrow().is_empty()
    }

    pub fn has_live_background(&self) -> bool {
        !self.live_jobs.borrow().is_empty() || !self.live_subagents.borrow().is_empty()
    }

    /// Background work was seen, all of it is over and no native turn runs.
    pub fn is_only_waiting_for_review(&self) -> bool {
        self.saw_background.get() && !self.has_live_background() && self.ended_a_turn.get() && !self.has_active_turns()
    }

    /// Adds to the reply so far and reports all of it.
    pub fn show(&self, text: &str, continues: bool) {
        let mut shown = self.text.take();
        if !continues && !shown.is_empty() {
            shown.push('\n');
        }
        shown.push_str(text);
        // Nothing stays borrowed while the receiver runs.
        if let Some(on_progress) = &self.input.on_progress {
            on_progress(&shown);
        }
        self.text.replace(shown);
    }

    /// `waitForPendingOperation`
    pub async fn wait_for<T: Clone + 'static>(&self, operation: Promise<T>) -> Res<T> {
        wait_for_operation_or_abort(operation, &self.abort.signal()).await
    }
}

/// Someone who follows a goal until it ends.
pub(super) struct GoalWatcher {
    pub source_message_id: Option<String>,
    pub claim: Rc<Claim>,
    pub session_id: String,
    pub workspace: String,
    pub goal_id: RefCell<Option<String>>,
    pub on_approval_request: Option<ApprovalHandler>,
    pub result: Deferred<ThreadGoalResponse>,
    pub latest_goal: RefCell<Option<ThreadGoal>>,
    pub settled: Cell<bool>,
    pub abort: AbortController,
    pub abort_listener: RefCell<Option<ListenerGuard>>,
    pub poll_timer: TimerSlot,
    /// Consecutive failed fallback reads of an unbounded goal.
    pub poll_failures: Cell<u32>,
    pub final_turn_timer: TimerSlot,
    pub active_turns: RefCell<HashSet<i64>>,
    pub final_text: RefCell<Option<String>>,
    pub transcript: Transcript,
}

impl GoalWatcher {
    pub fn new(owner: Owner, session_id: &str, workspace: String, on_engine_event: Option<EventSink>, on_approval_request: Option<ApprovalHandler>) -> Self {
        Self {
            source_message_id: None,
            claim: Claim::new(owner, on_engine_event, on_approval_request.clone(), &workspace),
            session_id: session_id.to_owned(),
            workspace,
            goal_id: RefCell::default(),
            on_approval_request,
            result: Deferred::new(),
            latest_goal: RefCell::default(),
            settled: Cell::new(false),
            abort: AbortController::new(),
            abort_listener: RefCell::default(),
            poll_timer: RefCell::default(),
            poll_failures: Cell::new(0),
            final_turn_timer: RefCell::default(),
            active_turns: RefCell::default(),
            final_text: RefCell::default(),
            transcript: Transcript::default(),
        }
    }

    pub fn follows(&self, goal_id: &str) -> bool {
        self.goal_id.borrow().as_deref() == Some(goal_id)
    }
}

/// What the Harness does in turns it starts by itself.
pub(super) struct BackgroundTurn {
    pub watcher: Rc<GoalWatcher>,
    pub scope: RunScope,
    /// A job that ended after the turn that started it, or the goal whose rounds follow one another.
    pub task_id: String,
    pub label: String,
    pub status: RefCell<String>,
    /// The rounds go on.
    pub goal_active: Cell<bool>,
    pub started_at: i64,
    /// The run that started the job or set the goal. Its receiver gets the answer.
    pub origin: Rc<Claim>,
}

/// A goal the model set or resumed, and the claim of the turn it did so in.
pub(super) struct ModelGoal {
    pub id: String,
    pub label: String,
    pub origin: Rc<Claim>,
}

/// The run a native turn belongs to.
#[derive(Clone)]
pub(super) enum Target {
    Turn(Rc<PendingTurn>),
    Goal(Rc<GoalWatcher>),
}

impl Target {
    pub fn session_id(&self) -> &str {
        match self {
            Self::Turn(pending) => &pending.session_id,
            Self::Goal(watcher) => &watcher.session_id,
        }
    }

    pub fn transcript(&self) -> &Transcript {
        match self {
            Self::Turn(pending) => &pending.transcript,
            Self::Goal(watcher) => &watcher.transcript,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SubagentMode {
    Continuable,
    OneShot,
    External,
    Unknown,
}

impl SubagentMode {
    pub fn of(name: Option<&str>) -> Self {
        match name {
            Some("continuable") => Self::Continuable,
            Some("one-shot") => Self::OneShot,
            Some("external") => Self::External,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Continuable => "continuable",
            Self::OneShot => "one-shot",
            Self::External => "external",
            Self::Unknown => "unknown",
        }
    }
}

pub(super) struct Subagent {
    pub child_id: String,
    pub parent_session_id: String,
    pub root_session_id: String,
    pub parent_subagent_id: Option<String>,
    pub name: String,
    pub label: String,
    pub mode: SubagentMode,
    pub started_at: f64,
    /// Counts from 1; a message to a finished sub-agent starts the next run.
    pub activation: Cell<u32>,
    pub scope: RefCell<RunScope>,
    pub root_scope: RefCell<Option<RunScope>>,
    pub owner: RefCell<Option<Rc<Claim>>>,
    pub owner_bound: Cell<bool>,
    pub status: Cell<TaskStatus>,
    pub updated_at: Cell<i64>,
    pub finished_at: Cell<Option<i64>>,
    pub progress: RefCell<Option<String>>,
    pub final_text: RefCell<Option<String>>,
    pub result_emitted: Cell<bool>,
    pub closed: Cell<bool>,
    pub session_removed: Cell<bool>,
    pub removal_timer: TimerSlot,
    /// Events reach the owner in the order they were made.
    pub emissions: Chain,
    pub transcript: Transcript,
}

impl Subagent {
    pub fn is_running(&self) -> bool {
        self.status.get() == TaskStatus::Running
    }

    pub fn owner(&self) -> Option<Rc<Claim>> {
        self.owner.borrow().clone()
    }

    pub fn title(&self) -> &str {
        [&self.label, &self.name].into_iter().find(|text| !text.is_empty()).map_or("", String::as_str)
    }

    /// `rootScope ?? scope`
    pub fn outermost_scope(&self) -> RunScope {
        self.root_scope.borrow().clone().unwrap_or_else(|| self.scope.borrow().clone())
    }
}

/// A `subagent` tool call whose sub-agent has not appeared yet.
pub(super) struct SubagentCall {
    pub call_id: String,
    pub name: Option<String>,
    pub label: Option<String>,
}

/// Names for tasks that mean nothing outside this adapter.
#[derive(Default)]
pub(super) struct TaskTokens {
    pub by_token: HashMap<String, String>,
    pub by_task: HashMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct GoalBudget {
    pub goal_id: String,
    pub token_budget: Option<f64>,
}

/// Waits for work that goes on by itself, but no longer than until the abort.
pub(super) async fn wait_for_operation_or_abort<T: Clone + 'static>(operation: Promise<T>, signal: &AbortSignal) -> Res<T> {
    if signal.is_aborted() {
        return Err(abort_error());
    }
    if let Some(result) = operation.peek() {
        return result;
    }
    tokio::select! {
        biased;
        _ = signal.cancelled() => Err(abort_error()),
        result = operation => result,
    }
}

/// Hands an event over. The receiver sees it even when the run was stopped.
pub(super) fn deliver(sink: Option<&EventSink>, event: EngineStreamEvent) -> Option<Promise<()>> {
    sink.map(|sink| sink(event))
}
