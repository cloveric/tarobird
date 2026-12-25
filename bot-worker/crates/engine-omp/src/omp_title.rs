//! `src/codex/omp-title.ts`: a conversation title is one question to the model
//! in an OMP process of its own, with everything OMP could load or offer
//! switched off: tools, MCP servers, extensions, skills, rules, context files
//! and its own title writer. Nothing is saved.
//!
//! The native side question (`/btw`) is not used. Since OMP 19.8.2 it can run
//! `read`, `grep` and `glob`, it sends the whole conversation, and the question
//! stays in the conversation's `/btw` history.
//!
//! OMP refuses an option it does not know and exits, so a version that lacks
//! one of these cannot start this process.
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use tb_engine_api::AdapterUsage;
use tb_engine_api::errors::with_failed_turn_usage;
use tb_engine_kit::{Env, SpawnFn};
use tb_engine_pi::pi_turn_mapper::{add_pi_usage, is_pi_assistant_message, pi_message_text};
use tb_js::json::ValueExt;
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value};

use crate::omp_rpc_client::{KillProcessTreeFn, OMP_RPC_COMMAND_ERROR, OmpLaunchSpec, OmpRpcClient, OmpRpcClientOptions};

pub const OMP_TITLE_ARGS: [&str; 9] = [
    "--no-session",
    "--no-tools",
    "--no-extensions",
    "--no-skills",
    "--no-rules",
    "--no-context-files",
    "--no-title",
    "--no-lsp",
    // Not `off`: for a model it does not know, OMP first sends the provider test questions to find out how to switch thinking off.
    "--thinking=low",
];
const SYSTEM: &str = "You write a short title for a conversation from the excerpts you are given. You have no tools. Answer with the requested JSON only.";
/// The process is new each time; the caller's own deadline is the shorter one.
const STARTUP_TIMEOUT_MS: u64 = 10_000;
const EXIT_WAIT_MS: u64 = 2_000;

pub const OMP_TITLE_ERROR: &str = "OmpTitleError";

fn failed() -> JsError {
    JsError::class(&[OMP_TITLE_ERROR], "failed")
}

/// This process or model can never write a title, so asking again will not help.
fn unsupported() -> JsError {
    JsError::class(&[OMP_TITLE_ERROR], "unsupported")
}

fn failure(error: JsError) -> JsError {
    if error.is(OMP_TITLE_ERROR) { error } else { failed() }
}

pub struct OmpTitleOptions {
    pub launch: OmpLaunchSpec,
    pub cwd: String,
    pub env: Env,
    /// Provider and model id of the conversation. Absent: the model a new OMP process starts with.
    pub model: Option<(String, String)>,
    pub signal: Option<AbortSignal>,
    pub spawn_fn: Option<SpawnFn>,
    pub kill_process_tree_fn: Option<KillProcessTreeFn>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OmpTitleAnswer {
    pub text: String,
    pub usage: Option<AdapterUsage>,
}

#[derive(Clone, Copy, PartialEq)]
enum End {
    Done,
    Refused,
}

/// What the process has reported.
#[derive(Default)]
struct Progress {
    settled: Deferred<End>,
    replies: RefCell<Vec<Value>>,
}

fn is_tool_event(event: &Value) -> bool {
    let kind = event.str_prop("type").unwrap_or_default();
    let update = || event.prop("assistantMessageEvent").and_then(|update| update.str_prop("type"));
    kind.starts_with("tool_") || (kind == "message_update" && update().is_some_and(|update| update.starts_with("toolcall_")))
}

impl Progress {
    fn receive(&self, event: &Value, client: &OmpRpcClient) {
        let kind = event.str_prop("type").unwrap_or_default();
        // No tool exists in this process. Anything that looks like one ends it at once,
        // and so does a retry or a switch to another model: one attempt only.
        if is_tool_event(event) || matches!(kind, "auto_retry_start" | "retry_fallback_applied") {
            self.settled.resolve(End::Refused);
            return stop(client);
        }
        match kind {
            "message_end" => {
                if let Some(message) = event.prop("message").filter(|message| is_pi_assistant_message(Some(message))) {
                    self.replies.borrow_mut().push(message.clone());
                }
            }
            "agent_end" => {
                self.settled.resolve(End::Done);
            }
            _ => {}
        }
    }

    /// What the model was paid for.
    fn usage(&self) -> Option<AdapterUsage> {
        self.replies.borrow().iter().fold(None, |total, reply| add_pi_usage(total, reply.prop("usage")))
    }

