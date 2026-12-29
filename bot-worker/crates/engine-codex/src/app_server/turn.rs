//! What the adapter remembers about a running turn, an autonomous goal, child
//! agents and artifact delivery.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use indexmap::IndexMap;
use tb_engine_api::{AdapterUsage, AppPlatformTools, ApprovalHandler, EventSink, ThreadGoal, ToolCallResult, ToolCaller};
use tb_engine_kit::usage_pricing::CodexPricing;
use tb_js::abort::ListenerGuard;
use tb_js::timer::Timer;
use tb_js::{AbortController, AbortSignal, Deferred, Promise, Value};
use tb_media::codex_web_citations::CodexWebSources;
use tokio::time::Instant;

/// Collab calls that only observe or stop child agents; any other collab tool
/// (spawnAgent, sendInput, resumeAgent, followupTask, sendMessage, or one this
/// adapter does not know) is treated as starting or continuing child work.
pub(super) fn only_observes_children(tool: &str) -> bool {
    matches!(tool, "wait" | "closeAgent" | "interruptAgent" | "listAgents")
}

/// Explicit agent states proving that a child's work ended; pendingInit,
/// running, a missing state or an unknown value prove nothing.
pub(super) fn is_terminal_child_state(status: &str) -> bool {
    matches!(status, "completed" | "errored" | "shutdown" | "interrupted" | "notFound")
}

#[derive(Default)]
pub(super) struct ChildWork {
    pub launch_seq: u64,
    pub live: bool,
    /// The child turn that began after the launch, and when.
    pub started: Option<(String, u64)>,
}

#[derive(Clone, Default)]
pub(super) struct ChildTurn {
    pub started: Option<(String, u64)>,
    pub completed: Option<(String, u64)>,
}

/// Child agent work started or continued by one foreground turn. Ordered by the
/// single app-server stream; a child is released only by evidence after its latest launch.
#[derive(Default)]
pub(super) struct ChildWorkLedger {
    pub children: IndexMap<String, ChildWork>,
    pub launch_starts: HashMap<String, u64>,
    pub launches_in_flight: HashSet<String>,
    pub seen_items: HashSet<String>,
    pub unattributed: bool,
}

impl ChildWorkLedger {
    pub fn has_live_child(&self) -> bool {
        self.children.values().any(|child| child.live)
    }

    pub fn has_live_work(&self) -> bool {
        self.unattributed || !self.launches_in_flight.is_empty() || self.has_live_child()
    }
}

pub(super) type SharedLedger = Rc<RefCell<ChildWorkLedger>>;

/// One App tool call; the same call id answers a repeated request.
#[derive(Clone)]
pub(super) struct AppToolCall {
    pub signature: String,
    pub result: Promise<ToolCallResult>,
}

pub(super) type AppToolCalls = Rc<RefCell<HashMap<String, AppToolCall>>>;

/// Latest app-server `error` notification. These notifications can be
/// transient (`willRetry: true`), so the authoritative turn/completed status
/// decides whether this message is fatal.
#[derive(Clone)]
pub(super) struct NotificationError {
    pub message: String,
    /// Structured `codexErrorInfo` from that same notification.
    pub info: Option<Value>,
    pub will_retry: Option<bool>,
}

