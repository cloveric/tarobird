//! `src/codex/antigravity-side.ts`: a side conversation in a native fork.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::{AdapterResponse, AdapterUsage, EngineStreamEvent, SideMessage, SideSession, TextEvent};
use tb_engine_kit::Env;
use tb_engine_kit::child::{Signal, SpawnOptions, Stdio};
use tb_engine_kit::engine_process::spawn_engine;
use tb_engine_kit::side_instructions::SIDE_TOOL_INSTRUCTIONS;
use tb_engine_kit::text_decoder::Utf8Decoder;
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::string::{is_space, is_uuid, len16, trim};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, abort, bail, json, re};

const MAX_CLEANUP_OUTPUT: usize = 32_768;

/// The native connection a side conversation uses: `SideConnection`.
#[async_trait(?Send)]
pub trait SideNative {
    /// `native.call(() => agent.request(method, params))`; `unlimited` is `timeoutMs: 0`.
    async fn call(&self, method: &'static str, params: Value, unlimited: bool) -> Res<Value>;
    fn notify(&self, method: &'static str, params: Value);
    /// `native.opened.add(sessionId)`
    fn opened(&self, session_id: &str);
}

pub type SideRun = Box<dyn FnOnce(Rc<dyn SideNative>) -> LocalFuture<'static, Res>>;
/// Receives the parameters of `session/update`.
pub type SideUpdate = Rc<dyn Fn(&Value)>;

/// What the adapter does for a side conversation.
pub trait SideHost {
    /// Runs `run` on a connection of its own and settles once that is closed.
    fn connect(&self, signal: AbortSignal, run: SideRun, update: Option<SideUpdate>) -> Promise<()>;
    fn same_workspace(&self, cwd: &str) -> LocalFuture<'static, bool>;
    fn usage(&self, result: &Value, config_options: Option<&Value>) -> Option<AdapterUsage>;
    fn clean(&self, args: &[&str]) -> Promise<String>;
}

pub struct SideOptions {
    pub source: String,
    pub workspace: String,
    pub open_signal: Option<AbortSignal>,
    pub host: Rc<dyn SideHost>,
}

/// `agy conversations clean …`
pub fn agy_cleanup_command(executable: &str, cwd: &str, env: &Env, args: &[&str]) -> Promise<String> {
    let error_pipe = if args.first() == Some(&"--help") { Stdio::Pipe } else { Stdio::Ignore };
    let options = SpawnOptions {
        env: Some(env.clone()),
        cwd: Some(cwd.to_owned()),
        windows_hide: true,
        stdio: vec![Stdio::Ignore, Stdio::Pipe, error_pipe],
        timeout_ms: Some(5_000),
        kill_signal: Signal::SIGKILL,
        ..SpawnOptions::default()
    };
    let args: Vec<&str> = ["conversations", "clean"].into_iter().chain(args.iter().copied()).collect();
    let child = match spawn_engine(executable, &args, options) {
        Ok(child) => child,
        Err(error) => return Promise::rejected(error),
    };
    // The output so far and its length in UTF-16 units.
    let output = Rc::new(RefCell::new((String::new(), 0_usize)));
    for stream in [child.stdio(1), child.stdio(2)].into_iter().flatten() {
        let (output, decoder) = (output.clone(), RefCell::new(Utf8Decoder::new()));
        stream.on_data(move |chunk| {
            let chunk = decoder.borrow_mut().write(chunk);
            let (text, length) = &mut *output.borrow_mut();
            if *length < MAX_CLEANUP_OUTPUT {
                *length += len16(&chunk);
                text.push_str(&chunk);
            }
        });
    }
    let done = Deferred::new();
    let failed = || JsError::new("Antigravity side history operation failed");
    let refused = done.clone();
    child.on_error(move |_| _ = refused.reject(failed()));
    let closed = done.clone();
    child.on_close(move |exit| {
        let (text, length) = output.take();
        closed.settle(if exit.code == Some(0) && length < MAX_CLEANUP_OUTPUT { Ok(text) } else { Err(failed()) });
    });
    done.promise()
}

/// Never allow an empty filter, abbreviated id, or a match on a title to
/// authorize removal. Each deletion is checked against the CLI's own preview.
async fn remove_fork(host: &Rc<dyn SideHost>, id: &str) -> Res {
    if !is_uuid(id) {
        bail!("invalid side id");
    }
    let preview = host.clean(&["--dry-run", id]).await?;
    let rows: Vec<&str> = preview.split('\n').filter_map(|line| trim(line).split(is_space).next()).filter(|value| is_uuid(value)).collect();
    if !re!(r"^Matched 1 conversation\(s\) to delete\b", "").test(&preview) || rows != [id] {
        bail!("Unable to verify Antigravity side history");
    }
    host.clean(&["--yes", id]).await?;
    Ok(())
}

async fn fork(options: &SideOptions, native: &Rc<dyn SideNative>) -> Res<String> {
    // The native list can include unrelated folders. Reject a recycled session
    // anywhere in the account, even when it is not the current parent.
    let mut previous = HashSet::new();
    let mut found = false;
    let mut cursor: Option<String> = None;
    for _ in 0..20 {
        abort::check(options.open_signal.as_ref())?;
        let params = cursor.as_ref().map_or_else(|| json!({}), |cursor| json!({ "cursor": cursor }));
        let listed = native.call("session/list", params, false).await?;
        for session in listed.arr_prop("sessions").into_iter().flatten() {
            let id = session.str_prop("sessionId").unwrap_or_default();
            previous.insert(id.to_lowercase());
            if id == options.source {
                found = options.host.same_workspace(session.str_prop("cwd").unwrap_or_default()).await;
            }
        }
        cursor = listed.str_prop("nextCursor").filter(|cursor| !cursor.is_empty()).map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    if cursor.is_some() || !found {
        bail!("no_main_session");
    }
    abort::check(options.open_signal.as_ref())?;
    // Once submitted, collect the reply even if the user closes the panel, so
    // the temporary id is not lost. Never load or close the source.
    let params = json!({ "sessionId": options.source, "cwd": options.workspace, "mcpServers": [] });
    let result = native.call("session/fork", params, false).await?;
    let id = result.str_prop("sessionId").filter(|id| is_uuid(id) && !previous.contains(&id.to_lowercase()));
    let Some(id) = id else { bail!("invalid side id") };
    native.opened(id);
    Ok(id.to_owned())
}

/// Opens a side conversation. The work runs to its end even when the caller
/// is dropped, so a fork is never left without an owner.
pub fn open_agy_side(options: SideOptions) -> Promise<Rc<AgySide>> {
    Promise::start(async move {
        if !is_uuid(&options.source) {
            bail!("no_main_session");
        }
        abort::check(options.open_signal.as_ref())?;
        let help = options.host.clean(&["--help"]).await?;
        if !help.contains("--dry-run") || !help.contains("--yes") || !help.contains("[id...]") {
            bail!("unsupported");
        }
        abort::check(options.open_signal.as_ref())?;
        let lifetime = AbortController::new();
        let options = Rc::new(options);
        let owned: Rc<RefCell<Option<String>>> = Rc::default();
        let run: SideRun = {
            let (options, owned) = (options.clone(), owned.clone());
            Box::new(move |native| {
                Box::pin(async move {
                    let id = fork(&options, &native).await?;
                    *owned.borrow_mut() = Some(id);
                    Ok(())
                })
            })
        };
        let connected = options.host.connect(lifetime.signal(), run, None).await;
        let opened = connected.and_then(|()| abort::check(options.open_signal.as_ref()));
        let id = owned.take();
        match (opened, id) {
            (Ok(()), Some(id)) => Ok(Rc::new(AgySide { options, id, lifetime, active: Rc::default(), closing: RefCell::default() })),
            (opened, id) => {
                if let Some(id) = id {
                    remove_fork(&options.host, &id).await?;
                }
                Err(opened.err().unwrap_or_else(|| JsError::new("invalid side id")))
            }
        }
    })
}

pub struct AgySide {
    options: Rc<SideOptions>,
    id: String,
    lifetime: AbortController,
    active: Rc<RefCell<Option<Promise<AdapterResponse>>>>,
    closing: RefCell<Option<Promise<()>>>,
}

/// One question on its way.
struct Question {
    text: RefCell<String>,
    answering: Cell<bool>,
    config_options: RefCell<Option<Value>>,
}

impl AgySide {
    fn ask(&self, input: SideMessage) -> Promise<AdapterResponse> {
        let refused = if self.active.borrow().is_some() {
            Some("busy")
        } else if self.lifetime.signal().is_aborted() || !input.attachments.is_empty() {
            Some("unsupported")
        } else {
            None
        };
        if let Some(reason) = refused {
            return Promise::rejected(JsError::new(reason));
        }
        let signal = AbortSignal::any([self.lifetime.signal(), input.abort_signal.clone()]);
        let question = Rc::new(Question { text: RefCell::default(), answering: Cell::new(false), config_options: RefCell::default() });
        let reply: Rc<RefCell<Option<AdapterResponse>>> = Rc::default();
        let update: SideUpdate = {
            let (question, id, signal, on_engine_event) = (question.clone(), self.id.clone(), signal.clone(), input.on_engine_event.clone());
            Rc::new(move |notification| {
                let update = notification.prop("update");
                if notification.str_prop("sessionId") != Some(id.as_str()) || signal.is_aborted() {
                    return;
                }
                if let Some(config) = update.filter(|u| u.str_prop("sessionUpdate") == Some("config_option_update")) {
                    *question.config_options.borrow_mut() = if question.answering.get() { None } else { config.prop("configOptions").cloned() };
                }
                let content = update.filter(|update| update.str_prop("sessionUpdate") == Some("agent_message_chunk")).and_then(|update| update.prop("content"));
                let Some(content) = content.filter(|content| content.str_prop("type") == Some("text")) else { return };
                if !question.answering.get() {
                    return;
                }
                let said = content.str_prop("text").unwrap_or_default().to_owned();
                question.text.borrow_mut().push_str(&said);
                drop(on_engine_event(EngineStreamEvent::AssistantText(TextEvent { text: said, delta: true, session_id: None })));
            })
        };
        // One helper per question isolates cancellation, crashes and late events.
        // Only the native fork persists across follow-ups.
        let run: SideRun = {
            let (options, id, signal, reply) = (self.options.clone(), self.id.clone(), signal.clone(), reply.clone());
            Box::new(move |native| {
                Box::pin(async move {
                    signal.throw_if_aborted()?;
                    let params = json!({ "sessionId": id, "cwd": options.workspace, "mcpServers": [] });
                    let loaded = native.call("session/resume", params, false).await?;
                    if loaded.get("sessionId").is_some_and(|resumed| resumed.as_str() != Some(id.as_str())) {
                        bail!("invalid side id");
                    }
                    native.opened(&id);
                    *question.config_options.borrow_mut() = loaded.prop("configOptions").cloned();
                    native.call("session/set_mode", json!({ "sessionId": id, "modeId": "plan" }), false).await?;
                    signal.throw_if_aborted()?;
                    let cancel = {
                        let (native, id) = (native.clone(), id.clone());
                        signal.on_abort(move |_| native.notify("session/cancel", json!({ "sessionId": id })))
                    };
                    question.answering.set(true);
                    // The shared inherited-tools prompt also allows operations. AGY's
                    // native /btw narrows that to answering and inspecting the project.
                    let guidance = input.turn_instructions.map(|text| text.replacen(SIDE_TOOL_INSTRUCTIONS, "", 1)).unwrap_or_default();
                    let prompt = [
                        guidance.as_str(),
                        "This is a temporary /btw question. Parent history is context only. Do not continue parent tasks. Only inspect or search. Do not edit files, run commands, change external state or execute tasks.",
                        &input.text,
                    ];
                    let prompt = prompt.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n");
                    let params = json!({ "sessionId": id, "prompt": [{ "type": "text", "text": prompt }] });
                    let answered = native.call("session/prompt", params, true).await;
                    question.answering.set(false);
                    drop(cancel);
                    let result = answered?;
                    let usage = options.host.usage(&result, question.config_options.borrow().as_ref());
                    let with_usage = |error| tb_engine_api::errors::with_failed_turn_usage(error, usage.as_ref());
                    signal.throw_if_aborted().map_err(with_usage)?;
                    let text = question.text.take();
                    if result.str_prop("stopReason") != Some("end_turn") || trim(&text).is_empty() {
                        return Err(with_usage(JsError::new("Antigravity side answer incomplete")));
                    }
                    *reply.borrow_mut() =
                        Some(AdapterResponse { text, session_id: Some(id), usage, ..AdapterResponse::default() });
                    Ok(())
                })
            })
        };
        let connected = self.options.host.connect(signal, run, Some(update));
        // Set before the end of the work can clear it.
        let begun = Deferred::new();
        *self.active.borrow_mut() = Some(begun.promise());
        let (active, answer) = (self.active.clone(), begun.clone());
        tb_js::spawn(async move {
            let result = connected.await;
            *active.borrow_mut() = None;
            answer.settle(result.and_then(|()| reply.take().ok_or_else(|| JsError::new("Antigravity side answer incomplete"))));
        });
        begun.promise()
    }
}

#[async_trait(?Send)]
impl SideSession for AgySide {
    fn native_id(&self) -> &str {
        &self.id
    }

    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        self.ask(input).await
    }

    async fn dispose(&self) -> Res {
        let known = self.closing.borrow().clone();
        let closing = known.unwrap_or_else(|| {
            let (host, id, active, lifetime) = (self.options.host.clone(), self.id.clone(), self.active.borrow().clone(), self.lifetime.clone());
            let closing = Promise::start(async move {
                lifetime.abort();
                if let Some(active) = active {
                    let _ = active.await;
                }
                remove_fork(&host, &id).await
            });
            *self.closing.borrow_mut() = Some(closing.clone());
            closing
        });
        closing.await
    }
}
