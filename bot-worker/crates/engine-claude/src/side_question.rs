//! `src/codex/claude-side-question.ts`
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use indexmap::IndexMap;
use tb_engine_kit::adapter_account_quota::{read_platform_env, resolve_platform_home};
use tb_engine_kit::paths::HOST;
use tb_engine_kit::{ChildProcess, Env, Exit, Platform, StdoutLineBuffer, TextTail, Utf8Decoder};
use tb_js::abort::ListenerGuard;
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::string::{is_uuid, len16, trim};
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value, fs, hash, json, obj, re};

use crate::kill::{KillOptions, kill_side_tree};

/// Native Claude Code side questions (`control_request` subtype
/// `side_question`, Claude Code 2.1.x stream-json). The CLI answers from the
/// live session messages with no tools and never writes the exchange to the
/// transcript; the caller supplies earlier side exchanges as `history`.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeSideExchange {
    pub question: String,
    pub response: String,
}

/// The CLI returns its own timeout error after 11 minutes.
pub const CLAUDE_SIDE_QUESTION_TIMEOUT_MS: u64 = 12 * 60_000;
const SIDE_HISTORY_EXCHANGES: usize = 40;
const SIDE_HISTORY_CHARS: usize = 200_000;
const MAX_LINE_CHARS: usize = 8 * 1024 * 1024;
const MAX_STDERR_CHARS: usize = 8 * 1024;

/// The process carrying a side question exited or was replaced. A side
/// question has no tools, so it can be asked again elsewhere without effects.
pub const SIDE_CHANNEL_CLOSED: &str = "ClaudeSideChannelClosedError";

/// `None` is the default message.
pub fn side_channel_closed(message: Option<&str>) -> JsError {
    JsError::class(&[SIDE_CHANNEL_CLOSED], message.unwrap_or("Claude side question channel closed"))
}

pub fn bounded_side_history(history: &[ClaudeSideExchange]) -> &[ClaudeSideExchange] {
    let length = |item: &ClaudeSideExchange| len16(&item.question) + len16(&item.response);
    let mut kept = &history[history.len().saturating_sub(SIDE_HISTORY_EXCHANGES)..];
    let mut size: usize = kept.iter().map(length).sum();
    while let [dropped, rest @ ..] = kept {
        if rest.is_empty() || size <= SIDE_HISTORY_CHARS {
            break;
        }
        size -= length(dropped);
        kept = rest;
    }
    kept
}

struct Waiter {
    answer: Deferred<String>,
    _timer: Timer,
    _abort: ListenerGuard,
}

struct Channel {
    write: Box<dyn Fn(Value)>,
    timeout_ms: u64,
    waiters: RefCell<IndexMap<String, Waiter>>,
}

impl Channel {
    fn finish(&self, request_id: &str, result: Res<String>) {
        let waiter = self.waiters.borrow_mut().shift_remove(request_id);
        if let Some(waiter) = waiter {
            waiter.answer.settle(result);
        }
    }

    fn cancel(&self, request_id: &str, error: &str) {
        if self.waiters.borrow().contains_key(request_id) {
            (self.write)(json!({ "type": "control_cancel_request", "request_id": request_id }));
            self.finish(request_id, Err(JsError::new(error)));
        }
    }
}

/// Correlates side questions with control responses on one stream-json process.
#[derive(Clone)]
pub struct ClaudeSideQuestionChannel(Rc<Channel>);

impl ClaudeSideQuestionChannel {
    pub fn new(write: impl Fn(Value) + 'static) -> Self {
        Self::with_timeout(write, CLAUDE_SIDE_QUESTION_TIMEOUT_MS)
    }

    pub fn with_timeout(write: impl Fn(Value) + 'static, timeout_ms: u64) -> Self {
        Self(Rc::new(Channel { write: Box::new(write), timeout_ms, waiters: RefCell::default() }))
    }

    pub fn pending_count(&self) -> usize {
        self.0.waiters.borrow().len()
    }