/// A parsed line that waits for its turn to be identified, with its size.
pub(super) struct HeldLine {
    pub message: Value,
    pub bytes: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct TurnOutcome {
    pub text: String,
    pub usage: Option<AdapterUsage>,
}

/// The timer that ends a turn without any activity. Activity comes with every
/// streamed event, so it only moves the deadline; the timer task itself stays.
#[derive(Default)]
pub(super) struct InactivityTimer {
    pub timer: RefCell<Option<Timer>>,
    pub deadline: Cell<Option<Instant>>,
}

impl InactivityTimer {
    pub fn clear(&self) {
        self.deadline.set(None);
        let timer = self.timer.borrow_mut().take();
        drop(timer);
    }
}

pub(super) struct PendingTurn {
    pub thread_id: String,
    pub pricing: CodexPricing,
    /// All streamed answer text so far.
    pub streamed: RefCell<String>,
    pub web_sources: RefCell<Option<CodexWebSources>>,
    pub final_text: RefCell<Option<String>>,
    pub generated_image_tags: RefCell<Vec<String>>,
    pub usage: RefCell<Option<AdapterUsage>>,
    /// The thread's cumulative token counter of the last model call in `usage`.
    pub usage_watermark: Cell<Option<f64>>,
    pub notification_error: RefCell<Option<NotificationError>>,
    pub terminal_error_timer: RefCell<Option<Timer>>,
    pub mixed_artifact_turn: Cell<bool>,
    /// Child agents this turn started or continued (collabAgentToolCall).
    pub child_work: SharedLedger,
    /// Exact native command items observed on this foreground turn.
    pub unfinished_command_ids: RefCell<HashSet<String>>,
    pub scoped_stop_requested: Cell<bool>,
    pub error_message: RefCell<Option<String>>,
    pub turn_id: RefCell<Option<String>>,
    /// Turn-scoped JSON-RPC lines that arrived carrying a turnId BEFORE this
    /// turn's own id was known, while a /goal pursuit shared the thread. They cannot
    /// be routed yet (they may be the goal's), and dropping them stranded a turn
    /// that had already completed. They are replayed once the id-correlated
    /// `turn/start` response identifies this turn; mismatched requests are settled
    /// explicitly and mismatched notifications are discarded.
    pub held_lines: RefCell<Vec<HeldLine>>,
    /// Cumulative stderr chars seen when this turn started; failure diagnostics
    /// only include stderr produced after this point, so an hours-old tail line
    /// (e.g. a stale 401) cannot misclassify an unrelated later failure.
    pub stderr_offset: usize,
    pub started_at: i64,
    pub last_activity: RefCell<Option<(i64, String)>>,
    pub last_inactivity_at: Cell<Option<i64>>,
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
    pub on_approval_request: RefCell<Option<ApprovalHandler>>,
    pub on_user_input_request: RefCell<Option<ApprovalHandler>>,
    pub app_platform_tools: RefCell<Option<AppPlatformTools>>,
    pub app_tool_calls: AppToolCalls,
    pub interactions: AbortController,
    pub on_engine_event: Option<EventSink>,
    /// Set when this turn was aborted/timed out BEFORE its `turn/start` response
    /// delivered a turn id. The interrupt could not be addressed yet, so the
    /// app-server kept executing the turn and held the thread's writer — every
    /// later turn on that thread then failed with "thread ... already has an
    /// active writer" until the service restarted. The `turn/start` response
    /// handler sends the deferred interrupt as soon as the id arrives.
    pub aborted_before_turn_id: Cell<bool>,
    /// Ephemeral side threads reject `thread/read includeTurns`; an empty
    /// streamed answer settles as empty instead of reading thread history.
    pub ephemeral: bool,
    pub timeout: RefCell<Option<Timer>>,
    pub inactivity: InactivityTimer,
    pub inactivity_timeout_disabled: bool,
    pub abort_listener: RefCell<Option<ListenerGuard>>,
    pub outcome: Deferred<TurnOutcome>,
}

impl PendingTurn {
    pub fn has_turn_id(&self) -> bool {
        self.turn_id.borrow().is_some()
    }

    pub fn is_turn(&self, turn_id: &str) -> bool {
        self.turn_id.borrow().as_deref() == Some(turn_id)
    }

    pub fn turn_id(&self) -> Option<String> {
        self.turn_id.borrow().clone()
    }

    /// `finalText ?? chunks.join("")`
    pub fn answer(&self) -> String {
        let final_text = self.final_text.borrow().clone();
        final_text.unwrap_or_else(|| self.streamed.borrow().clone())
    }

    pub fn has_app_tools(&self) -> bool {
        self.app_platform_tools.borrow().is_some()
    }

