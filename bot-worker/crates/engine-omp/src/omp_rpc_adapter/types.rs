//! What the adapter remembers about a process and about a turn.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use indexmap::IndexMap;
use tb_engine_api::{
    AdapterResponse, AdapterUsage, AppPlatformTools, ApprovalHandler, EventSink, GoalStatus, RunScope, SpeedTier, SteeringApplication, TaskStatus, ThreadGoal,
    ThreadGoalResponse, UserMessageInput,
};
use tb_engine_kit::engine_children::EngineChildren;
use tb_js::abort::ListenerGuard;
use tb_js::json::ValueExt;
use tb_js::timer::Timer;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value};
use tokio::time::Instant;

use super::wire::PriorEntries;
use crate::omp_bridge_host::{OmpBridgeConnection, OmpBridgeEndpoint};
use crate::omp_rpc_client::OmpRpcClient;

pub struct SubagentRecord {
    pub subagent_id: String,
    pub index: Option<f64>,
    pub agent: Option<String>,
    pub scope: RunScope,
    pub label: String,
    pub status: TaskStatus,
    pub started_at: i64,
    pub updated_at: i64,
    pub progress: Option<String>,
}

pub struct GoalWatcher {
    pub source_message_id: Option<String>,
    pub abort_scope: AbortController,
    pub on_engine_event: Option<EventSink>,
    pub on_approval_request: Option<ApprovalHandler>,
    pub done: Deferred<ThreadGoalResponse>,
    pub settled: Cell<bool>,
    /// Frames before the goal was set or resumed are about an earlier one.
    pub started: Cell<bool>,
    /// Outer `None`: not known yet. Inner `None`: there is no goal.
    pub goal: RefCell<Option<Option<ThreadGoal>>>,
    /// Why the last answer of the model failed.
    pub failure: RefCell<Option<String>>,
    pub abort_listener: RefCell<Option<ListenerGuard>>,
    /// Input for the goal's own run that omp has not taken yet.
    pub pending_steers: RefCell<Vec<Rc<PendingSteer>>>,
}

impl GoalWatcher {
    pub fn is_active(&self) -> bool {
        self.goal.borrow().as_ref().and_then(Option::as_ref).is_some_and(|goal| goal.status == GoalStatus::Active)
    }

    /// `left` says why omp never took the input that still waits.
    pub fn finish(&self, result: Res<ThreadGoalResponse>, left: &str) {
        self.abort_scope.abort();
        drop(self.abort_listener.take());
        drop_pending_steers(&self.pending_steers, left, None);
        self.done.settle(result);
    }
}

/// The run ends without the messages that OMP accepted but did not use.
/// `reason` is `stopped`, `turn_failed`, `not_started` or `engine_exit`.
pub fn drop_pending_steers(steers: &RefCell<Vec<Rc<PendingSteer>>>, reason: &str, live: Option<bool>) {
    let steers = steers.borrow().clone();
    for steer in steers.iter().filter(|steer| steer.confirmed.get()) {
        if !steer.settled.get() {
            steer.dropped(reason, live);
        }
    }
}

type OnOutcome = Rc<dyn Fn(SteeringApplication, Option<bool>)>;

pub struct PendingSteer {
    pub text: String,
    pub on_outcome: Option<OnOutcome>,
    pub confirmed: Cell<bool>,
    pub settled: Cell<bool>,
    pub applied_from_stream: Cell<bool>,
}

impl PendingSteer {
    pub fn new(text: String, on_outcome: Option<OnOutcome>) -> Rc<Self> {
        Rc::new(Self { text, on_outcome, confirmed: Cell::new(false), settled: Cell::new(false), applied_from_stream: Cell::new(false) })
    }

    /// `live` says whether the report comes while the turn still runs.
    pub fn applied(&self, live: bool) {
        self.settled.set(true);
        if let Some(report) = &self.on_outcome {
            report(SteeringApplication::Applied { via: "fold".to_owned() }, Some(live));
        }
    }

