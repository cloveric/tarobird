//! What the adapter knows about one Claude Code process, its turns and tasks.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use indexmap::{IndexMap, IndexSet};
use tb_engine_api::{
    AdapterResponse, AdapterUsage, AnswerPhase, AnswerProgress, AppPlatformTools, ApprovalDecision, ApprovalHandler, EventSink, Locale, NativeInputObserver,
    NativeInputState, SteeringApplication,
};
use tb_engine_kit::engine_children::EngineChildren;
use tb_engine_kit::{ChildProcess, StdoutLineBuffer, TextTail, Utf8Decoder};
use tb_js::json::ValueExt;
use tb_js::timer::Timer;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value};
use tb_protocol::approval_mode::ApprovalMode;

use crate::app_mcp::{ArtifactSlots, ClaudeAppMcp};
use crate::instructions_file::ClaudeInstructionsFile;
use crate::native_control::ClaudeNativeControl;
use crate::native_goal::{ClaudeGoalStdout, ClaudeNativeGoalUpdate};
use crate::scoped_events::{ClaudeScopedEvents, ScopeRef, same_sinks};
use crate::side_question::ClaudeSideQuestionChannel;
use crate::task_list::ClaudeTaskList;
use crate::text::{TaskMetadata, is_explicit_background_tool_input, looks_like_claude_stream_json_line};
use crate::visible_text::PartialText;

pub(super) const MAX_INSTRUCTIONS_CHARS: usize = 16_000;
pub(super) const MAX_LINE_BUFFER_BYTES: usize = 1024 * 1024;
/// A single stream-json event (e.g. a large tool_result from reading a big file)
/// can legitimately exceed the 1 MiB line cap. Allow recognized stream-json lines
/// to grow to this higher cap before aborting, matching the Codex adapters — only
/// non-JSON runaway output hard-fails at MAX_LINE_BUFFER_BYTES.
pub(super) const MAX_STRUCTURED_LINE_BUFFER_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAX_STDERR_TAIL_CHARS: usize = 20_000;
/// A cold Claude worker spawn costs ~5-7s before the first token (measured),
/// which is the single biggest "bot feels slower than the CLI" factor — the
/// operator's usage pattern is bursts separated by hours, so a 30min TTL made
/// most comebacks pay the cold start. 2h keeps those warm while still bounding
/// how long an idle worker's memory is held on a 16GB host.
pub(super) const DEFAULT_IDLE_WORKER_TTL_MS: i64 = 2 * 60 * 60 * 1000;
pub(super) const DEFAULT_IDLE_SWEEP_INTERVAL_MS: u64 = 60 * 1000;
pub(super) const DEFAULT_BACKGROUND_TASK_MAX_AGE_MS: i64 = 6 * 60 * 60 * 1000;
pub(super) const DEFAULT_TASK_NOTIFICATION_START_GRACE_MS: i64 = 1000;
pub(super) const BACKGROUND_TASK_SILENT_SUPPRESS_MS: i64 = 60 * 60_000;
pub(super) const BACKGROUND_TASK_TURN_SETTLE_GRACE_MS: u64 = 1500;
/// There is deliberately NO total-turn cap for Claude: long autonomous tasks
/// (large refactors, image generation, /goal-style runs) are expected to run for
/// hours and must not be cut off. The safety net is an INACTIVITY watchdog: a
/// wedged CLI that emits nothing at all for this long is not working, and without
/// it the turn never settles — holding the cross-process bridge session lock
/// (stale only after 12h) and blocking every channel and cron turn on that
/// session. `/timeout off` (disable_runtime_timeout) disables it per turn.
pub const CLAUDE_STREAM_INACTIVITY_TIMEOUT_MS: u64 = tb_engine_kit::engine_timeouts::ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS;
/// Native soft stop (CLI 2.1.307 probes: receipt and interrupted result arrive
/// within ~10 ms). Past these bounds the stop is unconfirmed and falls back to
/// the bounded process cleanup instead of leaving the session wedged.
pub(super) const CLAUDE_INTERRUPT_ACK_TIMEOUT_MS: u64 = 3_000;
/// Measured on Claude Code 2.1.330 (2026-11-22): on a subscription every `get_usage` took 3.6 to 5.1 s, because the
/// CLI fetches the figures each time; `get_context_usage` took about 0.9 s with a full user configuration and
/// under 10 ms with an empty one. On 2026-11-23, on the same machine under heavy load, `get_usage` took 69 to 90 s
/// and longer with the full configuration. A read therefore waits `CLAUDE_USAGE_ACK_TIMEOUT_MS` for its caller's
/// sake, and the question stays out for `CLAUDE_USAGE_LATE_MS`: an answer inside that time becomes the Bot's
/// reading for the next read.
pub(super) const CLAUDE_USAGE_ACK_TIMEOUT_MS: u64 = 7_000;
pub(super) const CLAUDE_USAGE_LATE_MS: u64 = 5 * 60_000;
pub(super) const CLAUDE_CONTEXT_ACK_TIMEOUT_MS: u64 = 4_000;
/// A stop that Claude has not confirmed by then is reported as unconfirmed.
pub(super) const CLAUDE_STOP_CONFIRM_TIMEOUT_MS: u64 = 10_000;
/// How long a native Fast mode answer from an ended process still describes this Bot's account and model.
pub(super) const CLAUDE_FAST_RECEIPT_TTL_MS: i64 = 5 * 60_000;
/// Native `fast_mode_disabled_reason` values that describe a check still settling, not an account answer.
pub(super) const CLAUDE_FAST_UNSETTLED_REASONS: [&str; 4] = ["pending", "network_error", "unknown", "sdk_opt_in_required"];
pub(super) const CLAUDE_STEER_ACK_TIMEOUT_MS: u64 = 5_000;
/// A review turn Claude runs first can delay a missed steer's own turn.
pub(super) const CLAUDE_STEER_CONTINUATION_START_MS: u64 = 30_000;
pub(super) const CLAUDE_TASK_STOP_ACK_TIMEOUT_MS: u64 = 10_000;
pub(super) const CLAUDE_SEND_NOW_ACK_TIMEOUT_MS: u64 = 5_000;
pub(super) const CLAUDE_CANCEL_ACK_TIMEOUT_MS: u64 = 5_000;
/// Native inputs kept per worker for duplicate-free retries and control.
pub(super) const MAX_NATIVE_INPUTS: usize = 256;