    /// The text of the only reply, when it is a finished one without a tool call.
    fn answer(&self) -> Option<String> {
        let replies = self.replies.borrow();
        let [reply] = replies.as_slice() else { return None };
        let calls_tool = reply.arr_prop("content").is_some_and(|content| content.iter().any(|part| part.str_prop("type") == Some("toolCall")));
        (reply.str_prop("stopReason") == Some("stop") && !calls_tool).then(|| pi_message_text(Some(reply)))
    }
}

/// A process that has ended is not signalled: its number may be another's by now.
fn stop(client: &OmpRpcClient) {
    if client.exited().peek().is_none() {
        client.terminate();
    }
}

/// Nothing in this process is worth an orderly end, and a new message may be waiting.
async fn end(client: &OmpRpcClient) {
    stop(client);
    tokio::select! {
        _ = client.exited() => {}
        () = tb_js::time::sleep(EXIT_WAIT_MS) => {}
    }
}

struct Inner {
    client: OmpRpcClient,
    progress: Rc<Progress>,
    asked: Cell<bool>,
    disposal: OnceCell<Promise<()>>,
}

#[derive(Clone)]
pub struct OmpTitleProcess(Rc<Inner>);

/// Starts the process and selects the model. The model has not been asked
/// anything when this resolves. Once begun it runs to its end: a caller that
/// stops waiting aborts `signal`.
pub fn open_omp_title(options: OmpTitleOptions) -> Promise<OmpTitleProcess> {
    Promise::start(open(options))
}

async fn open(options: OmpTitleOptions) -> Res<OmpTitleProcess> {
    let signal = options.signal;
    tb_js::abort::check(signal.as_ref())?;
    let progress = Rc::new(Progress::default());
    let events = progress.clone();
    let started = OmpRpcClient::start(OmpRpcClientOptions {
        launch: options.launch,
        cwd: options.cwd,
        env: options.env,
        mode: Some("rpc"),
        args: OMP_TITLE_ARGS.into_iter().chain(["--system-prompt", SYSTEM]).map(str::to_owned).collect(),
        startup_timeout_ms: Some(STARTUP_TIMEOUT_MS),
        signal: signal.clone(),
        on_event: Some(Rc::new(move |event, client| events.receive(event, client))),
        spawn_fn: options.spawn_fn,
        kill_process_tree_fn: options.kill_process_tree_fn,
    });
    let refused = |error: JsError| tb_js::abort::check(signal.as_ref()).err().unwrap_or_else(|| failure(error));
    // A start that fails has ended its process itself.
    let client = started.await.map_err(refused)?;
    let selecting = async {
        tb_js::abort::check(signal.as_ref())?;
        // By provider and id: OMP's `--model` option also accepts a similar name.
        if let Some((provider, model_id)) = &options.model {
            let withdrawn = async || match &signal {
                Some(signal) => signal.cancelled().await,
                None => std::future::pending().await,
            };
            let selected = tokio::select! {
                biased;
                selected = client.set_model(provider, model_id, Some("low")) => selected,
                reason = withdrawn() => Err(reason),
            };
            selected.map_err(|error| {
                // OMP answered that it does not have this model, for example because an extension provides it.
                let answered = error.is(OMP_RPC_COMMAND_ERROR) && !error.has_code("timeout") && client.alive();
                if answered { unsupported() } else { error }
            })?;
        }
        tb_js::abort::check(signal.as_ref())
    };
    if let Err(error) = selecting.await {
        end(&client).await;
        return Err(refused(error));
    }
    Ok(OmpTitleProcess(Rc::new(Inner { client, progress, asked: Cell::new(false), disposal: OnceCell::new() })))
}

impl OmpTitleProcess {
    /// One question, one answer. A second call is refused. Runs to its end even
    /// when nobody waits; aborting `signal` ends the process.
    pub fn ask(&self, text: &str, signal: AbortSignal) -> Promise<OmpTitleAnswer> {
        let (title, text) = (self.clone(), text.to_owned());
        Promise::start(async move { title.answer(text, signal).await })
    }

    /// Ends the process, whatever it is doing. Idempotent.
    pub fn dispose(&self) -> Promise<()> {
        if let Some(disposal) = self.0.disposal.get() {
            return disposal.clone();
        }
        let title = self.clone();
        let disposal = Promise::start(async move {
            end(&title.0.client).await;
            Ok(())
        });
        self.0.disposal.get_or_init(|| disposal).clone()
    }

    async fn answer(self, text: String, signal: AbortSignal) -> Res<OmpTitleAnswer> {
        let Inner { client, progress, asked, disposal } = &*self.0;
        if asked.get() || disposal.get().is_some() {
            return Err(failed());
        }
        asked.set(true);
        signal.throw_if_aborted()?;
        let peer = client.clone();
        let _withdrawn = signal.on_abort(move |_| stop(&peer));
        let asking = async {
            client.prompt(&text, Vec::new(), None, None).await?;
            let end = tokio::select! {
                biased;
                end = progress.settled.promise() => end?,
                _ = client.exited() => End::Refused,
            };
            signal.throw_if_aborted()?;
            progress.answer().filter(|_| end == End::Done).ok_or_else(failed)
        };
        match asking.await {
            Ok(text) => Ok(OmpTitleAnswer { text, usage: progress.usage() }),
            Err(error) => {
                stop(client);
                // Whatever the model was paid for is reported, also when the answer is refused.
                let error = signal.throw_if_aborted().err().unwrap_or_else(|| failure(error));
                Err(with_failed_turn_usage(error, progress.usage().as_ref()))
            }
        }
    }
}