    pub fn held_bytes(&self) -> usize {
        self.held_lines.borrow().iter().map(|line| line.bytes).sum()
    }
}

/// Follows a self-running thread goal (no user-initiated turn).
pub(super) struct GoalWatcher {
    pub source_message_id: Option<String>,
    pub web_sources: RefCell<Option<CodexWebSources>>,
    pub on_engine_event: Option<EventSink>,
    /// Mode-gated exactly like `PendingTurn::on_approval_request`.
    pub on_approval_request: Option<ApprovalHandler>,
    pub on_user_input_request: Option<ApprovalHandler>,
    /// Closes the pursuit's open questions/approvals when it stops or ends.
    pub interactions: AbortController,
    pub terminal: Deferred<Option<ThreadGoal>>,
    pub latest_goal: RefCell<Option<ThreadGoal>>,
    /// Distinguish no state read yet from an authoritative clear.
    pub has_goal_state: Cell<bool>,
    pub accept_goal_events: Cell<bool>,
    pub revision: Cell<u64>,
    /// Serialize controls behind initial clear/set without holding the chat turn lock.
    pub setup_done: Promise<()>,
    pub refresh_in_flight: Cell<bool>,
    pub refresh_pending: Cell<bool>,
    pub active_turn_id: RefCell<Option<String>>,
    pub final_turn_timer: RefCell<Option<Timer>>,
    pub final_text: RefCell<Option<String>>,
    pub terminal_delivered: Cell<bool>,
    pub stopping: Cell<bool>,
}

impl GoalWatcher {
    pub fn new(
        source_message_id: Option<String>,
        on_engine_event: Option<EventSink>,
        on_approval_request: Option<ApprovalHandler>,
        on_user_input_request: Option<ApprovalHandler>,
        setup_done: Promise<()>,
    ) -> Self {
        Self {
            source_message_id,
            web_sources: RefCell::default(),
            on_engine_event,
            on_approval_request,
            on_user_input_request,
            interactions: AbortController::new(),
            terminal: Deferred::new(),
            latest_goal: RefCell::default(),
            has_goal_state: Cell::new(false),
            accept_goal_events: Cell::new(false),
            revision: Cell::new(0),
            setup_done,
            refresh_in_flight: Cell::new(false),
            refresh_pending: Cell::new(false),
            active_turn_id: RefCell::default(),
            final_turn_timer: RefCell::default(),
            final_text: RefCell::default(),
            terminal_delivered: Cell::new(false),
            stopping: Cell::new(false),
        }
    }

    /// Nobody has stopped it.
    pub fn is_pursuing(&self) -> bool {
        !self.stopping.get() && !self.interactions.signal().is_aborted()
    }

    pub fn is_active_turn(&self, turn_id: &str) -> bool {
        self.active_turn_id.borrow().as_deref() == Some(turn_id)
    }

    pub fn resolve(&self, goal: Option<ThreadGoal>) {
        self.interactions.abort();
        self.terminal.resolve(goal);
    }

    pub fn reject(&self, error: tb_js::JsError) {
        self.interactions.abort();
        self.terminal.reject(error);
    }

    pub fn clear_final_turn_timer(&self) {
        let timer = self.final_turn_timer.borrow_mut().take();
        drop(timer);
    }
}

/// The callbacks and lifetime an interactive server request is answered with.
#[derive(Clone)]
pub(super) enum InteractionOwner {
    Turn(Rc<PendingTurn>),
    Goal(Rc<GoalWatcher>),
}

impl InteractionOwner {
    pub fn on_approval_request(&self) -> Option<ApprovalHandler> {
        match self {
            Self::Turn(turn) => turn.on_approval_request.borrow().clone(),
            Self::Goal(goal) => goal.on_approval_request.clone(),
        }
    }

    pub fn on_user_input_request(&self) -> Option<ApprovalHandler> {
        match self {
            Self::Turn(turn) => turn.on_user_input_request.borrow().clone(),
            Self::Goal(goal) => goal.on_user_input_request.clone(),
        }
    }

    pub fn on_engine_event(&self) -> Option<&EventSink> {
        match self {
            Self::Turn(turn) => turn.on_engine_event.as_ref(),
            Self::Goal(goal) => goal.on_engine_event.as_ref(),
        }
    }

    pub fn interactions(&self) -> AbortSignal {
        match self {
            Self::Turn(turn) => turn.interactions.signal(),
            Self::Goal(goal) => goal.interactions.signal(),
        }
    }
}

/// A finished turn whose child agents may still deliver files through the App.
pub(super) struct ArtifactOwner {
    pub thread_id: String,
    pub names: HashSet<String>,
    pub publisher: (AbortSignal, ToolCaller),
    pub on_engine_event: Option<EventSink>,
    pub lifetime: AbortController,
    pub calls: AppToolCalls,
    pub child_work: SharedLedger,
    pub child_lease: RefCell<Option<Timer>>,
}

impl ArtifactOwner {
    pub fn is_open(&self) -> bool {
        !self.lifetime.signal().is_aborted() && !self.publisher.0.is_aborted()
    }
}

/// A native turn Codex started by itself when a child agent reported back.
#[derive(Clone)]
pub(super) struct ArtifactWake {
    pub turn_id: String,
    pub root_id: String,
    pub settled: Deferred<Option<String>>,
}

/// A server request this adapter has not answered yet.
pub(super) struct InteractiveRequest {
    pub thread_id: String,
    pub controller: AbortController,
    pub resolved: Cell<bool>,
    pub artifact_turn_id: Option<String>,
}

pub(super) struct SideThread {
    pub pricing: CodexPricing,
    pub child_generation: u64,
    pub inherited_tools: bool,
}
