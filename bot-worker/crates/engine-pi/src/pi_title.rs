//! A conversation title is one question to the model in a Pi process of its
//! own. Everything Pi could load or offer is switched off: tools, extensions
//! (and the tools, commands and providers they register), MCP servers, skills,
//! prompt templates, context files and project-local files. Nothing is saved.
//!
//! Pi rejects an option it does not know and exits, so a version that lacks one
//! of these cannot start this process. Run against Pi 1.5.2 and 1.11.0 with a
//! loopback model and owner settings that widen the tool set (`defaultTools`, a
//! global extension that registers and activates a tool, an MCP server, a
//! skill, context files): the request carried no tools and only this system
//! prompt, no extension or MCP server started, and the agent directory was left
//! as it was. Without these options the same settings offered three tools.
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use tb_engine_api::AdapterUsage;
use tb_engine_api::errors::with_failed_turn_usage;
use tb_engine_kit::{Env, SpawnFn};
use tb_js::json::ValueExt;
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value, json};

use crate::pi_rpc_client::{KillProcessTreeFn, PI_RPC_COMMAND, PiLaunchSpec, PiRequestOptions, PiRpcClient, PiRpcClientOptions, is_pi_dialog};
use crate::pi_rpc_protocol::{PiExtensionUiResponse, PiModelRef, PiSessionEvent};
use crate::pi_turn_mapper::{add_pi_usage, is_pi_assistant_message, pi_message_text};

pub const PI_TITLE_ARGS: [&str; 8] =
    ["--no-session", "--no-tools", "--no-extensions", "--no-mcp", "--no-skills", "--no-prompt-templates", "--no-context-files", "--no-approve"];
const SYSTEM: &str = "You write a short title for a conversation from the excerpts you are given. You have no tools. Answer with the requested JSON only.";
/// The process is new each time; the caller's own deadline is the shorter one.
const STARTUP_TIMEOUT_MS: u64 = 10_000;
const COMMAND_TIMEOUT_MS: u64 = 5_000;

pub const PI_TITLE: &str = "PiTitleError";

fn failed() -> JsError {
    JsError::class(&[PI_TITLE], "failed")
}

/// This process or model can never write a title, so asking again will not help.
fn unsupported() -> JsError {
    JsError::class(&[PI_TITLE], "unsupported")
}

fn failure(error: JsError) -> JsError {
    if error.is(PI_TITLE) { error } else { failed() }
}

