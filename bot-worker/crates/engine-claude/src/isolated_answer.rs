//! `src/codex/claude-isolated-answer.ts`
//!
//! One model answer with nothing of this computer in it: no tools, MCP
//! servers, hooks, settings files, memory, instructions, skills, workspace or
//! session. A CLI that does not know one of these options exits instead of
//! running without it, and what the CLI reports about itself is checked before
//! any answer is accepted.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::errors::with_failed_turn_usage;
use tb_engine_api::{AdapterUsage, IsolatedAnswerInput, IsolatedAnswerResult};
use tb_engine_kit::{ChildProcess, Env, StdoutLineBuffer, TextTail, Utf8Decoder};
use tb_js::abort::ListenerGuard;
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::string::{head16, len16, trim};
use tb_js::timer::{Timer, set_timeout};
use tb_js::{Deferred, JsError, Promise, Res, Value, fs, hash, path, re};

use crate::kill::{KillOptions, kill_side_tree};

pub const ISOLATED_ANSWER_ERROR: &str = "IsolatedAnswerError";

/// `code` is `engine_outdated`, `isolation_failed`, `timeout`, `cancelled` or
/// `failed`; without a message the code is the message.
pub fn isolated_answer_error(code: &str, message: Option<&str>) -> JsError {
    JsError::class(&[ISOLATED_ANSWER_ERROR], message.unwrap_or(code)).with_code(code)
}

pub const ISOLATED_ANSWER_TIMEOUT_MS: u64 = 3 * 60_000;
const EXIT_GRACE_MS: u64 = 2_000;
const MAX_STDOUT_CHARS: usize = 8 * 1024 * 1024;
const MAX_STDERR_CHARS: usize = 8 * 1024;

pub fn claude_isolated_answer_args(instructions: &str, model: Option<&str>, effort: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "-p",
        "--verbose",
        "--output-format",
        "stream-json",
        "--safe-mode",
        "--restricted",
        "--tools",
        "",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--setting-sources",
        "",
        "--permission-mode",
        "dontAsk",
        "--no-chrome",
        "--no-session-persistence",
    ];
    for (flag, value) in [("--effort", effort), ("--model", model)] {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            args.extend([flag, value]);
        }
    }
    args.extend(["--system-prompt", instructions]);
    args.into_iter().map(str::to_owned).collect()
}

/// Claude Code expands `@path` and a leading `/command` in a prompt by itself,
/// even with no tools: the file's content goes to the model. Outside text is
/// therefore only ever passed as JSON, where every `@` is written as an escape.
/// Nothing is lost for the model and nothing is left for the CLI to expand.
pub fn isolated_prompt(value: &Value) -> String {
    stringify(value).replace('@', "\\u0040")
}

pub fn isolated_child_env(env: &Env) -> Env {
    let mut env = env.clone();
    let host = re!("^(?:TAROBOT|TAROBIRD|TAROCUB|CODEX_TELEGRAM|TELEGRAM|LARK)_", "i");
    env.retain(|name| !host.test(name));
    env
}

fn frame_usage(frame: &Value) -> Option<AdapterUsage> {
    let cost_usd = frame.f64_prop("total_cost_usd").filter(|value| value.is_finite() && *value >= 0.0);
    let usage = frame.prop("usage").filter(|usage| usage.is_object() || usage.is_array());
    if usage.is_none() && cost_usd.is_none() {
        return None;
    }
    let count = |key: &str| usage.and_then(|v| v.prop(key)).and_then(tb_js::json::safe_integer).unwrap_or(0).max(0) as u64;
    let cached = count("cache_read_input_tokens") + count("cache_creation_input_tokens");
    Some(AdapterUsage {
        input_tokens: count("input_tokens"),
        output_tokens: count("output_tokens"),
        cached_tokens: Some(if cached < (1_u64 << 53) { cached } else { 0 }),
        cost_usd,
        ..AdapterUsage::default()
    })
}

fn is_empty_list(value: Option<&Value>) -> bool {
    value.and_then(Value::as_array).is_some_and(Vec::is_empty)
}