    pub fn dropped(&self, reason: &str, live: Option<bool>) {
        self.settled.set(true);
        if let Some(report) = &self.on_outcome {
            report(SteeringApplication::Dropped { reason: reason.to_owned() }, live);
        }
    }
}

/// A user message that OMP announced with `message_start`.
#[derive(Clone)]
pub struct UserMessageStart {
    pub id: Option<String>,
    pub message: Rc<Value>,
}

#[derive(Clone, Default)]
pub enum UserEvent {
    #[default]
    NotSeen,
    Seen(UserMessageStart),
    /// It cannot be told which entry belongs to this turn.
    Unclear,
}

/// The end of the history before the prompt was sent, to find its entry later.
pub struct HistoryInput {
    pub previous_leaf: Option<String>,
    pub prior: PriorEntries,
    pub user_event: RefCell<UserEvent>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MainMessageStart {
    Observed,
    Ambiguous,
}

/// Stops the turn when it was silent for too long. One timer serves many
/// events: they only move the deadline.
#[derive(Default)]
pub struct Inactivity {
    pub deadline: Cell<Option<Instant>>,
    pub timer: RefCell<Option<Timer>>,
}

/// What a finished `prompt` reported in its `prompt_result`.
pub struct PromptResult(pub Value);

impl PromptResult {
    pub fn status(&self) -> &str {
        self.0.str_prop("status").unwrap_or_default()
    }

    pub fn session_settled(&self) -> bool {
        self.0.prop("sessionSettled").is_some_and(ValueExt::truthy)
    }
}

pub struct ActiveOmpTurn {
    pub prompt_id: Option<String>,
    pub prompt_text: String,
    pub manual_compaction: bool,
    pub native_speed_command: bool,
    pub input: UserMessageInput,
    pub had_live_split: Cell<bool>,
    pub text: RefCell<String>,
    pub segment_text: RefCell<String>,
    pub final_text: RefCell<Option<String>>,
    pub segment_final_text: RefCell<Option<String>>,
    pub command_outputs: RefCell<Vec<String>>,
    pub usage: RefCell<Option<AdapterUsage>>,
    pub settled: Cell<bool>,
    pub finalizing: Cell<bool>,
    pub aborting: Cell<bool>,
    pub prompt_result: RefCell<Option<Rc<PromptResult>>>,
    pub pending_steers: RefCell<Vec<Rc<PendingSteer>>>,
    pub user_message_starts: RefCell<Vec<UserMessageStart>>,
    pub main_message_start: Cell<Option<MainMessageStart>>,
    pub compaction: RefCell<Option<Compaction>>,
    pub human_waits: Cell<u32>,
    pub timed_out: RefCell<Option<String>>,
    pub inactivity: Inactivity,
    pub cancel_timer: RefCell<Option<Timer>>,
    pub abort_scope: AbortController,
    pub abort_listener: RefCell<Option<ListenerGuard>>,
    pub session_publication: RefCell<Option<Promise<()>>>,
    pub history_input: Option<HistoryInput>,
    pub done: Deferred<AdapterResponse>,
}

impl ActiveOmpTurn {
    pub fn new(input: UserMessageInput) -> Self {
        Self {
            prompt_id: None,
            prompt_text: String::new(),
            manual_compaction: false,
            native_speed_command: false,
            input,
            had_live_split: Cell::new(false),
            text: RefCell::default(),
            segment_text: RefCell::default(),
            final_text: RefCell::default(),
            segment_final_text: RefCell::default(),
            command_outputs: RefCell::default(),
            usage: RefCell::default(),
            settled: Cell::new(false),
            finalizing: Cell::new(false),
            aborting: Cell::new(false),
            prompt_result: RefCell::default(),
            pending_steers: RefCell::default(),
            user_message_starts: RefCell::default(),
            main_message_start: Cell::new(None),
            compaction: RefCell::default(),
            human_waits: Cell::new(0),
            timed_out: RefCell::default(),
            inactivity: Inactivity::default(),
            cancel_timer: RefCell::default(),
            abort_scope: AbortController::new(),
            abort_listener: RefCell::default(),
            session_publication: RefCell::default(),
            history_input: None,
            done: Deferred::new(),
        }
    }