    pub fn ask(&self, question: &str, history: &[ClaudeSideExchange], signal: &AbortSignal) -> Promise<String> {
        if let Err(reason) = signal.throw_if_aborted() {
            return Promise::rejected(reason);
        }
        let request_id = format!("tarobot-side-{}", hash::uuid());
        let cancel = |error: &'static str| {
            let (channel, id) = (Rc::downgrade(&self.0), request_id.clone());
            move || {
                if let Some(channel) = Weak::upgrade(&channel) {
                    channel.cancel(&id, error);
                }
            }
        };
        let aborted = cancel("cancelled");
        let answer = Deferred::new();
        let waiter = Waiter {
            answer: answer.clone(),
            _timer: set_timeout(self.0.timeout_ms, cancel("Claude side question timed out")),
            _abort: signal.on_abort(move |_| aborted()),
        };
        self.0.waiters.borrow_mut().insert(request_id.clone(), waiter);
        let history = bounded_side_history(history);
        let history =
            (!history.is_empty()).then(|| history.iter().map(|item| json!({ "question": item.question, "response": item.response })).collect::<Vec<_>>());
        let request = obj! { "subtype": "side_question", "question": question, "history" ?: history };
        (self.0.write)(json!({ "type": "control_request", "request_id": request_id, "request": request }));
        answer.promise()
    }

    /// Consumes only this channel's response and progress frames.
    pub fn handle(&self, frame: &Value) -> bool {
        let known = |id: Option<&str>| id.is_some_and(|id| self.0.waiters.borrow().contains_key(id));
        let response = frame.prop("response").filter(|response| response.is_object());
        let request_id = response.and_then(|response| response.str_prop("request_id"));
        match frame.str_prop("type") {
            Some("control_request_progress") => known(frame.str_prop("request_id")) || known(request_id),
            Some("control_response") => {
                let (Some(response), Some(request_id)) = (response, request_id.filter(|id| known(Some(id)))) else { return false };
                let result = if response.str_prop("subtype") == Some("success") {
                    let answer = response.prop("response").and_then(|answer| answer.str_prop("response"));
                    answer.map(str::to_owned).ok_or_else(|| JsError::new("Claude returned no side answer"))
                } else {
                    Err(JsError::new(response.str_prop("error").filter(|error| !error.is_empty()).unwrap_or("Claude side question failed")))
                };
                self.0.finish(request_id, result);
                true
            }
            _ => false,
        }
    }

    pub fn fail_all(&self, error: &JsError) {
        let waiters = std::mem::take(&mut *self.0.waiters.borrow_mut());
        for waiter in waiters.into_values() {
            waiter.answer.reject(error.clone());
        }
    }
}

pub struct SideProcessArgs<'a> {
    pub source_session_id: &'a str,
    pub fork_session_id: &'a str,
    pub effort: Option<&'a str>,
    pub model: Option<&'a str>,
    pub workspace_path: Option<&'a str>,
    pub append_system_prompt_file: Option<&'a str>,
}

/// Arguments for an isolated, unpersisted fork used only for side questions:
/// no tools, no MCP servers, no settings-file hooks, never a user turn.
pub fn claude_side_process_args(input: &SideProcessArgs) -> Vec<String> {
    let mut args = vec![
        "-p",
        "--verbose",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--resume",
        input.source_session_id,
        "--fork-session",
        "--session-id",
        input.fork_session_id,
        "--no-session-persistence",
        "--restricted",
        "--tools",
        "",
        "--strict-mcp-config",
        "--permission-mode",
        "plan",
        "--no-chrome",
    ];
    let optional = [
        ("--effort", input.effort),
        ("--model", input.model),
        ("--add-dir", input.workspace_path),
        ("--append-system-prompt-file", input.append_system_prompt_file),
    ];
    for (flag, value) in optional {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            args.extend([flag, value]);
        }
    }
    args.into_iter().map(str::to_owned).collect()
}

struct Side {
    child: ChildProcess,
    channel: ClaudeSideQuestionChannel,
    config_dir: String,
    session_id: String,
    on_exit: Option<Box<dyn Fn()>>,
    exited: Cell<bool>,
    disposed: Cell<bool>,
    lines: RefCell<(Utf8Decoder, StdoutLineBuffer)>,
    stderr: RefCell<TextTail>,
}

/// One dedicated side process. Created only when the parent session has no
/// live worker; it is never registered as a session worker.
#[derive(Clone)]
pub struct ClaudeSideProcess(Rc<Side>);

impl ClaudeSideProcess {
    /// `config_dir` and `session_id` name what an unpersisted fork might leave.
    pub fn new(child: ChildProcess, config_dir: String, session_id: String, on_exit: Option<Box<dyn Fn()>>) -> Self {
        let side = Rc::new_cyclic(|side: &Weak<Side>| {
            let writer = side.clone();
            Side {
                child: child.clone(),
                channel: ClaudeSideQuestionChannel::new(move |payload| {
                    if let Some(side) = writer.upgrade() {
                        side.write(&payload);
                    }
                }),
                config_dir,
                session_id,
                on_exit,
                exited: Cell::new(false),
                disposed: Cell::new(false),
                lines: RefCell::new((Utf8Decoder::new(), StdoutLineBuffer::new(|_| false))),
                stderr: RefCell::new(TextTail::new(MAX_STDERR_CHARS)),
            }
        });
        // The process may outlive the last question: its listeners keep it known until it closes.
        let this = side.clone();
        child.stdout().on_data(move |chunk| this.on_stdout(chunk));
        let this = side.clone();
        child.stderr().on_data(move |chunk| this.stderr.borrow_mut().push(chunk));
        let this = side.clone();
        child.stdin().on_error(move |error| this.exit(error.clone()));
        let this = side.clone();
        child.on_error(move |error| this.exit(error.clone()));
        let this = side.clone();
        child.on_close(move |exit| this.exit(this.exit_error(exit)));
        Self(side)
    }

