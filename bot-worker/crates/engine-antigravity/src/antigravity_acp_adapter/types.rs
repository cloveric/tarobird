//! The state of the adapter: one worker per live `agy acp` process, its turn
//! and the tools it runs.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use indexmap::{IndexMap, IndexSet};
use tb_engine_api::{AdapterResponse, AdapterUsage, ApprovalHandler, Effort, EventSink, Locale};
use tb_engine_kit::acp_connection::{AcpConnection, session_capability};
use tb_engine_kit::child::exec_fn;
use tb_engine_kit::engine_children::EngineChildren;
use tb_engine_kit::process_tree::KillOptions;
use tb_engine_kit::{ChildProcess, TextTail};
use tb_js::abort::ListenerGuard;
use tb_js::timer::Timer;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Value};
use tb_protocol::approval_mode::ApprovalMode;
use tokio::time::Instant;

use crate::antigravity_scoped_events::AntigravityScopedMonitor;
use crate::antigravity_swarm::{AcpSwarmState, SwarmBoardFileCache};
use crate::fields::{EventChain, Field, TimerSlot};

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    pub approval_mode: ApprovalMode,
    pub legacy_turn_approval: bool,
    pub model: Option<String>,
    pub effort: Option<Effort>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConfigSelect {
    pub id: String,
    pub category: Option<String>,
    pub current_value: Option<String>,
    /// The values of the options.
    pub options: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct CapturedAcpDiff {
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

impl ToolStatus {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "pending" => Self::Pending,
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
    pub fn is_open(self) -> bool {
        matches!(self, Self::Pending | Self::InProgress)
    }
}

pub struct ToolState {
    pub id: String,
    /// Opaque handle shown to the App instead of the native call id.
    pub token: String,
    pub name: String,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub worker_name: Option<String>,
    pub raw_input: Option<Rc<Value>>,
    pub status: ToolStatus,
    pub started_at: f64,
    pub updated_at: f64,
    /// The turn that started this call; `None` when it began while idle.
    pub turn: Option<Rc<Turn>>,
    /// The model moved on (a later model call or the turn ended) while this call still runs.
    pub background: bool,
    pub emitted_use: bool,
    pub emitted_result: bool,
    pub emitted_permission: bool,
    /// Internal Antigravity `brain/<sessionId>/task.md` artifact surfaced as TodoWrite plan.
    pub is_task_artifact: bool,
    pub last_diff_new_text: Option<String>,
    pub last_output: Option<String>,
    /// Fallback file path observed in tool locations when a diff item omits path.
    pub location_path: Option<String>,
    /// Latest ACP diff receipts captured before tool completion.
    pub diffs: Option<Vec<CapturedAcpDiff>>,
}

impl ToolState {
    /// `tool.name || tool.title || ""`
    pub fn shown_name(&self) -> &str {
        if self.name.is_empty() { self.title.as_deref().unwrap_or_default() } else { &self.name }
    }

    pub fn is_background_work(&self) -> bool {
        self.background && self.status.is_open()
    }

    pub fn started_by(&self, turn: &Rc<Turn>) -> bool {
        self.turn.as_ref().is_some_and(|owner| Rc::ptr_eq(owner, turn))
    }
}

pub type PromptOutcome = Result<Value, JsError>;

#[derive(Clone)]
pub enum Admission {
    Admitted,
    Refused(JsError),
}

pub struct PromptEntry {
    pub seq: u64,
    pub settled: Cell<bool>,
    pub steer: bool,
    /// agy handed the run to this steer: the prompt before it returned.
    pub admitted: Cell<bool>,
    pub outcome: RefCell<Option<PromptOutcome>>,
    /// A steer waits for agy to take it: the prompt it replaces returns first.
    pub admission: RefCell<Option<Deferred<Option<Admission>>>>,
}

impl PromptEntry {
    pub fn admit(&self, result: Option<Admission>) {
        let admission = self.admission.take();
        if let Some(admission) = admission {
            admission.resolve(result);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitKind {
    Foreground,
    SilentWait,
}

pub struct TurnWatchdog {
    pub kind: WaitKind,
    pub timeout_ms: u64,
    /// Moved on by progress; the timer looks at it when it fires, so progress
    /// does not start a timer each time.
    pub due: Instant,
    /// Another one after every start.
    pub generation: u64,
    /// `None` once it has fired.
    pub timer: Option<Timer>,
}

#[derive(Default)]
pub struct PermissionMeta {
    pub name: Option<String>,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub raw_input: Option<Rc<Value>>,
    pub is_task_artifact: bool,
}

pub struct Turn {
    pub whole_turn_approval: bool,
    pub worker: Rc<Worker>,
    /// Session key passed to `send_user_message` (may be logical before native binding) for lifecycle checks.
    pub requested_session_id: String,
    pub prompts: RefCell<Vec<Rc<PromptEntry>>>,
    pub text: RefCell<String>,
    /// agy's id ("step-7") of the message it wrote last in this turn.
    pub message_id: Field<Option<String>>,
    pub usage: Field<Option<AdapterUsage>>,
    pub tool_seen: Cell<bool>,
    /// True once agy emitted pre-output execution activity (thought, plan, usage, permission, elicitation) or settled a prompt with a result.
    pub saw_activity: Cell<bool>,
    /// True once any steering prompt has been sent during this turn.
    pub steer_attempted: Cell<bool>,
    /// Optional notice appended to the settled reply text (e.g. inline-media fallback).
    pub reply_suffix: Field<Option<String>>,
    /// One-shot path-only fallback prompt used if the initial inline-media prompt is rejected before execution.
    pub inline_media_fallback_prompt: Field<Option<Vec<Value>>>,
    /// Signal of this turn, checked defensively before any internal fallback retry.
    pub abort_signal: Option<AbortSignal>,
    /// Last emitted TodoWrite payload JSON to deduplicate identical task.md updates.
    pub last_plan_json: Field<Option<String>>,
    /// Tool calls that emitted permission_request in this turn, so their matching tool_result is never orphaned.
    pub permission_tools: RefCell<HashMap<String, PermissionMeta>>,
    /// Bytes of the reply text when the owner last declined an approval in this turn.
    pub declined_at: Cell<Option<usize>>,
    /// The prompt is exactly the native /compact, which agy completes without text.
    pub compact: bool,
    /// This turn spawned an async subagent/swarm worker whose ACP tool_call completed immediately on spawn.
    pub has_async_subagent: Cell<bool>,
    /// The model completed an LLM step (`usage_update`) with no active foreground tool and is waiting for reactive wakeup.
    pub awaiting_reactive_wake: Cell<bool>,
    /// True after a real tool/message/thought/plan update occurred since the last usage_update in this turn.
    pub saw_step_since_usage: Cell<bool>,
    /// Last context usage observed in this turn so identical repeating usage_update heartbeats do not mark foreground tools background.
    pub last_usage: Cell<Option<(f64, f64)>>,
    pub locale: Option<Locale>,
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
    pub on_engine_event: Option<EventSink>,
    pub on_approval_request: Option<ApprovalHandler>,
    pub approvals: AbortController,
    pub events: EventChain,
    pub stop_requested: Cell<bool>,
    pub stop_timer: TimerSlot,
    pub total_timer: TimerSlot,
    pub watchdog: RefCell<Option<TurnWatchdog>>,
    pub watchdogs_started: Cell<u64>,
    pub abort_cleanup: RefCell<Option<ListenerGuard>>,
    pub timeouts_disabled: bool,
    pub done: Cell<bool>,
    pub result: Deferred<AdapterResponse>,
}

impl Turn {
    /// A model step happened.
    pub fn stepped(&self) {
        self.awaiting_reactive_wake.set(false);
        self.saw_step_since_usage.set(true);
    }

    pub fn has_text(&self) -> bool {
        !tb_js::string::trim(&self.text.borrow()).is_empty()
    }
}

/// Output agy pushes to an idle session (a background command or subagent
/// finished). It carries no request id and no end marker: it ends after the
/// last usage_update once nothing arrives for a quiet period, unless a tool
/// started after that model call is still running. A terminal tool event or
/// text can also be the last event when agy omits usage_update.
#[derive(Default)]
pub struct Wake {
    pub text: String,
    /// Tools started after the latest usage_update that are still running.
    pub open_tools: HashSet<String>,
    /// Handler of the turn that started a background command finishing here.
    pub owner: Option<EventSink>,
    pub timer: Option<Timer>,
}

/// A swarm as observed over ACP for this session, and the turn that owns it.
pub struct Swarm {
    pub state: AcpSwarmState,
    pub owner_turn: Option<Rc<Turn>>,
}

impl Swarm {
    pub fn is_running(&self) -> bool {
        self.state.active && !self.has_ended()
    }
    pub fn has_ended(&self) -> bool {
        self.state.stopped_by_user || self.state.timed_out
    }
}

pub struct Worker {
    pub child: ChildProcess,
    pub children: EngineChildren,
    pub connection: AcpConnection,
    pub initialized: Field<Option<Rc<Value>>>,
    pub session_id: Field<Option<String>>,
    pub workspace_path: String,
    pub launch_key: String,
    pub config_key: Field<Option<String>>,
    pub config_options: RefCell<Vec<ConfigSelect>>,
    /// Model and effort.
    pub default_selection: Field<Option<(String, Option<String>)>>,
    pub current_mode_id: Field<Option<String>>,
    /// True only after the user explicitly invoked `/plan` in this live worker.
    pub plan_mode_requested: Cell<bool>,
    /// Created with session/new: the Host learns the native id from the first turn.
    pub announce_session: Cell<bool>,
    pub turn: Field<Option<Rc<Turn>>>,
    /// The message a stop cut off. agy never uses its id again, so a late piece of it belongs to no later turn.
    pub stopped_message_id: Field<Option<String>>,
    /// A turn is being prepared (session config) and will start next.
    pub reserved: Cell<bool>,
    /// The latest turn's event handler; idle wake-ups without an owner report through it.
    pub last_turn_handler: Field<Option<EventSink>>,
    /// Active/recent swarm state observed over ACP for this session.
    pub swarm: RefCell<Option<Swarm>>,
    /// Hard ceiling timer enforcing `swarm_max_duration_ms` on active swarms, with its deadline.
    pub swarm_timer: RefCell<Option<(f64, Timer)>>,
    /// Cached stat/parse result for synchronous board-file checks.
    pub swarm_file_cache: RefCell<Option<SwarmBoardFileCache>>,
    /// Tails spawned invoke_subagent / run_workflow children and emits Claude-compatible scoped run events.
    pub scoped_monitor: Field<Option<AntigravityScopedMonitor>>,
    /// Ends the wait for available_commands_update when this worker closes.
    pub gone: Deferred<()>,
    pub wake: RefCell<Option<Wake>>,
    pub prompt_seq: Cell<u64>,
    pub tools: RefCell<IndexMap<String, Rc<RefCell<ToolState>>>>,
    /// Bounded set of finished toolCallIds so duplicate/late notifications cannot re-emit results or extend inactivity without retaining tool output bodies.
    pub finished_tools: RefCell<IndexSet<String>>,
    pub last_task_markdown: Field<Option<String>>,
    pub pending_permissions: Cell<usize>,
    pub context_usage: Cell<Option<(f64, f64)>>,
    pub stderr_tail: RefCell<TextTail>,
    pub last_activity_at: Cell<f64>,
    /// Spawn time; brain entries with no activity since then were left by an earlier agy process.
    pub started_at: f64,
    pub quota_credential_at_spawn: String,
    pub removed: Cell<bool>,
    /// Set while initialize and the session request are in flight; ends that wait when the worker is removed.
    pub reject_start: Field<Option<Deferred<()>>>,
    pub closing: Field<Option<Promise<()>>>,
    pub exited: Cell<bool>,
    pub failure: Field<Option<JsError>>,
}

impl Worker {
    pub fn is_gone(&self) -> bool {
        self.removed.get() || self.closing.is_some() || self.exited.get()
    }

    pub fn failure_or(&self, message: &str) -> JsError {
        self.failure.get().unwrap_or_else(|| JsError::new(message))
    }

    pub fn is_turn(&self, turn: &Rc<Turn>) -> bool {
        self.turn.get().is_some_and(|current| Rc::ptr_eq(&current, turn))
    }

    pub fn tool(&self, id: &str) -> Option<Rc<RefCell<ToolState>>> {
        self.tools.borrow().get(id).cloned()
    }

    /// `initialized.agentCapabilities?.sessionCapabilities?.[name]`
    pub fn session_capability(&self, name: &str) -> bool {
        self.initialized.get().is_some_and(|initialized| session_capability(&initialized, name))
    }

    pub fn has_open_background_tools(&self) -> bool {
        self.tools.borrow().values().any(|tool| tool.borrow().is_background_work())
    }

    pub fn has_active_scopes(&self) -> bool {
        self.scoped_monitor.get().is_some_and(|monitor| monitor.has_active_scopes())
    }

    pub fn swarm_is_running(&self) -> bool {
        self.swarm.borrow().as_ref().is_some_and(Swarm::is_running)
    }

    pub fn swarm_has_ended(&self) -> bool {
        self.swarm.borrow().as_ref().is_some_and(Swarm::has_ended)
    }

    pub fn clear_wake(&self) {
        drop(self.wake.take());
    }

    /// Nothing looks at these once the worker is closed; the turns they hold
    /// refer to the worker again.
    pub fn release(&self) {
        drop(std::mem::take(&mut *self.tools.borrow_mut()));
        if let Some(swarm) = &mut *self.swarm.borrow_mut() {
            swarm.owner_turn = None;
        }
        self.last_turn_handler.set(None);
    }
}

pub type KillTreeFn = Rc<dyn Fn(Option<u32>, KillOptions) -> Promise<()>>;

pub fn engine_children(child: &ChildProcess, kill_process_tree: &KillTreeFn) -> EngineChildren {
    let kill = kill_process_tree.clone();
    EngineChildren::with(child.pid(), exec_fn(), Rc::new(move |pid| kill(Some(pid), KillOptions::default())), false)
}
