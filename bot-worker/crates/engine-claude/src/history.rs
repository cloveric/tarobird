//! `src/codex/claude-history.ts`
//!
//! Claude's native history, through the session helper.
//!
//! The helper is a separate program built from Anthropic's own SDK
//! (`getSessionMessages`, `forkSession`). It is run once per request, with the
//! Bot's Claude environment, and answers one JSON record. This module is its
//! client: it never reads or writes a transcript itself.
//!
//! A fork copies messages into a new session file and gives every message a new
//! uuid. No model is involved. There is no rewind here: the SDK cuts context
//! only as part of the next query (`resumeSessionAt`), and `rewindFiles`
//! restores files, not context.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use indexmap::IndexMap;
use tb_engine_api::{HistoryAnchor, HistoryBlocked, HistoryBoundary, HistoryRejection, HistoryResult, HistoryState};
use tb_engine_kit::engine_process::NodeRuntime;
use tb_engine_kit::file_times::FileTimes;
use tb_engine_kit::paths::HOST;
use tb_engine_kit::{ChildProcess, Env, Signal, SpawnFn, SpawnOptions, Utf8Decoder};
use tb_js::abort::ListenerGuard;
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::string::{head16, trim};
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortSignal, Deferred, Promise, Value, fs, json, number, obj, re, time, warn};

#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeHistoryRequest {
    /// `inspect` or `fork`.
    pub operation: &'static str,
    pub session_id: String,
    pub workspace: String,
    /// Inspection used only for state display. The helper still validates the complete chain.
    pub summary_only: bool,
    /// Fork only: the helper refuses, before writing, when the session's head is not this.
    pub expected_head: Option<String>,
    /// Fork only: the last message to keep, inclusive.
    pub up_to_message_id: Option<String>,
}

impl ClaudeHistoryRequest {
    fn inspect(session_id: &str, workspace: &str, summary_only: bool) -> Self {
        Self { operation: "inspect", session_id: session_id.into(), workspace: workspace.into(), summary_only, expected_head: None, up_to_message_id: None }
    }