pub struct PiTitleOptions {
    pub launch: PiLaunchSpec,
    pub cwd: String,
    pub env: Env,
    /// The conversation's model. Absent: the model a new Pi process starts with.
    pub model: Option<PiModelRef>,
    pub signal: Option<AbortSignal>,
    pub spawn_fn: Option<SpawnFn>,
    pub kill_process_tree_fn: Option<KillProcessTreeFn>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiTitleAnswer {
    pub text: String,
    pub usage: Option<AdapterUsage>,
}

#[derive(Clone, Copy)]
enum End {
    Agent {
        will_retry: bool,
    },
    /// A tool or a retry.
    Refused,
}

/// What the process has reported.
#[derive(Default)]
struct Progress {
    settled: Deferred<End>,
    /// Every model reply of this process, as Pi reports each one when it ends.
    replies: RefCell<Vec<Value>>,
}

fn is_tool_event(event: &PiSessionEvent) -> bool {
    match event.kind() {
        "tool_execution_start" | "tool_execution_update" | "tool_execution_end" | "bash_execution_update" => true,
        "message_update" => {
            let update = event.raw.prop("assistantMessageEvent").and_then(|update| update.str_prop("type"));
            update.is_some_and(|kind| kind.starts_with("toolcall_"))
        }
        "turn_end" => event.raw.arr_prop("toolResults").is_some_and(|results| !results.is_empty()),
        _ => false,
    }
}

impl Progress {
    fn receive(&self, event: &PiSessionEvent, client: &PiRpcClient) {
        // No tool exists in this process. Anything that looks like one ends it at once.
        // One attempt only: a retry would outlive the caller's deadline.
        if is_tool_event(event) || event.kind() == "auto_retry_start" {
            self.settled.resolve(End::Refused);
            return client.terminate();
        }
        match event.kind() {
            "message_end" => {
                if let Some(message) = event.raw.prop("message").filter(|message| is_pi_assistant_message(Some(message))) {
                    self.replies.borrow_mut().push(message.clone());
                }
            }
            "agent_end" => {
                self.settled.resolve(End::Agent { will_retry: event.raw.prop("willRetry").is_some_and(ValueExt::truthy) });
            }
            _ => {}
        }
    }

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

struct Inner {
    client: PiRpcClient,
    progress: Rc<Progress>,
    asked: Cell<bool>,
    disposal: OnceCell<Promise<()>>,
}

#[derive(Clone)]
pub struct PiTitleProcess(Rc<Inner>);

/// The caller may wait for the process to be gone, so the orderly stop is bounded and awaited.
async fn close(client: &PiRpcClient) {
    let _ = client.close(Some(300)).await;
}

/// Starts the process and proves it is bare before any excerpt is written to
/// it. The model has not been asked anything when this resolves. Once begun it
/// runs to its end: a caller that stops waiting aborts `signal`.
pub fn open_pi_title(options: PiTitleOptions) -> Promise<PiTitleProcess> {
    Promise::start(open(options))
}

async fn open(options: PiTitleOptions) -> Res<PiTitleProcess> {
    let signal = options.signal;
    tb_js::abort::check(signal.as_ref())?;
    let (progress, started) = (Rc::new(Progress::default()), Rc::new(OnceCell::<PiRpcClient>::new()));
    let (events, spawned) = (progress.clone(), started.clone());
    let client_options = PiRpcClientOptions {
        args: PI_TITLE_ARGS.into_iter().chain(["--system-prompt", SYSTEM]).map(str::to_owned).collect(),
        startup_timeout_ms: Some(STARTUP_TIMEOUT_MS),
        signal: signal.clone(),
        spawn_fn: options.spawn_fn,
        kill_process_tree_fn: options.kill_process_tree_fn,
        on_spawned: Some(Box::new(move |client| {
            let _ = spawned.set(client.clone());
        })),
        // Nothing may be loaded that could ask; a dialog that still appears consents to nothing.
        on_extension_ui: Some(Rc::new(|request, peer| {
            if is_pi_dialog(request) {
                peer.respond_extension_ui(&PiExtensionUiResponse::cancelled(&request.id));
            }
        })),
        on_event: Some(Rc::new(move |event, client| events.receive(event, client))),
        ..PiRpcClientOptions::new(options.launch, options.cwd, options.env)
    };
    // At once, not when this task runs next: whoever withdraws may be ending the worker.
    let starting = started.clone();
    let _withdrawn = signal.as_ref().map(|signal| {
        signal.on_abort(move |_| {
            if let Some(client) = starting.get() {
                client.terminate();
            }
        })
    });
    let request = PiRequestOptions { signal: signal.clone(), timeout_ms: Some(COMMAND_TIMEOUT_MS) };
    let opening = async {
        let client = PiRpcClient::start(client_options).await?;
        // The process's own account that nothing extra was loaded: with extensions, MCP,
        // skills and prompt templates off, Pi has no command to list.
        let listed = client.request(json!({ "type": "get_commands" }), request.clone()).await?;
        if !listed.arr_prop("commands").is_some_and(Vec::is_empty) {
            return Err(unsupported());
        }
        if let Some(PiModelRef { provider, model_id }) = options.model {
            // Extensions are off, so a model that only an extension provides is not there.
            // Over RPC this selects the model for this process alone; Pi's settings file is not written.
            let selected = client.request(json!({ "type": "set_model", "provider": provider, "modelId": model_id }), request.clone()).await;
            selected.map_err(|error| if error.is(PI_RPC_COMMAND) { unsupported() } else { error })?;
        }
        client.request(json!({ "type": "set_thinking_level", "level": "off" }), request).await?;
        tb_js::abort::check(signal.as_ref())?;
        Ok(client)
    };
    match opening.await {
        Ok(client) => Ok(PiTitleProcess(Rc::new(Inner { client, progress, asked: Cell::new(false), disposal: OnceCell::new() }))),
        Err(error) => {
            if let Some(client) = started.get() {
                client.terminate();
                close(client).await;
            }
            tb_js::abort::check(signal.as_ref())?;
            Err(failure(error))
        }
    }
}

impl PiTitleProcess {
    /// One question, one answer. A second call is refused. Runs to its end even
    /// when nobody waits; aborting `signal` ends the process.
    pub fn ask(&self, text: &str, signal: AbortSignal) -> Promise<PiTitleAnswer> {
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
            close(&title.0.client).await;
            Ok(())
        });
        self.0.disposal.get_or_init(|| disposal).clone()
    }

    async fn answer(self, text: String, signal: AbortSignal) -> Res<PiTitleAnswer> {
        let Inner { client, progress, asked, disposal } = &*self.0;
        if asked.get() || disposal.get().is_some() {
            return Err(failed());
        }
        asked.set(true);
        signal.throw_if_aborted()?;
        let peer = client.clone();
        let _withdrawn = signal.on_abort(move |_| peer.terminate());
        let mut usage = None;
        let asking = async {
            client.request(json!({ "type": "prompt", "message": text }), PiRequestOptions::signal(Some(&signal))).await?;
            let end = tokio::select! {
                biased;
                end = progress.settled.promise() => end,
                _ = client.exited() => Err(failed()),
            };
            // Whatever the model was paid for is reported, also when the answer is then refused.
            usage = progress.usage();
            let End::Agent { will_retry: false } = end? else { return Err(failed()) };
            signal.throw_if_aborted()?;
            progress.answer().ok_or_else(failed)
        };
        match asking.await {
            Ok(text) => Ok(PiTitleAnswer { text, usage }),
            Err(error) => {
                client.terminate();
                let error = signal.throw_if_aborted().err().unwrap_or_else(|| failure(error));
                Err(with_failed_turn_usage(error, usage.as_ref()))
            }
        }
    }
}