pub struct ClaudeIsolatedAnswer<'a> {
    pub input: &'a IsolatedAnswerInput,
    /// Starts the CLI with these arguments, folder and environment.
    pub spawn: &'a dyn Fn(Vec<String>, String, Env) -> Res<ChildProcess>,
    pub env: &'a Env,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub timeout_ms: Option<u64>,
}

pub async fn run_claude_isolated_answer(request: ClaudeIsolatedAnswer<'_>) -> Res<IsolatedAnswerResult> {
    let cancelled = || request.input.abort_signal.is_aborted().then(|| isolated_answer_error("cancelled", None)).map_or(Ok(()), Err);
    cancelled()?;
    // A new empty folder each time, so there is no project to discover.
    let cwd = path::join(&[&path::tmp(), &format!("tarobird-answer-{}", hash::random_hex(6))]);
    fs::mkdir(&cwd, Some(0o700)).await?;
    let result = match cancelled() {
        Ok(()) => match start(&request, &cwd) {
            Ok(answer) => answer.await,
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    };
    let _ = fs::rm_all_retry(&cwd, 3, 100).await;
    result
}

struct Run {
    child: ChildProcess,
    answer: Deferred<IsolatedAnswerResult>,
    outcome: RefCell<Option<Res<IsolatedAnswerResult>>>,
    verified: Cell<bool>,
    closed: Cell<bool>,
    received: Cell<usize>,
    lines: RefCell<(Utf8Decoder, StdoutLineBuffer)>,
    stderr: RefCell<TextTail>,
    timer: RefCell<Option<Timer>>,
    grace: RefCell<Option<Timer>>,
    abort: RefCell<Option<ListenerGuard>>,
}

fn start(request: &ClaudeIsolatedAnswer<'_>, cwd: &str) -> Res<Promise<IsolatedAnswerResult>> {
    let args = claude_isolated_answer_args(&request.input.instructions, request.model, request.effort);
    let child = (request.spawn)(args, cwd.to_owned(), isolated_child_env(request.env))?;
    let run = Rc::new(Run {
        child: child.clone(),
        answer: Deferred::new(),
        outcome: RefCell::default(),
        verified: Cell::new(false),
        closed: Cell::new(false),
        received: Cell::new(0),
        lines: RefCell::new((Utf8Decoder::new(), StdoutLineBuffer::new(|_| false))),
        stderr: RefCell::new(TextTail::new(MAX_STDERR_CHARS)),
        timer: RefCell::default(),
        grace: RefCell::default(),
        abort: RefCell::default(),
    });
    let this = Rc::downgrade(&run);
    *run.timer.borrow_mut() = Some(set_timeout(request.timeout_ms.unwrap_or(ISOLATED_ANSWER_TIMEOUT_MS), move || {
        if let Some(run) = this.upgrade() {
            run.fail("timeout", None, None);
        }
    }));
    let this = Rc::downgrade(&run);
    *run.abort.borrow_mut() = Some(request.input.abort_signal.on_abort(move |_| {
        if let Some(run) = this.upgrade() {
            run.fail("cancelled", None, None);
        }
    }));
    let this = run.clone();
    child.stdout().on_data(move |chunk| this.on_stdout(chunk));
    let this = run.clone();
    child.stderr().on_data(move |chunk| this.stderr.borrow_mut().push(chunk));
    child.stdin().on_error(|_| {});
    let this = run.clone();
    child.on_error(move |error| {
        this.closed.set(true);
        this.fail("failed", Some(error.message()), None);
        this.deliver();
    });
    let this = run.clone();
    child.on_close(move |exit| this.on_close(exit.code));
    child.stdin().end_with(isolated_prompt(&request.input.input));
    Ok(run.answer.promise())
}

impl Run {
    fn settle(self: &Rc<Self>, next: Res<IsolatedAnswerResult>) {
        if self.outcome.borrow().is_some() {
            return;
        }
        let failed = next.is_err();
        *self.outcome.borrow_mut() = Some(next);
        self.timer.borrow_mut().take();
        self.abort.borrow_mut().take();
        if self.closed.get() {
            return self.deliver();
        }
        // A finished answer lets the process leave on its own; anything else ends it now.
        if failed {
            kill_side_tree(self.child.pid(), KillOptions::default());
        }
        let this = self.clone();
        *self.grace.borrow_mut() = Some(set_timeout(EXIT_GRACE_MS, move || {
            kill_side_tree(this.child.pid(), KillOptions::default());
            this.deliver();
        }));
    }

    fn deliver(&self) {
        let grace = self.grace.borrow_mut().take();
        if let Some(outcome) = self.outcome.borrow().clone() {
            self.answer.settle(outcome);
        }
        drop(grace);
    }

    fn fail(self: &Rc<Self>, code: &str, message: Option<&str>, usage: Option<&AdapterUsage>) {
        self.settle(Err(with_failed_turn_usage(isolated_answer_error(code, message), usage)));
    }

    fn on_frame(self: &Rc<Self>, frame: &Value) {
        match frame.str_prop("type") {
            Some("system") if frame.str_prop("subtype") == Some("init") => {
                self.verified.set(is_empty_list(frame.prop("tools")) && is_empty_list(frame.prop("mcp_servers")));
                if !self.verified.get() {
                    self.fail("isolation_failed", None, None);
                }
            }
            Some("control_request") => self.fail("isolation_failed", None, None),
            Some("assistant") => {
                let content = frame.prop("message").and_then(|message| message.arr_prop("content"));
                let passive = |block: &Value| matches!(block.str_prop("type"), Some("text" | "thinking" | "redacted_thinking"));
                if !self.verified.get() || !content.is_some_and(|content| content.iter().all(passive)) {
                    self.fail("isolation_failed", None, None);
                }
            }
            Some("result") => {
                let usage = frame_usage(frame);
                let text = frame.str_prop("result");
                if frame.str_prop("subtype") == Some("success")
                    && frame.bool_prop("is_error") != Some(true)
                    && let Some(text) = text
                {
                    if !self.verified.get() {
                        return self.fail("isolation_failed", None, usage.as_ref());
                    }
                    return self.settle(Ok(IsolatedAnswerResult { text: text.to_owned(), usage }));
                }
                let errors = || frame.arr_prop("errors").into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join("; ");
                let detail = text.map_or_else(errors, str::to_owned);
                let detail = Some(head16(&detail, 2_000)).filter(|detail| !detail.is_empty()).unwrap_or("Claude returned no answer");
                self.fail("failed", Some(detail), usage.as_ref());
            }
            _ => {}
        }
    }

    fn on_stdout(self: &Rc<Self>, chunk: &[u8]) {
        if self.outcome.borrow().is_some() {
            return;
        }
        let text = self.lines.borrow_mut().0.write(chunk);
        self.received.set(self.received.get() + len16(&text));
        if self.received.get() > MAX_STDOUT_CHARS {
            return self.fail("failed", Some("Claude output is too large"), None);
        }
        let lines = self.lines.borrow_mut().1.push(&text);
        for line in lines {
            if self.outcome.borrow().is_some() {
                return;
            }
            if let Ok(frame) = parse(trim(&line)) {
                self.on_frame(&frame);
            }
        }
    }

    fn on_close(self: &Rc<Self>, code: Option<i64>) {
        self.closed.set(true);
        if self.outcome.borrow().is_none() {
            let stderr = self.stderr.borrow().text().to_owned();
            if re!("unknown option|unknown argument|unrecognized (?:option|argument)", "i").test(&stderr) {
                self.fail("engine_outdated", None, None);
            } else {
                let exit = || format!("Claude exited with code {}", code.map_or_else(|| "unknown".to_owned(), |code| code.to_string()));
                let detail = Some(trim(&stderr).to_owned()).filter(|detail| !detail.is_empty()).unwrap_or_else(exit);
                self.fail("failed", Some(&detail), None);
            }
        }
        self.deliver();
    }
}