    pub fn to_value(&self) -> Value {
        obj! {
            "v": 1, "operation": self.operation, "sessionId": self.session_id, "workspace": self.workspace,
            "summaryOnly" ?: self.summary_only.then_some(true), "expectedHead" ?: self.expected_head.as_deref(), "upToMessageId" ?: self.up_to_message_id.as_deref(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageType {
    User,
    Assistant,
    System,
}

/// One transcript message on the session's chain. The helper also lists system
/// messages (compaction boundaries, notices).
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeHistoryMessage {
    pub uuid: String,
    pub kind: MessageType,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ClaudeHistoryReply {
    Ok {
        session_id: String,
        messages: Option<Vec<ClaudeHistoryMessage>>,
        has_conversation_messages: Option<bool>,
        head: Option<String>,
    },
    /// `phase` is `validate`, `inspect` or `fork`.
    Refused {
        phase: &'static str,
        code: String,
        message: String,
    },
}

/// What running the helper once came to.
#[derive(Clone, Debug, PartialEq)]
pub enum ClaudeHistoryHelperOutcome {
    Reply(ClaudeHistoryReply),
    /// It could not be started: nothing was read and nothing was written.
    NotStarted(String),
    /// It was started and gave no usable answer. Whatever it was asked to do may have happened.
    Lost(String),
}

pub type ClaudeHistoryHelper = Rc<dyn Fn(ClaudeHistoryRequest, Env, Option<AbortSignal>) -> Promise<ClaudeHistoryHelperOutcome>>;

/// Only the direct, unambiguous SDK project layout is eligible for reuse.
/// Never search other worktrees or open the transcript here. A miss falls
/// through to the SDK, including long/hashed paths and alternate layouts.
async fn transcript_stamp(home: &str, workspace: &str, session_id: &str) -> Option<String> {
    if !re!("^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$", "i").test(session_id) || !HOST.is_absolute(home) || !HOST.is_absolute(workspace) {
        return None;
    }
    let directory = fs::realpath(workspace).await.ok()?;
    // One dash for every UTF-16 unit that is not a letter or digit.
    let dashes = |ch: char| if ch.is_ascii_alphanumeric() { ch.to_string() } else { "-".repeat(ch.len_utf16()) };
    let project: String = directory.chars().map(dashes).collect();
    if project.len() > 200 || directory != HOST.resolve(&[workspace]) {
        return None;
    }
    let file = HOST.join(&[home, "projects", &project, &format!("{session_id}.jsonl")]);
    let stat = tokio::task::spawn_blocking(move || FileTimes::lstat(&file).ok()).await.ok()??;
    (stat.is_file && stat.ino != 0).then(|| format!("{}:{}:{}:{}:{}", stat.dev, stat.ino, stat.size, stat.mtime_ns, stat.ctime_ns))
}

#[derive(Clone)]
struct Known {
    stamp: String,
    head: String,
    whole: bool,
}

/// Per adapter, read-only hints for legacy clients and repeated preflights.
/// An actual apply always reads the native head again. Never retain transcripts,
/// busy state, session permissions, or failed/cancelled inspections.
#[derive(Default)]
pub struct ClaudeHistoryReadCache(RefCell<IndexMap<String, Known>>);

impl ClaudeHistoryReadCache {
    pub async fn read(&self, home: &str, input: ClaudeHistoryStateInput) -> HistoryState {
        let (workspace, session_id) = (input.workspace.clone(), input.session_id.clone());
        let (signal, lifetime) = (input.signal.clone(), input.lifetime.clone());
        let aborted = || [&signal, &lifetime].into_iter().flatten().any(AbortSignal::is_aborted);
        let key = stringify(&json!([home, workspace, session_id]));
        let before = transcript_stamp(home, &workspace, &session_id).await;
        let prior = self.0.borrow().get(&key).cloned();
        if aborted() {
            return HistoryState { blocked: Some(HistoryBlocked::NotReady), ..HistoryState::default() };
        }
        if let (Some(before), Some(prior)) = (&before, prior)
            && prior.stamp == *before
        {
            return HistoryState { head: Some(prior.head), fork: Some((prior.whole, true)), rewind: None, blocked: (input.blocked)() };
        }
        self.0.borrow_mut().shift_remove(&key);
        let state = claude_history_state(input).await;
        if let (Some(before), Some(head), Some((whole, true))) = (before, &state.head, state.fork)
            && Some(&before) == transcript_stamp(home, &workspace, &session_id).await.as_ref()
            && !aborted()
        {
            let mut entries = self.0.borrow_mut();
            entries.insert(key, Known { stamp: before, head: head.clone(), whole });
            if entries.len() > 64 {
                entries.shift_remove_index(0);
            }
        }
        state
    }
}

/// The helper's limit: a longer session is refused there, never cut short.
const MAX_MESSAGES: usize = 10_000;
const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;
const HELPER_TIMEOUT_MS: u64 = 60_000;
/// How long a killed helper is waited for before its caller is released without it.
const HELPER_KILL_WAIT_MS: u64 = 10_000;

/// The built helper, when the build produced one. The original looks next to
/// its own file (`dist/src/codex`); the Host names the program that would have
/// loaded it (`dist/src/index.js`).
pub fn resolve_claude_history_helper_path() -> Option<String> {
    let entrypoint = tb_engine_kit::env::var("TAROBOT_CLI_ENTRYPOINT").filter(|file| !file.is_empty())?;
    let compiled = HOST.join(&[&HOST.dirname(&entrypoint), "codex", "claude-history-native-helper.js"]);
    std::path::Path::new(&compiled).exists().then_some(compiled)
}

/// A strict reading of the helper's one record; anything else is not an answer.
pub fn parse_claude_history_reply(text: &str) -> Option<ClaudeHistoryReply> {
    let record = parse(trim(text)).ok()?;
    if record.f64_prop("v") != Some(1.0) {
        return None;
    }
    let text = |value: &Value| value.as_str().filter(|text| !text.is_empty()).map(str::to_owned);
    if record.bool_prop("ok") == Some(false) {
        let phase = ["validate", "inspect", "fork"].into_iter().find(|phase| record.str_prop("phase") == Some(phase))?;
        let error = record.prop("error")?;
        return Some(ClaudeHistoryReply::Refused { phase, code: error.str_prop("code")?.to_owned(), message: error.str_prop("message")?.to_owned() });
    }
    if record.bool_prop("ok") != Some(true) {
        return None;
    }
    let message = |item: &Value| {
        let kind = match item.str_prop("type")? {
            "user" => MessageType::User,
            "assistant" => MessageType::Assistant,
            "system" => MessageType::System,
            _ => return None,
        };
        Some(ClaudeHistoryMessage { uuid: text(item.prop("uuid")?)?, kind })
    };
    // A field that is there must be right.
    let messages = match record.prop("messages") {
        Some(items) => Some(items.as_array().filter(|items| items.len() <= MAX_MESSAGES)?.iter().map(message).collect::<Option<Vec<_>>>()?),
        None => None,
    };
    let has_conversation_messages = match record.prop("hasConversationMessages") {
        Some(value) => Some(value.as_bool()?),
        None => None,
    };
    let head = match record.prop("head") {
        Some(value) => Some(text(value)?),
        None => None,
    };
    Some(ClaudeHistoryReply::Ok { session_id: text(record.prop("sessionId")?)?, messages, has_conversation_messages, head })
}

struct HelperRun {
    child: ChildProcess,
    outcome: Deferred<ClaudeHistoryHelperOutcome>,
    started: Cell<bool>,
    stdout: RefCell<(Utf8Decoder, String, usize)>,
    /// Why the process was killed. Once set, its answer no longer counts and the outcome waits for it to be gone.
    stopped: RefCell<Option<String>>,
    timer: RefCell<Option<Timer>>,
    last_resort: RefCell<Option<Timer>>,
    abort: RefCell<Option<ListenerGuard>>,
}

impl HelperRun {
    fn finish(&self, outcome: ClaudeHistoryHelperOutcome) {
        if self.outcome.resolve(outcome) {
            drop((self.timer.take(), self.last_resort.take(), self.abort.take()));
        }
    }

    /// Killing is asked for here; the process is gone only when `close` says so, and the outcome is given then.
    fn stop(self: &Rc<Self>, detail: &str) {
        if self.stopped.borrow().is_some() || self.outcome.is_settled() {
            return;
        }
        *self.stopped.borrow_mut() = Some(detail.to_owned());
        self.child.kill(Signal::SIGKILL);
        // A process that cannot even be killed must not hold its caller for ever. Nothing is claimed about it.
        let (this, detail) = (Rc::downgrade(self), format!("{detail}; the helper process did not end"));
        *self.last_resort.borrow_mut() = Some(set_timeout(HELPER_KILL_WAIT_MS, move || {
            if let Some(this) = this.upgrade() {
                this.finish(ClaudeHistoryHelperOutcome::Lost(detail));
            }
        }));
    }

    fn on_stdout(self: &Rc<Self>, chunk: &[u8]) {
        let total = {
            let mut stdout = self.stdout.borrow_mut();
            stdout.2 += chunk.len();
            stdout.2
        };
        if total > MAX_REPLY_BYTES {
            return self.stop("Claude history helper answered with more than it may");
        }
        if self.stopped.borrow().is_none() {
            let (decoder, text, _) = &mut *self.stdout.borrow_mut();
            text.push_str(&decoder.write(chunk));
        }
    }

    fn on_close(&self, code: Option<i64>) {
        if let Some(detail) = self.stopped.borrow().clone() {
            return self.finish(ClaudeHistoryHelperOutcome::Lost(detail));
        }
        let reply = {
            let (decoder, text, _) = &mut *self.stdout.borrow_mut();
            text.push_str(&decoder.end());
            parse_claude_history_reply(text)
        };
        self.finish(reply.map(ClaudeHistoryHelperOutcome::Reply).unwrap_or_else(|| {
            let code = code.map_or_else(|| "none".to_owned(), |code| code.to_string());
            ClaudeHistoryHelperOutcome::Lost(format!("Claude history helper ended with code {code} and no usable answer"))
        }));
    }
}

#[derive(Clone, Default)]
pub struct HelperOptions {
    pub timeout_ms: Option<u64>,
    pub spawn: Option<SpawnFn>,
    /// The Node program; `TAROBOT_NODE_EXECUTABLE` by default.
    pub node: Option<NodeRuntime>,
}

/// Runs the built helper as its own process: one request on stdin, one record on stdout.
pub fn spawn_claude_history_helper(helper_path: &str, options: HelperOptions) -> ClaudeHistoryHelper {
    let helper_path = helper_path.to_owned();
    Rc::new(move |request, env, signal| run_helper(&helper_path, &options, &request, env, signal))
}

fn run_helper(
    helper_path: &str,
    options: &HelperOptions,
    request: &ClaudeHistoryRequest,
    mut env: Env,
    signal: Option<AbortSignal>,
) -> Promise<ClaudeHistoryHelperOutcome> {
    let not_started = |detail: &str| Promise::resolved(ClaudeHistoryHelperOutcome::NotStarted(detail.to_owned()));
    if signal.as_ref().is_some_and(AbortSignal::is_aborted) {
        return not_started("cancelled");
    }
    let Some(node) = options.node.clone().or_else(NodeRuntime::current) else {
        return not_started("TAROBOT_NODE_EXECUTABLE is not set");
    };
    if node.electron {
        env.set("ELECTRON_RUN_AS_NODE", "1");
    }
    let spawn = options.spawn.clone().unwrap_or_else(|| Rc::new(tb_engine_kit::child::spawn));
    let launch = SpawnOptions { cwd: Some(request.workspace.clone()), env: Some(env), windows_hide: true, ..SpawnOptions::default() };
    let child = match spawn(&node.executable, &[helper_path.to_owned()], launch) {
        Ok(child) => child,
        Err(error) => return not_started(error.message()),
    };
    let run = Rc::new(HelperRun {
        child: child.clone(),
        outcome: Deferred::new(),
        started: Cell::new(false),
        stdout: RefCell::default(),
        stopped: RefCell::default(),
        timer: RefCell::default(),
        last_resort: RefCell::default(),
        abort: RefCell::default(),
    });
    let timeout_ms = options.timeout_ms.unwrap_or(HELPER_TIMEOUT_MS);
    let this = Rc::downgrade(&run);
    *run.timer.borrow_mut() = Some(set_timeout(timeout_ms, move || {
        if let Some(run) = this.upgrade() {
            run.stop(&format!("Claude history helper gave no answer within {} seconds", number::round(timeout_ms as f64 / 1000.0)));
        }
    }));
    let this = Rc::downgrade(&run);
    *run.abort.borrow_mut() = signal.map(|signal| {
        signal.on_abort(move |_| {
            if let Some(run) = this.upgrade() {
                run.stop("cancelled while the helper was running");
            }
        })
    });
    let this = run.clone();
    child.on_spawn(move || this.started.set(true));
    // Before it ran, an error means it never did anything. After that, nothing is known.
    let this = run.clone();
    child.on_error(move |error| {
        if !this.started.get() {
            this.finish(ClaudeHistoryHelperOutcome::NotStarted(error.message().to_owned()));
        } else {
            this.stop(error.message());
        }
    });
    let this = run.clone();
    child.stdout().on_data(move |chunk| this.on_stdout(chunk));
    child.stderr().resume();
    let this = run.clone();
    child.on_close(move |exit| this.on_close(exit.code));
    // The close handler reports what the helper said, if anything.
    child.stdin().on_error(|_| {});
    child.stdin().end_with(stringify(&request.to_value()) + "\n");
    run.outcome.promise()
}

/// The helper's refusal codes that have a meaning of their own; any other
/// refusal is "not now". `session_unreadable` is deliberately among the others:
/// the helper uses it both for a session that is not there and for one it could
/// not read, and only the first is "missing".
fn refusal(code: &str) -> HistoryRejection {
    match code {
        "session_missing" | "source_missing" => HistoryRejection::SourceMissing,
        "source_changed" => HistoryRejection::SourceChanged,
        "anchor_missing" | "anchor_unavailable" => HistoryRejection::AnchorUnavailable,
        "unsupported" => HistoryRejection::Unsupported,
        _ => HistoryRejection::NotReady,
    }
}

/// Messages of the conversation itself. A fork is checked by these: system entries are not all copied.
fn conversation_length(messages: &[ClaudeHistoryMessage]) -> usize {
    messages.iter().filter(|message| message.kind != MessageType::System).count()
}

/// The Bot log (Gateway stderr) is the only place a helper failure is seen:
/// the App and its receipts get a reason, never the helper's code. Opaque
/// values only; no message text or titles.
fn log_helper(operation: &str, session_id: &str, outcome: &ClaudeHistoryHelperOutcome) {
    let what = match outcome {
        ClaudeHistoryHelperOutcome::NotStarted(detail) => format!("could not start ({detail})"),
        ClaudeHistoryHelperOutcome::Lost(detail) => format!("gave no answer ({detail})"),
        ClaudeHistoryHelperOutcome::Reply(ClaudeHistoryReply::Refused { phase, code, .. }) => format!("refused at {phase}: {code}"),
        ClaudeHistoryHelperOutcome::Reply(ClaudeHistoryReply::Ok { .. }) => return,
    };
    warn!("[{}] Claude history helper {operation} of session {} {what}", time::now_iso(), head16(session_id, 8));
}

struct Inspection {
    messages: Option<Vec<ClaudeHistoryMessage>>,
    has_conversation_messages: Option<bool>,
    head: String,
}

enum InspectionFailure {
    Rejected(HistoryRejection, String),
    Lost(String),
}

async fn read_inspection(
    helper: &ClaudeHistoryHelper,
    env: &Env,
    session: &str,
    workspace: &str,
    signal: Option<AbortSignal>,
    summary_only: bool,
) -> Result<Inspection, InspectionFailure> {
    let outcome = helper(ClaudeHistoryRequest::inspect(session, workspace, summary_only), env.clone(), signal).await;
    let outcome = outcome.unwrap_or_else(|error| ClaudeHistoryHelperOutcome::Lost(error.message().to_owned()));
    log_helper("inspect", session, &outcome);
    let without_head = || InspectionFailure::Lost("Claude history helper answered an inspection without the session's history head".to_owned());
    match outcome {
        ClaudeHistoryHelperOutcome::NotStarted(detail) => Err(InspectionFailure::Rejected(HistoryRejection::NotReady, detail)),
        ClaudeHistoryHelperOutcome::Lost(detail) => Err(InspectionFailure::Lost(detail)),
        // An inspection writes nothing, so any refusal of it is a refusal.
        ClaudeHistoryHelperOutcome::Reply(ClaudeHistoryReply::Refused { code, message, .. }) => Err(InspectionFailure::Rejected(refusal(&code), message)),
        ClaudeHistoryHelperOutcome::Reply(ClaudeHistoryReply::Ok { session_id, messages, has_conversation_messages, head }) => {
            let head = head.filter(|_| session_id == session).ok_or_else(without_head)?;
            Ok(Inspection { messages, has_conversation_messages, head })
        }
    }
}

async fn inspect(
    helper: &ClaudeHistoryHelper,
    env: &Env,
    session: &str,
    workspace: &str,
    signal: Option<AbortSignal>,
) -> Result<(Vec<ClaudeHistoryMessage>, String), InspectionFailure> {
    let read = read_inspection(helper, env, session, workspace, signal, false).await?;
    let messages =
        read.messages.ok_or_else(|| InspectionFailure::Lost("Claude history helper answered an inspection without the session's messages".to_owned()))?;
    Ok((messages, read.head))
}

/// One signal that fires when either does.
fn either(first: Option<&AbortSignal>, second: Option<&AbortSignal>) -> Option<AbortSignal> {
    match (first, second) {
        (Some(first), Some(second)) => Some(AbortSignal::any([first.clone(), second.clone()])),
        (first, second) => first.or(second).cloned(),
    }
}

pub type BlockedFn = Rc<dyn Fn() -> Option<HistoryBlocked>>;

pub struct ClaudeHistoryStateInput {
    pub helper: ClaudeHistoryHelper,
    pub env: Env,
    pub session_id: String,
    pub workspace: String,
    pub blocked: BlockedFn,
    pub signal: Option<AbortSignal>,
    pub lifetime: Option<AbortSignal>,
}

/// What the session can do now. Reads only; ends when its caller gives up or its owner ends.
pub async fn claude_history_state(input: ClaudeHistoryStateInput) -> HistoryState {
    let signal = either(input.signal.as_ref(), input.lifetime.as_ref());
    let blocked = |reason| HistoryState { blocked: reason, ..HistoryState::default() };
    let seen = match read_inspection(&input.helper, &input.env, &input.session_id, &input.workspace, signal, true).await {
        Ok(seen) => seen,
        Err(InspectionFailure::Rejected(HistoryRejection::Unsupported, _)) => return blocked(None),
        Err(InspectionFailure::Rejected(HistoryRejection::SourceMissing, _)) => return blocked(Some(HistoryBlocked::SourceMissing)),
        Err(_) => return blocked(Some(HistoryBlocked::NotReady)),
    };
    let whole = seen.has_conversation_messages.or_else(|| seen.messages.map(|messages| conversation_length(&messages) > 0));
    let Some(whole) = whole else { return blocked(Some(HistoryBlocked::NotReady)) };
    HistoryState { fork: Some((whole, true)), rewind: None, head: Some(seen.head), blocked: (input.blocked)() }
}

/// The message a fork at this anchor ends with, when the anchor is one this module could have made.
fn anchor_end(anchor: &HistoryAnchor) -> Option<&str> {
    let end = anchor.data.as_ref().and_then(|data| data.get("lastMessageId")).and_then(Value::as_str);
    end.filter(|end| anchor.fork && anchor.fork_boundary == Some(HistoryBoundary::AfterTurn) && !end.is_empty())
}

pub struct ClaudeForkInput {
    pub helper: ClaudeHistoryHelper,
    pub env: Env,
    pub session_id: String,
    pub workspace: String,
    pub blocked: BlockedFn,
    pub anchor: Option<HistoryAnchor>,
    pub expected_head: Option<Option<String>>,
    /// The caller's own cancellation. It counts only until the fork is asked for.
    pub signal: Option<AbortSignal>,
    /// Ends with whoever owns this call (the adapter). It stops every helper run, the fork included: a fork cut short is unknown, never repeated.
    pub lifetime: Option<AbortSignal>,
}

/// Forks the whole session, or through the turn an anchor names. The source is
/// only read. `Applied` is returned once the new session has been read back
/// with the number of messages it must have.
pub async fn claude_fork_history(input: ClaudeForkInput) -> HistoryResult {
    let ClaudeForkInput { helper, env, session_id, workspace, blocked, anchor, .. } = &input;
    let cancelled = || input.signal.as_ref().is_some_and(AbortSignal::is_aborted);
    if cancelled() {
        return HistoryResult::rejected(HistoryRejection::Cancelled);
    }
    let end = anchor.as_ref().and_then(anchor_end);
    if anchor.is_some() && end.is_none() {
        return HistoryResult::refused(HistoryRejection::AnchorUnavailable, "The anchor does not allow this operation");
    }
    if anchor.as_ref().is_some_and(|anchor| anchor.session_id != *session_id) {
        return HistoryResult::refused(HistoryRejection::AnchorUnavailable, "The anchor belongs to another session");
    }
    if let Some(busy) = blocked() {
        return HistoryResult::rejected(busy.into());
    }

    let reading = either(input.signal.as_ref(), input.lifetime.as_ref());
    let seen = inspect(helper, env, session_id, workspace, reading).await;
    // Nothing has been asked to change yet: a lost inspection is only "not now".
    if cancelled() {
        return HistoryResult::rejected(HistoryRejection::Cancelled);
    }
    let (messages, head) = match seen {
        Ok(seen) => seen,
        Err(InspectionFailure::Lost(detail)) => return HistoryResult::refused(HistoryRejection::NotReady, &detail),
        Err(InspectionFailure::Rejected(reason, detail)) => return HistoryResult::refused(reason, &detail),
    };
    if input.expected_head.as_ref().is_some_and(|expected| expected.as_ref() != Some(&head)) {
        return HistoryResult::rejected(HistoryRejection::SourceChanged);
    }
    let mut kept = conversation_length(&messages);
    if let (Some(anchor), Some(end)) = (anchor, end) {
        // Both ends of the turn must still be on the session's own chain, in order.
        let find = |uuid: &str, kind| messages.iter().position(|message| message.uuid == uuid && message.kind == kind);
        match (find(&anchor.input_id, MessageType::User), find(end, MessageType::Assistant)) {
            (Some(from), Some(to)) if to > from => kept = conversation_length(&messages[..=to]),
            _ => return HistoryResult::refused(HistoryRejection::AnchorUnavailable, "The anchor is no longer in this session's history"),
        }
    } else if kept == 0 {
        return HistoryResult::refused(HistoryRejection::NotReady, "There is no history to fork yet");
    }
    if cancelled() {
        return HistoryResult::rejected(HistoryRejection::Cancelled);
    }
    if let Some(busy) = blocked() {
        return HistoryResult::rejected(busy.into());
    }

    // Never repeated and never cancelled once started: a fork that was asked for may exist.
    let request = ClaudeHistoryRequest {
        operation: "fork",
        session_id: session_id.clone(),
        workspace: workspace.clone(),
        summary_only: false,
        expected_head: Some(head),
        up_to_message_id: end.map(str::to_owned),
    };
    let outcome = helper(request, env.clone(), input.lifetime.clone()).await;
    let outcome = outcome.unwrap_or_else(|error| ClaudeHistoryHelperOutcome::Lost(error.message().to_owned()));
    log_helper("fork", session_id, &outcome);
    let forked = match outcome {
        ClaudeHistoryHelperOutcome::NotStarted(detail) => return HistoryResult::refused(HistoryRejection::NotReady, &detail),
        ClaudeHistoryHelperOutcome::Lost(detail) => return HistoryResult::unknown(detail, None),
        // The helper validates again before it calls the SDK. Only what it reports from there on may have written.
        ClaudeHistoryHelperOutcome::Reply(ClaudeHistoryReply::Refused { phase: "fork", message, .. }) => return HistoryResult::unknown(message, None),
        ClaudeHistoryHelperOutcome::Reply(ClaudeHistoryReply::Refused { code, message, .. }) => return HistoryResult::refused(refusal(&code), &message),
        ClaudeHistoryHelperOutcome::Reply(ClaudeHistoryReply::Ok { session_id, .. }) => session_id,
    };
    if forked == *session_id {
        return HistoryResult::unknown("Claude history helper did not return a distinct session for the fork".to_owned(), None);
    }

    // The fork exists. Read it back; a failure from here on never means "nothing happened".
    let (copy, head) = match inspect(helper, env, &forked, workspace, input.lifetime.clone()).await {
        Ok(copy) => copy,
        Err(InspectionFailure::Lost(detail) | InspectionFailure::Rejected(_, detail)) => return HistoryResult::unknown(detail, Some(forked.clone())),
    };
    let copied = conversation_length(&copy);
    if copied != kept {
        return HistoryResult::unknown(format!("The fork holds {copied} messages, not {kept}"), Some(forked.clone()));
    }
    let boundary = if anchor.is_some() { HistoryBoundary::AfterTurn } else { HistoryBoundary::Whole };
    HistoryResult::Applied { session_id: forked, head: Some(head), boundary, excluded_input_ids: None }
}