pub(super) type WorkerRef = Rc<Worker>;
pub(super) type TurnRef = Rc<Turn>;
pub(super) type TaskRef = Rc<RefCell<BackgroundTask>>;
pub(super) type InputRef = Rc<NativeInput>;
pub(super) type SteerObserver = Rc<dyn Fn(SteeringApplication)>;

/// `cell.clone()` for a value kept in a `RefCell`.
pub(super) trait Read<T> {
    fn read(&self) -> T;
}

impl<T: Clone> Read<T> for RefCell<T> {
    fn read(&self) -> T {
        self.borrow().clone()
    }
}

/// One streamed text or thinking block. Two are the same only by identity.
pub(super) struct PartialBlock {
    pub index: i64,
    pub text: RefCell<PartialText>,
}

pub(super) fn same_partial(a: Option<&Rc<PartialBlock>>, b: Option<&Rc<PartialBlock>>) -> bool {
    same_rc(a, b)
}

pub(super) fn same_rc<T>(a: Option<&Rc<T>>, b: Option<&Rc<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReceiptSource {
    Notification,
    Read,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReceiptPhase {
    Waiting,
    Ready,
    Requested,
}

pub(super) struct DiscussionReceiptCandidate {
    pub task_id: String,
    pub command_uuid: String,
    pub source: ReceiptSource,
    pub tool_use_ids: Rc<HashSet<String>>,
    pub phase: ReceiptPhase,
    pub stream_at_request: Option<Rc<PartialBlock>>,
}

pub(super) struct ForegroundTaskReceipt {
    pub answered: Cell<bool>,
    pub partial_at_receipt: Option<Rc<PartialBlock>>,
}

/// A steer missed the fold: Claude runs it as the next native turn, which
/// continues this same host turn. Holds the first native result meanwhile.
pub(super) struct Continuation {
    pub text: RefCell<String>,
    pub usage: RefCell<Promise<Option<AdapterUsage>>>,
    pub awaiting: RefCell<IndexSet<String>>,
    pub timer: RefCell<Option<Timer>>,
    pub dropped: Cell<usize>,
    /// The held text ends where Claude cut the turn for a send-now input.
    pub cut: Cell<bool>,
}

pub(super) struct Turn {
    /// The host's own local `/goal` query: never shown, steered or counted as a
    /// user turn (see query_goal).
    pub internal: bool,
    /// One of Claude's own commands, written alone (see host_command).
    pub host_command: bool,
    /// What Claude says about `/goal` while this turn is the one running: the
    /// worker's current evidence from the prompt's write until the turn settles.
    pub goal_evidence: Option<Rc<GoalTurnEvidence>>,
    pub input_owner_key: Option<String>,
    pub native_admission: Cell<bool>,
    pub native_started: Cell<bool>,
    pub absorbed_review: Cell<bool>,
    pub compaction_id: RefCell<Option<String>>,
    pub compaction_boundaries: RefCell<IndexSet<String>>,
    pub locale: Option<Locale>,
    pub app_platform_tools: Option<AppPlatformTools>,
    pub teamwork_background_artifact_signal: Option<AbortSignal>,
    pub prompt_written: Cell<bool>,
    pub turn_id: u64,
    pub assistant_text: RefCell<String>,
    pub assistant_error: RefCell<Option<String>>,
    pub partial_text: RefCell<Option<Rc<PartialBlock>>>,
    pub partial_thinking: RefCell<Option<Rc<PartialBlock>>>,
    pub intermediate_delivery_text: RefCell<String>,
    pub engine_warnings: RefCell<Vec<String>>,
    /// `resolve` and `reject`
    pub outcome: Deferred<AdapterResponse>,
    /// Runs once, before either of them.
    pub on_settle: RefCell<Option<Box<dyn FnOnce()>>>,
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
    pub on_approval_request: Option<ApprovalHandler>,
    pub on_engine_event: Option<EventSink>,
    pub approval_abort_controller: AbortController,
    pub await_background_answer: bool,
    /// Task id to `(command uuid, status)`.
    pub discussion_task_receipts: RefCell<IndexMap<String, (String, String)>>,
    pub discussion_receipt_candidates: RefCell<IndexMap<String, DiscussionReceiptCandidate>>,
    pub abort_signal: Option<AbortSignal>,
    pub abort_listener: RefCell<Option<tb_js::abort::ListenerGuard>>,
    /// Inactivity watchdog (see arm_turn_inactivity_watchdog); re-armed on every byte
    /// the worker emits, so it only fires when the CLI has gone completely silent.
    pub timeout: RefCell<Option<Timer>>,
    /// When the running watchdog may fire; moved on by every byte.
    pub silent_until: Cell<Option<tokio::time::Instant>>,
    /// `/timeout off` (`disable_runtime_timeout`) — no watchdog for this turn.
    pub inactivity_timeout_disabled: bool,
    /// Tool calls started by this turn that have not reported a result yet. A turn
    /// with outstanding tool work is still running, so the background-task settle
    /// timer must not treat its silence as "finished".
    pub outstanding_tool_use_ids: RefCell<IndexSet<String>>,
    pub started_at: Cell<i64>,
    pub observed_tool_calls: Cell<u64>,
    pub observed_tool_results: Cell<u64>,
    pub pending_tool_names: RefCell<IndexMap<String, String>>,
    pub last_assistant_was_no_response_placeholder: Cell<bool>,
    pub background_completion_timer: RefCell<Option<Timer>>,
    pub foreground_task_receipts: RefCell<Option<IndexMap<String, ForegroundTaskReceipt>>>,
    /// uuid of the written prompt; `command_lifecycle` frames name it.
    pub command_uuid: String,
    /// The command whose native turn currently carries this host turn: the
    /// prompt, or a missed steer that continued it.
    pub native_command: RefCell<String>,
    /// uuid of the last message Claude wrote in the main conversation during this turn.
    pub last_assistant_uuid: RefCell<Option<String>>,
    /// Real user text written into this running turn (native steering).
    pub steers: RefCell<IndexSet<String>>,
    /// Own inputs for which `interrupt{send_now}` was requested on this turn: if
    /// Claude then cuts the turn, the queued input continues it instead of being
    /// withdrawn as after a failure.
    pub send_now_requested: RefCell<IndexSet<String>>,
    pub continuation: RefCell<Option<Rc<Continuation>>>,
}

impl Turn {
    pub fn resolve(&self, response: AdapterResponse) {
        self.settled();
        self.outcome.resolve(response);
    }

    pub fn reject(&self, error: JsError) {
        self.settled();
        self.outcome.reject(error);
    }

    fn settled(&self) {
        let on_settle = self.on_settle.take();
        if let Some(on_settle) = on_settle {
            on_settle();
        }
    }

    pub fn has_error(&self) -> bool {
        self.assistant_error.borrow().as_deref().is_some_and(|error| !error.is_empty())
    }
}

/// `a === b` for two turns that may be missing.
pub(super) fn is_turn(turn: Option<&TurnRef>, other: &TurnRef) -> bool {
    turn.is_some_and(|turn| Rc::ptr_eq(turn, other))
}

/// One ordinary App input written into a running Claude turn. Its host id maps
/// to a native uuid of this worker only; control never reaches another process.
pub(super) struct NativeInput {
    pub id: String,
    pub uuid: String,
    pub observer: RefCell<NativeInputObserver>,
    /// The host turn it was written into; released once its fate is settled.
    pub turn: RefCell<Option<TurnRef>>,
    /// Last progress reported to the observer, and its reason.
    pub reported: Cell<Option<NativeInputState>>,
    pub reason: RefCell<Option<String>>,
    /// Highest admission evidence: 1 queued, 2 dequeued, 3 received.
    pub rank: Cell<u8>,
    /// Why this host withdrew it (cancel_async_message), if it did:
    /// `stopped`, `turn_failed`, `not_started` or `retracted`.
    pub withdrawn: Cell<Option<&'static str>>,
    /// Own cancel_async_message requests still unanswered, and whether one answered `cancelled:true`.
    pub cancel_pending: Cell<u32>,
    pub cancel_confirmed: Cell<bool>,
    /// A user withdrawal is awaiting Claude's answer.
    pub retracting: Cell<bool>,
    /// One user control (send-now or withdrawal) at a time per input.
    pub control_pending: Cell<bool>,
    /// Claude answered a send-now for it with delivering/stopped, or its answer
    /// is unknown: a later cut of the turn is for this input.
    pub send_now_effective: Cell<bool>,
    /// Its lifecycle reached a terminal state: Claude holds nothing more for it.
    pub terminal: Cell<bool>,
    /// The turn that consumed it ended cleanly (`completed`).
    pub ended: Cell<bool>,
    /// A turn result arrived while it was dequeued (an input that opened its own
    /// turn ends after that result; a folded one ends before it).
    pub result_seen: Cell<bool>,
    /// A main-model reply arrived after it was dequeued (needed before a turn's
    /// result markers may count as the model's receipt of it).
    pub replied_after_dequeue: Cell<bool>,
}

pub(super) fn native_input_rank(state: NativeInputState) -> Option<u8> {
    match state {
        NativeInputState::Queued => Some(1),
        NativeInputState::Dequeued => Some(2),
        NativeInputState::Received => Some(3),
        _ => None,
    }
}

/// Between a soft App stop and the interrupted native turn's terminal frames.
/// Nothing written to stdin may start, and nothing read is attributed, before it opens.
pub(super) struct StopFence {
    /// Own prompt/steer uuids that have not reached a terminal lifecycle state.
    pub commands: RefCell<IndexSet<String>>,
    /// Terminal lifecycle frames may arrive before the corresponding result.
    pub owned_commands: RefCell<IndexSet<String>>,
    /// Kept after the stop promise times out, for a late command start.
    pub native_admission: bool,
    /// A native turn started by one of those commands has not emitted its result.
    pub open_turn: Cell<bool>,
    /// The stopped host turn: it settles only once Claude confirms the stop.
    pub turn: RefCell<Option<TurnRef>>,
    /// That turn's native command; its own result tells whether the stop came too late.
    pub command: Option<String>,
    pub too_late: Cell<bool>,
    pub receipt_stopped: Cell<bool>,
    /// The confirmation window passed: the stop is unconfirmed until Claude settles.
    pub unconfirmed: Cell<bool>,
    /// Private to this fence; issued only once the stop is unconfirmed, it
    /// authorizes exactly one explicit forced recovery of this worker.
    pub recovery_token: RefCell<Option<String>>,
    /// `done` and `release`
    pub done: Deferred<()>,
    pub timer: RefCell<Option<Timer>>,
}

pub(super) struct DiscussionWork {
    pub task_ids: RefCell<HashSet<String>>,
    pub timed_out: Cell<bool>,
}

pub(super) struct DiscussionAnswer {
    pub locale: Option<Locale>,
    pub work: Rc<DiscussionWork>,
    pub finish: Rc<dyn Fn(Res<String>)>,
    /// The timer and abort listener that end the wait.
    pub _wait: Rc<dyn std::any::Any>,
}

/// A clone is what `{ ...task }` is in the original: a new task sharing its
/// discussion work, artifact slots, directives, scope and review identity.
#[derive(Clone, Default)]
pub(super) struct BackgroundTask {
    pub meta: TaskMetadata,
    pub input_owner_key: Option<String>,
    pub teamwork_background_artifact_signal: Option<AbortSignal>,
    pub teamwork_artifact_directives: Option<Rc<RefCell<IndexMap<String, String>>>>,
    pub background_artifact_signal: Option<AbortSignal>,
    pub artifact_session_id: Option<String>,
    pub background_artifact_slots: Option<ArtifactSlots>,
    pub artifact_binding_lifetime: Option<AbortController>,
    pub review_input_token: Option<String>,
    pub review_scope: Option<ScopeRef>,
    pub parent_tool_use_id: Option<String>,
    pub turn_id: Option<u64>,
    pub on_engine_event: Option<EventSink>,
    pub on_approval_request: Option<ApprovalHandler>,
    pub on_answer_progress: Option<Rc<dyn Fn(AnswerProgress)>>,
    pub last_seen_at: i64,
    /// Only the first launch acknowledgement refreshes an unstarted call's grace.
    pub launch_result_seen: bool,
    /// Identity of one review slot, shared with calls launched from that slot.
    pub review_identity: Option<Rc<()>>,
    pub discussion_owned: Option<bool>,
    pub discussion_answer_task: bool,
    pub discussion_work: Option<Rc<DiscussionWork>>,
}

impl BackgroundTask {
    /// `{ ...this, ...metadata }`
    pub fn merge(&mut self, metadata: &TaskMetadata) {
        fn set<T: Clone>(target: &mut Option<T>, value: &Option<T>) {
            if value.is_some() {
                target.clone_from(value);
            }
        }
        let meta = &mut self.meta;
        set(&mut meta.task_id, &metadata.task_id);
        set(&mut meta.tool_use_id, &metadata.tool_use_id);
        set(&mut meta.status, &metadata.status);
        set(&mut meta.summary, &metadata.summary);
        set(&mut meta.output_file, &metadata.output_file);
        set(&mut meta.is_monitor_event, &metadata.is_monitor_event);
    }

    pub fn into_ref(self) -> TaskRef {
        Rc::new(RefCell::new(self))
    }

    pub fn is_monitor(&self) -> bool {
        self.meta.is_monitor_event == Some(true)
    }

    pub fn call_key(&self) -> Option<String> {
        filled(self.meta.tool_use_id.as_deref()).map(|id| background_call_key(id, self.parent_tool_use_id.as_deref()))
    }

    pub fn has_queued_background_artifacts(&self) -> bool {
        self.background_artifact_slots.as_ref().is_some_and(|slots| slots.borrow().values().any(Option::is_some))
    }

    pub fn is_bound(&self) -> bool {
        self.turn_id.is_some() && self.on_engine_event.is_some()
    }
}

/// The text when it is there and not empty.
pub(super) fn filled(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !text.is_empty())
}

pub(super) fn owns_discussion_answer_task(pending: &Turn, task: Option<&TaskRef>) -> bool {
    let Some(task) = task else { return false };
    let task = task.borrow();
    task.discussion_answer_task
        && filled(task.parent_tool_use_id.as_deref()).is_none()
        && task.turn_id == Some(pending.turn_id)
        && same_sinks(task.on_engine_event.as_ref(), pending.on_engine_event.as_ref())
}

pub(super) fn report_answer_progress(task: Option<&TaskRef>, phase: AnswerPhase, tool_name: Option<&str>) {
    let Some(task) = task else { return };
    let Some(notify) = task.borrow().on_answer_progress.clone() else { return };
    if matches!(phase, AnswerPhase::Finished | AnswerPhase::Interrupted | AnswerPhase::Unknown | AnswerPhase::WaitingInput) {
        task.borrow_mut().on_answer_progress = None;
    }
    // Presentation observers cannot change the engine's permission decision.
    notify(AnswerProgress { phase, tool_name: tool_name.map(str::to_owned) });
}

pub(super) struct NotificationWaiter {
    pub done: Deferred<()>,
    pub abort_listener: RefCell<Option<tb_js::abort::ListenerGuard>>,
    pub grace_timer: RefCell<Option<Timer>>,
}

pub(super) struct QueuedNotification {
    pub entry: TaskRef,
    pub review_turn: bool,
}

pub(super) struct StdoutState {
    pub decoder: Utf8Decoder,
    pub lines: StdoutLineBuffer,
}

impl StdoutState {
    pub fn new() -> Self {
        Self { decoder: Utf8Decoder::new(), lines: StdoutLineBuffer::new(looks_like_claude_stream_json_line) }
    }
}

pub(super) struct PendingApproval {
    pub request_id: String,
    pub decision: Promise<Option<ApprovalDecision>>,
}

pub(super) struct Worker {
    /// Observed native segment, not a preinstalled notification's UI state.
    pub native_turn_open: Cell<bool>,
    pub scoped: ClaudeScopedEvents,
    pub task_list: ClaudeTaskList,
    pub app_mcp: RefCell<Option<ClaudeAppMcp>>,
    pub app_mcp_unavailable: Cell<bool>,
    pub child: ChildProcess,
    pub children: EngineChildren,
    pub stdout: RefCell<StdoutState>,
    pub stderr_tail: RefCell<TextTail>,
    pub current_session_id: RefCell<Option<String>>,
    /// Spawned without `-r`: the CLI's cumulative cost ledger starts at zero.
    pub fresh_cost_ledger: Cell<bool>,
    pub workspace_path: Option<String>,
    /// Exact `--add-dir` folders beside the workspace, fixed for this process.
    pub extra_workspaces: Vec<String>,
    pub pending_turn: RefCell<Option<TurnRef>>,
    pub on_engine_event: RefCell<Option<EventSink>>,
    pub background_tasks: RefCell<IndexMap<String, TaskRef>>,
    pub finished_background_task_ids: RefCell<IndexSet<String>>,
    pub retired_background_task_ids: RefCell<IndexSet<String>>,
    pub discussion_answer: RefCell<Option<Rc<DiscussionAnswer>>>,
    /// Tasks whose terminal result was consumed through TaskOutput in a user turn.
    ///  A late out-of-band task-notification must not deliver them a second time.
    pub collected_background_task_ids: RefCell<IndexSet<String>>,
    pub task_output_tool_use_ids: RefCell<IndexMap<String, String>>,
    pub explicit_background_tool_use_ids: RefCell<IndexSet<String>>,
    pub background_tool_owners: RefCell<IndexMap<String, TaskRef>>,
    pub ambiguous_background_calls: RefCell<IndexSet<String>>,
    pub pending_task_notification: RefCell<Option<TaskRef>>,
    pub suppress_next_task_notification_assistant: Cell<bool>,
    pub task_notification_turn_active: Cell<bool>,
    pub task_notification_waiters: RefCell<Vec<Rc<NotificationWaiter>>>,
    /// Task notifications that completed while ANOTHER task's review was active.
    ///  Installing them over pending_task_notification mid-review handed the active
    ///  review's terminal text to the interloper (wrong task id, wrong turn's
    ///  event handler) and left the real owner an undelivered zombie. They wait
    ///  here and install once the active review settles.
    pub queued_task_notifications: RefCell<Vec<QueuedNotification>>,
    pub task_notification_assistant_text: RefCell<String>,
    pub task_notification_delivery_text: RefCell<String>,
    pub last_activity_at: Cell<i64>,
    pub instructions: Option<String>,
    pub instructions_file: Option<ClaudeInstructionsFile>,
    pub app_mcp_config_file: Option<ClaudeInstructionsFile>,
    pub approval_mode: ApprovalMode,
    pub engine_options_key: String,
    pub chrome_integration: bool,
    pub fast_mode: Cell<Option<bool>>,
    pub speed_setting_deferred: Cell<bool>,
    pub skip_fast_mode_result: Cell<bool>,
    pub observed_model: RefCell<Option<String>>,
    pub observed_fast_mode_on: Cell<Option<bool>>,
    pub observed_fast_mode_disabled_reason: RefCell<Option<String>>,
    pub permission_mode: String,
    pub deferred_settings_key: RefCell<Option<String>>,
    pub retired: Cell<bool>,
    /// Native side questions asked on this parent worker.
    pub side: RefCell<Option<ClaudeSideQuestionChannel>>,
    pub session_approved_keys: RefCell<HashSet<String>>,
    pub pending_approval_by_key: RefCell<IndexMap<String, PendingApproval>>,
    pub pending_permission_requests: RefCell<IndexMap<String, AbortController>>,
    pub control: ClaudeNativeControl,
    pub stop_fence: RefCell<Option<Rc<StopFence>>>,
    /// A turn held open while its not-yet-folded steer becomes the next native turn.
    pub continuation_turn: RefCell<Option<TurnRef>>,
    pub steer_observers: RefCell<IndexMap<String, SteerObserver>>,
    /// Ordinary App input written natively, by host id and by native uuid.
    pub native_inputs: RefCell<IndexMap<String, InputRef>>,
    pub native_input_by_uuid: RefCell<IndexMap<String, InputRef>>,
    /// Native inputs the latest model request carried (`status "requesting"`),
    /// awaiting the start of the main model's reply to that request.
    pub native_awaiting_reply: RefCell<IndexSet<String>>,
    /// Opaque task ids handed to the host, valid for this worker only.
    pub task_tokens: RefCell<IndexMap<String, String>>,
    pub token_by_task: RefCell<IndexMap<String, String>>,
    pub goal: WorkerGoal,
    pub quota: Rc<QuotaRecord>,
}

impl Worker {
    pub fn pending(&self) -> Option<TurnRef> {
        self.pending_turn.read()
    }

    pub fn continuing(&self) -> Option<TurnRef> {
        self.continuation_turn.read()
    }

    pub fn note_command(&self, id: Option<&str>, input: Option<&Value>) {
        if let Some(id) = id.filter(|_| input.is_some_and(|input| input.str_prop("command").is_some())) {
            self.children.started(id, is_explicit_background_tool_input(input));
        }
    }

    pub fn is_pending(&self, turn: &TurnRef) -> bool {
        is_turn(self.pending_turn.borrow().as_ref(), turn)
    }

    pub fn session(&self) -> Option<String> {
        self.current_session_id.read()
    }

    pub fn fence(&self) -> Option<Rc<StopFence>> {
        self.stop_fence.read()
    }

    pub fn notification(&self) -> Option<TaskRef> {
        self.pending_task_notification.read()
    }

    pub fn task(&self, task_id: &str) -> Option<TaskRef> {
        self.background_tasks.borrow().get(task_id).cloned()
    }

    pub fn tasks(&self) -> Vec<TaskRef> {
        self.background_tasks.borrow().values().cloned().collect()
    }

    /// Forgets the call that launched a task.
    pub fn forget_call(&self, key: &str) {
        self.explicit_background_tool_use_ids.borrow_mut().shift_remove(key);
        self.background_tool_owners.borrow_mut().shift_remove(key);
    }

    pub fn clear_review_text(&self) {
        self.task_notification_assistant_text.borrow_mut().clear();
        self.task_notification_delivery_text.borrow_mut().clear();
    }

    /// Unfinished background tasks.
    pub fn running_task_count(&self) -> usize {
        let finished = self.finished_background_task_ids.borrow();
        self.background_tasks.borrow().keys().filter(|id| !finished.contains(id.as_str())).count()
    }
}

/// What Claude itself reported about `/goal` during one host turn. It belongs
/// to that turn alone: frames before its prompt was written, or after its
/// result, are never its evidence and never reach its observer.
#[derive(Default)]
pub(super) struct GoalTurnEvidence {
    pub command: Option<&'static str>,
    /// Claude's reply to this turn's own command.
    pub reply: RefCell<Option<ClaudeGoalStdout>>,
    pub armed_at_start: Cell<bool>,
    /// Any goal command reply or verdict of the known goal.
    pub saw_goal: Cell<bool>,
    /// "Not met" verdicts of the known goal.
    pub verdicts: Cell<u32>,
    pub last_reason: RefCell<Option<String>>,
    pub capped: Cell<bool>,
    /// A Stop hook blocked while no goal was known: it may be one Claude
    /// restored for a resumed session.
    pub unattributed_feedback: Cell<bool>,
    pub on_update: RefCell<Option<Rc<dyn Fn(Value)>>>,
}

impl GoalTurnEvidence {
    pub fn new(armed_at_start: bool, command: Option<&'static str>, on_update: Option<Rc<dyn Fn(Value)>>) -> Rc<Self> {
        Rc::new(Self { command, armed_at_start: Cell::new(armed_at_start), on_update: RefCell::new(on_update), ..Self::default() })
    }

    pub fn tell(&self, update: &ClaudeNativeGoalUpdate) {
        let observer = self.on_update.read();
        if let Some(observer) = observer {
            observer(update.to_value());
        }
    }
}

/// The native goal of one worker's session, from evidence only. It starts
/// unknown as "none": nothing is read from Claude's own files. `turn` is the
/// evidence of the host turn running now, or an unobserved one between turns.
pub(super) struct WorkerGoal {
    pub armed: Cell<bool>,
    pub condition: RefCell<Option<String>>,
    pub turn: RefCell<Rc<GoalTurnEvidence>>,
}

/// What one process said about its account.
pub(super) struct QuotaRecord {
    pub id: u64,
    pub credential_revision: String,
    pub snapshot: RefCell<Option<Value>>,
    pub snapshot_seq: Cell<u64>,
    /// This process's own answer to `get_usage`.
    pub usage: RefCell<Option<Value>>,
    /// The usage requests this process refused, so an older CLI is asked once.
    pub unasked: RefCell<HashSet<&'static str>>,
    /// The model this process stated when it started a turn.
    pub model: RefCell<Option<String>>,
    pub context: RefCell<Option<(Option<String>, tb_engine_api::ContextUsage)>>,
    /// The `get_usage` question this process has not answered yet. One at a time; its answer is kept whenever it comes.
    pub asking: RefCell<Option<Promise<Value>>>,
}

pub(super) fn background_call_key(id: &str, parent: Option<&str>) -> String {
    match filled(parent) {
        Some(parent) => format!("{parent}\0{id}"),
        None => id.to_owned(),
    }
}

/// Keeps the newest `limit` entries.
pub(super) fn trim_oldest(set: &mut IndexSet<String>, limit: usize) {
    while set.len() > limit {
        set.shift_remove_index(0);
    }
}