    pub fn channel(&self) -> &ClaudeSideQuestionChannel {
        &self.0.channel
    }

    pub fn exited(&self) -> bool {
        self.0.exited.get()
    }

    pub fn same(&self, other: &ClaudeSideProcess) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub async fn dispose(&self) -> Res {
        let side = &self.0;
        if side.disposed.replace(true) {
            return Ok(());
        }
        side.exit(JsError::new("expired"));
        kill_side_tree(side.child.pid(), KillOptions::default());
        let remaining = remove_claude_session_residue(&side.config_dir, &side.session_id).await;
        if !remaining.is_empty() {
            return Err(JsError::new(format!("Claude side fork cleanup failed: {} item(s) remain", remaining.len())));
        }
        Ok(())
    }
}

impl Side {
    fn exit_error(&self, exit: Exit) -> JsError {
        if re!("no conversation found|session .*not found", "i").test(self.stderr.borrow().text()) {
            return JsError::new("no_main_session");
        }
        let code = exit.code.map(|code| format!(" with code {code}")).unwrap_or_default();
        side_channel_closed(Some(&format!("Claude side process exited{code}")))
    }

    fn exit(&self, error: JsError) {
        if self.exited.replace(true) {
            return;
        }
        self.channel.fail_all(&error);
        if let Some(on_exit) = &self.on_exit {
            on_exit();
        }
    }

    fn write(self: &Rc<Self>, payload: &Value) {
        if self.exited.get() {
            return;
        }
        let written = self.child.stdin().write(stringify(payload) + "\n");
        let this = Rc::downgrade(self);
        tb_js::spawn(async move {
            if let Err(error) = written.await
                && let Some(this) = this.upgrade()
            {
                this.exit(error);
            }
        });
    }

    fn on_stdout(self: &Rc<Self>, chunk: &[u8]) {
        let lines = {
            let (decoder, buffer) = &mut *self.lines.borrow_mut();
            let lines = buffer.push(&decoder.write(chunk));
            if lines.is_empty() && buffer.pending_length() > MAX_LINE_CHARS {
                buffer.clear();
            }
            lines
        };
        for line in lines {
            let line = trim(&line);
            if !line.is_empty() {
                self.on_line(line);
            }
        }
    }

    fn on_line(self: &Rc<Self>, line: &str) {
        let Ok(frame) = parse(line) else { return };
        if self.channel.handle(&frame) || frame.str_prop("type") != Some("control_request") {
            return;
        }
        // The fork has no tools; any permission or host request is refused.
        let Some(request_id) = frame.str_prop("request_id") else { return };
        let subtype = frame.prop("request").and_then(|request| request.str_prop("subtype"));
        self.write(&if subtype == Some("can_use_tool") {
            json!({ "type": "control_response", "response": { "subtype": "success", "request_id": request_id, "response": { "behavior": "deny", "message": "Side conversations are read-only." } } })
        } else {
            json!({ "type": "control_response", "response": { "subtype": "error", "request_id": request_id, "error": "Unsupported control request" } })
        });
    }
}

pub fn resolve_claude_config_dir(env: &Env, platform: Platform) -> String {
    match read_platform_env(env, "CLAUDE_CONFIG_DIR", platform).map(trim).filter(|dir| !dir.is_empty()) {
        Some(configured) => configured.to_owned(),
        None => HOST.join(&[&resolve_platform_home(env, platform), ".claude"]),
    }
}

/// Whether an owned entry is still present after removal.
async fn remains_after_removal(target: &str) -> bool {
    match fs::lstat(target).await {
        Ok(info) if !info.is_symlink => {}
        _ => return false,
    }
    let _ = fs::rm_all(target).await;
    fs::lstat(target).await.is_ok()
}

/// Removes any transcript state of an unpersisted fork, should the CLI have
/// written some anyway. Only exact entries named by the generated UUID under
/// the engine config directory are touched; symbolic links are never followed.
/// Returns what is still there.
pub async fn remove_claude_session_residue(config_dir: &str, session_id: &str) -> Vec<String> {
    if !is_uuid(session_id) {
        return Vec::new();
    }
    let projects = HOST.join(&[config_dir, "projects"]);
    let mut targets = Vec::new();
    for entry in fs::read_dir(&projects).await.unwrap_or_default() {
        if entry.is_dir {
            targets.push(HOST.join(&[&projects, &entry.name, &format!("{session_id}.jsonl")]));
            targets.push(HOST.join(&[&projects, &entry.name, session_id]));
        }
    }
    targets.push(HOST.join(&[config_dir, "session-env", session_id]));
    let mut remaining = Vec::new();
    for target in targets {
        if remains_after_removal(&target).await {
            remaining.push(target);
        }
    }
    remaining
}