    pub fn is_over(&self) -> bool {
        self.settled.get() || self.finalizing.get() || self.aborting.get()
    }

    pub fn clear_timers(&self) {
        self.inactivity.deadline.set(None);
        let timers = (self.inactivity.timer.take(), self.cancel_timer.take());
        drop(timers);
    }

    fn cleanup_abort(&self) {
        self.clear_timers();
        drop(self.abort_listener.take());
    }

    pub fn resolve(&self, response: AdapterResponse) {
        self.cleanup_abort();
        self.done.resolve(response);
    }

    pub fn reject(&self, error: JsError) {
        self.cleanup_abort();
        self.done.reject(error);
    }

    pub fn joined_command_output(&self) -> String {
        tb_js::string::trim(&self.command_outputs.borrow().join("\n")).to_owned()
    }

    /// What the answer consists of from here on starts anew.
    pub fn start_segment(&self) {
        self.had_live_split.set(true);
        self.segment_text.borrow_mut().clear();
        *self.segment_final_text.borrow_mut() = None;
    }
}

#[derive(Clone)]
pub struct Compaction {
    pub id: String,
    pub started_at: i64,
}

pub struct BtwWaiter {
    /// Settles with an `OmpBtwRecord`.
    pub done: Deferred<Value>,
    pub on_delta: Rc<dyn Fn(&str)>,
}

pub struct OmpWorker {
    pub session_key: String,
    pub session_dir: String,
    pub cwd: String,
    pub workspace_identity: String,
    /// Exact `--add-dir` folders this process was started with.
    pub extra_workspaces: Vec<String>,
    /// Started with `OMP_GOAL_CONFIG`.
    pub pursues_goals: bool,
    /// Message turns that hold this worker, from acquisition on. `active_turn` is only set later.
    pub message_turns: Cell<u32>,
    pub client: OmpRpcClient,
    pub children: EngineChildren,
    pub endpoint: Option<OmpBridgeEndpoint>,
    pub gate: Cell<Option<bool>>,
    pub bridge_host_tools: RefCell<Option<Vec<String>>>,
    /// `OmpSessionState`
    pub state: RefCell<Rc<Value>>,
    /// Provider and model id.
    pub initial_model: RefCell<Option<(String, String)>>,
    pub initial_thinking_level: RefCell<Option<String>>,
    pub active_speed_tier: Cell<Option<SpeedTier>>,
    pub launch_speed_pending: Cell<bool>,
    pub builtin_commands: RefCell<Option<HashSet<String>>>,
    pub startup_commands: RefCell<Option<Promise<()>>>,
    pub terminal_commands: RefCell<Option<Promise<Vec<String>>>>,
    pub applied_model_override: Cell<bool>,
    pub applied_effort_override: Cell<bool>,
    pub subagents: RefCell<IndexMap<String, SubagentRecord>>,
    pub pending_btw_operations: Cell<u32>,
    pub active_btw: RefCell<IndexMap<String, BtwWaiter>>,
    pub buffered_btw_deltas: RefCell<IndexMap<String, Vec<String>>>,
    pub completed_btw: RefCell<IndexMap<String, Value>>,
    pub host_tool_calls: RefCell<IndexMap<String, Rc<AbortController>>>,
    pub pending_ui: RefCell<IndexMap<String, Rc<AbortController>>>,
    pub registered_host_tools_key: RefCell<Option<String>>,
    pub active_app_tools: RefCell<Option<AppPlatformTools>>,
    pub active_turn: RefCell<Option<Rc<ActiveOmpTurn>>>,
    pub goal_watcher: RefCell<Option<Rc<GoalWatcher>>>,
    /// A compaction that runs outside a turn.
    pub compaction: RefCell<Option<Compaction>>,
    pub last_used_at: Cell<i64>,
    pub closed: Cell<bool>,
}

pub type Worker = Rc<OmpWorker>;

impl OmpWorker {
    pub fn touch(&self) {
        self.last_used_at.set(tb_js::time::now_ms());
    }

    pub fn is_live(&self) -> bool {
        !self.closed.get() && self.client.alive()
    }

    pub fn model_accepts_images(&self) -> bool {
        self.state().prop("model").and_then(|model| model.arr_prop("input")).is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("image")))
    }

    /// The goal that OMP works on, unless the run also answers a message.
    pub fn steerable_goal(&self) -> Option<Rc<GoalWatcher>> {
        let watcher = self.unsettled_watcher().filter(|_| self.is_live() && self.active_turn().is_none())?;
        let has_goal = matches!(&*watcher.goal.borrow(), Some(Some(_)));
        has_goal.then_some(watcher)
    }

    pub fn state(&self) -> Rc<Value> {
        self.state.borrow().clone()
    }

    pub fn set_state(&self, state: Rc<Value>) {
        *self.state.borrow_mut() = state;
    }

    /// The bridge once the extension has connected.
    pub fn bridge(&self) -> Option<OmpBridgeConnection> {
        self.endpoint.as_ref()?.connection().peek()?.ok()
    }

    pub fn has_open_bridge(&self) -> bool {
        self.bridge().is_some_and(|bridge| bridge.is_open())
    }

    pub fn active_turn(&self) -> Option<Rc<ActiveOmpTurn>> {
        self.active_turn.borrow().clone()
    }

    pub fn unsettled_turn(&self) -> Option<Rc<ActiveOmpTurn>> {
        self.active_turn().filter(|turn| !turn.settled.get())
    }

    /// Frees the worker, unless another turn has taken it over.
    pub fn release_turn(&self, turn: &Rc<ActiveOmpTurn>) {
        let held = self.active_turn.borrow().as_ref().is_some_and(|active| Rc::ptr_eq(active, turn));
        if held {
            self.active_turn.take();
        }
    }

    pub fn unsettled_watcher(&self) -> Option<Rc<GoalWatcher>> {
        self.goal_watcher.borrow().clone().filter(|watcher| !watcher.settled.get())
    }

    /// Takes the watcher out, unless another one has replaced it.
    pub fn release_watcher(&self, watcher: &Rc<GoalWatcher>) {
        let held = self.goal_watcher.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, watcher));
        if held {
            self.goal_watcher.take();
        }
    }

    pub fn goal_abort_signal(&self) -> Option<AbortSignal> {
        self.unsettled_watcher().map(|watcher| watcher.abort_scope.signal())
    }

    pub fn has_pending_aside(&self) -> bool {
        self.pending_btw_operations.get() > 0
    }

    pub fn has_pending_ui(&self) -> bool {
        !self.pending_ui.borrow().is_empty()
    }

    pub fn has_running_subagent(&self) -> bool {
        self.subagents.borrow().values().any(|subagent| subagent.status == TaskStatus::Running)
    }

    pub fn has_builtin_command(&self, name: &str) -> Option<bool> {
        self.builtin_commands.borrow().as_ref().map(|commands| commands.contains(name))
    }

    /// `commands` is `OmpSlashCommand[]`.
    pub fn set_builtin_commands(&self, commands: Option<&Vec<Value>>) {
        let builtin = commands.into_iter().flatten().filter(|command| command.str_prop("source") == Some("builtin"));
        let names = builtin.filter_map(|command| command.str_prop("name")).map(str::to_lowercase).collect();
        *self.builtin_commands.borrow_mut() = Some(names);
    }

    /// Takes a dialog out; `false` when it was already settled elsewhere.
    pub fn take_pending_ui(&self, id: &str, owner: &Rc<AbortController>) -> bool {
        let mut pending = self.pending_ui.borrow_mut();
        if pending.get(id).is_some_and(|current| Rc::ptr_eq(current, owner)) {
            pending.shift_remove(id);
            return true;
        }
        false
    }
}
