//! `src/codex/antigravity-title.ts`: a conversation title is one
//! `GetModelResponse` call to an `agy acp` process of its own: a system
//! prompt, one message and a model. The call has no conversation, and the
//! tools an agent would get are not part of it.
//!
//! agy serves it on 127.0.0.1 and refuses every request without a token. The
//! token is made here and given to this process only. The conversation's own
//! process does not get it, because commands an agent runs inherit its
//! environment. agy opens the port once it is asked to list its sessions.
//!
//! Run against agy 1.6.4 with a loopback model and an owner home with an MCP
//! server, hooks and GEMINI.md: the request held the system prompt and the one
//! message, without tools, and a provider error was not retried. agy starts the
//! owner's MCP servers with the process, as on each of its starts.
use std::rc::Rc;

use tb_engine_api::AdapterUsage;
use tb_engine_api::errors::with_failed_turn_usage;
use tb_engine_kit::loopback_json::{LoopbackJson, LoopbackReply, post_loopback_json};
use tb_engine_kit::title_process::TitleProcess;
use tb_engine_kit::{Env, KillOptions, SpawnFn, SpawnOptions};
use tb_js::json::ValueExt;
use tb_js::time::sleep;
use tb_js::{AbortSignal, JsError, Promise, Res, Value, hash, json, number};
use tb_protocol::antigravity_presets::antigravity_preset;

use crate::antigravity_acp_adapter::KillTreeFn;
use crate::antigravity_local_server::{ListeningEndpoint, LoopbackHost, list_antigravity_listeners};

const SYSTEM: &str = "You write a short title for a conversation from the excerpts you are given. You have no tools. Answer with the requested JSON only.";
const SERVICE: &str = "/exa.language_server_pb.LanguageServerService/";
const STARTUP_TIMEOUT_MS: u64 = 9_000;
const PORT_POLL_MS: u64 = 50;
const CATALOG_RETRY_MS: u64 = 250;
/// agy takes more than a second to end by itself, and a new message may be waiting.
const KILL_GRACE_MS: u64 = 250;

const TITLE_ERROR: &str = "AntigravityTitleError";

/// This agy has no such call, so asking again will not help.
fn unsupported() -> JsError {
    JsError::class(&[TITLE_ERROR], "unsupported")
}

fn failed() -> JsError {
    JsError::class(&[TITLE_ERROR], "failed")
}

/// The caller's own reason after its abort, otherwise one of the two above.
fn title_error(error: JsError, caller: Option<&AbortSignal>) -> JsError {
    match caller.and_then(AbortSignal::reason) {
        Some(reason) => reason,
        None if error.is(TITLE_ERROR) => error,
        None => failed(),
    }
}

/// The loopback listeners of a process. Tests have their own.
pub type ListListenersFn = Rc<dyn Fn(u32, AbortSignal) -> Promise<Vec<ListeningEndpoint>>>;

pub struct AntigravityTitleOptions {
    /// The command line of the Bot's `agy acp`.
    pub command: String,
    pub args: Vec<String>,
    pub env: Env,
    /// The conversation's workspace. agy keeps a small file for each new one it is started in, so a temporary folder would add a file per title.
    pub cwd: String,
    /// The conversation's model and thinking level. Absent: agy's default model.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub signal: Option<AbortSignal>,
    pub spawn_fn: SpawnFn,
    pub kill_process_tree_fn: KillTreeFn,
    pub list_listeners: Option<ListListenersFn>,
}

pub struct AntigravityTitleServer {
    process: TitleProcess,
    service: Service,
    model: (String, String), // catalog id and native request name
}

/// Where the process listens and what it asks for.
struct Service {
    port: u16,
    token: String,
}

impl Service {
    async fn call(&self, method: &str, body: &Value, signal: &AbortSignal) -> Res<LoopbackReply> {
        let headers = [("connect-protocol-version", "1"), ("x-antigravity-csrf-token", self.token.as_str())];
        post_loopback_json(LoopbackJson { port: self.port, path: &format!("{SERVICE}{method}"), body, headers: &headers, signal }).await
    }
}

/// agy's own name for the model. A preset such as `gemini-4-neon-high` is one
/// model at one thinking level; a title uses the same model at its low level
/// when agy lists one. A model agy does not list is not replaced by another.
pub fn antigravity_title_model(catalog: &Value, model: Option<&str>, effort: Option<&str>) -> Option<String> {
    select_title_model(catalog, model, effort).map(|(_, native)| native)
}

fn select_title_model(catalog: &Value, model: Option<&str>, effort: Option<&str>) -> Option<(String, String)> {
    let list = catalog.prop("models")?.as_object()?;
    let chosen = model.or_else(|| catalog.str_prop("defaultAgentModelId")).filter(|model| !model.is_empty())?;
    // ACP names the family and the level separately; the list has only joined names.
    let family = antigravity_preset(chosen).map(|(family, _)| family).or_else(|| (!list.contains_key(chosen)).then_some(chosen));
    let effort = effort.filter(|effort| !effort.is_empty());
    let names = [family.map(|family| format!("{family}-low")), Some(chosen.to_owned()), effort.map(|effort| format!("{chosen}-{effort}"))];
    names.into_iter().flatten().find_map(|id| list.get(&id)?.str_prop("model").filter(|name| !name.is_empty()).map(|name| (id, name.to_owned())))
}

/// Counts arrive as strings. `input_tokens` leaves out what came from the cache; `output_tokens` includes thinking.
fn read_usage(value: Option<&Value>, model: &str) -> Option<AdapterUsage> {
    let usage = value.filter(|usage| usage.is_object())?;
    let count = |key: &str| {
        let n = match usage.prop(key)? {
            Value::String(text) if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) => number::from_text(text),
            value => value.as_f64()?,
        };
        (n >= 0.0 && n.fract() == 0.0 && n <= ((1_u64 << 53) - 1) as f64).then_some(n as u64)
    };
    let (input, output, read, writes) = (count("inputTokens"), count("outputTokens"), count("cacheReadTokens"), count("cacheWriteTokens"));
    let counts = AdapterUsage {
        input_tokens: input.unwrap_or(0),
        output_tokens: output.unwrap_or(0),
        cached_tokens: Some(read.unwrap_or(0) + writes.unwrap_or(0)),
        ..Default::default()
    };
    let exact = input.is_some()
        && output.is_some()
        && (usage.prop("cacheReadTokens").is_none() || read.is_some())
        && (usage.prop("cacheWriteTokens").is_none() || writes.is_some());
    Some(if exact { tb_engine_kit::usage_pricing::antigravity_usage(counts, Some(model), writes) } else { counts })
}

async fn pause(ms: u64, signal: &AbortSignal) -> Res {
    let pause = async {
        sleep(ms).await;
        Ok(())
    };
    signal.race(pause).await
}

/// Only a port this very process holds is asked, so the token goes nowhere else.
async fn own_port(process: &TitleProcess, list_listeners: &ListListenersFn, starting: &AbortSignal) -> Res<u16> {
    loop {
        if let Some(pid) = process.child().pid().filter(|pid| *pid != 0) {
            let listeners = starting.race(list_listeners(pid, starting.clone())).await?;
            if let Some(found) = listeners.into_iter().find(|endpoint| endpoint.host == LoopbackHost::V4) {
                return Ok(found.port);
            }
        }
        pause(PORT_POLL_MS, starting).await?;
    }
}

/// Reading the list calls no model, so it is repeated while agy is still signing in.
async fn read_catalog(service: &Service, starting: &AbortSignal) -> Res<Value> {
    loop {
        let reply = service.call("GetAvailableModels", &json!({}), starting).await?;
        if reply.status == 404 || (reply.status == 401 && reply.text.contains("CSRF")) {
            return Err(unsupported());
        }
        let catalog = reply.object().filter(|_| reply.status == 200).and_then(|body| body.prop("response").cloned());
        if let Some(catalog) = catalog.filter(|catalog| catalog.truthy()) {
            return Ok(catalog);
        }
        pause(CATALOG_RETRY_MS, starting).await?;
    }
}

struct Start<'a> {
    token: String,
    model: Option<&'a str>,
    effort: Option<&'a str>,
    list_listeners: ListListenersFn,
    caller: Option<&'a AbortSignal>,
}

async fn start(process: &TitleProcess, start: Start<'_>) -> Res<(Service, (String, String))> {
    let starting = process.starting(STARTUP_TIMEOUT_MS, start.caller);
    let child = process.child();
    // The replies are not needed, but an unread pipe would block agy.
    child.stdout().resume();
    child.stderr().resume();
    let hello = json!({ "protocolVersion": 1, "clientInfo": { "name": "tarobird", "version": "1" }, "clientCapabilities": {} });
    for (id, method, params) in [(1, "initialize", hello), (2, "session/list", json!({}))] {
        let line = tb_js::json::stringify(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        drop(child.stdin().write(format!("{line}\n")));
    }
    let port = own_port(process, &start.list_listeners, &starting).await?;
    let service = Service { port, token: start.token };
    let catalog = read_catalog(&service, &starting).await?;
    let model = select_title_model(&catalog, start.model, start.effort).ok_or_else(failed)?;
    Ok((service, model))
}

/// Starts the process and reads its model list. Nothing of the conversation is written to it before `ask`.
pub async fn open_antigravity_title(options: AntigravityTitleOptions) -> Res<AntigravityTitleServer> {
    tb_js::abort::check(options.signal.as_ref())?;
    let token = hash::random_hex(24);
    let mut env = options.env;
    env.set("ANTIGRAVITY_SERVER_CSRF_TOKEN", &token);
    env.set("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    let spawn_options = SpawnOptions { cwd: Some(options.cwd), env: Some(env), windows_hide: true, ..SpawnOptions::default() };
    let child = (options.spawn_fn)(&options.command, &options.args, spawn_options)?;
    let kill = options.kill_process_tree_fn;
    let process = TitleProcess::new(child, Rc::new(move |pid| kill(pid, KillOptions::grace(KILL_GRACE_MS))));
    let list_listeners =
        options.list_listeners.unwrap_or_else(|| Rc::new(|pid, signal| Promise::start(async move { Ok(list_antigravity_listeners(pid, &signal).await) })));
    let caller = options.signal.as_ref();
    let started = start(&process, Start { token, model: options.model.as_deref(), effort: options.effort.as_deref(), list_listeners, caller }).await;
    match started {
        Ok((service, model)) => Ok(AntigravityTitleServer { process, service, model }),
        Err(error) => {
            let _ = process.dispose().await;
            Err(title_error(error, caller))
        }
    }
}

impl AntigravityTitleServer {
    /// One question, one answer. A second call is refused. An error knows what the question still cost.
    pub async fn ask(&self, text: &str, signal: &AbortSignal) -> Res<(String, Option<AdapterUsage>)> {
        if !self.process.take_question() {
            return Err(failed());
        }
        let mut usage = None;
        let answer = self.answer(text, &self.process.asking(signal), &mut usage).await;
        match answer {
            Ok(text) => Ok((text, usage)),
            Err(error) => Err(with_failed_turn_usage(title_error(error, Some(signal)), usage.as_ref())),
        }
    }

    async fn answer(&self, text: &str, active: &AbortSignal, usage: &mut Option<AdapterUsage>) -> Res<String> {
        let messages = json!([{ "role": "GET_MODEL_RESPONSE_MESSAGE_ROLE_USER", "text": text }]);
        let body = json!({ "model": self.model.1, "systemPrompt": SYSTEM, "messages": messages });
        let reply = self.service.call("GetModelResponse", &body, active).await?;
        if reply.status == 404 {
            return Err(unsupported());
        }
        let Some(body) = reply.object() else { return Err(failed()) };
        *usage = read_usage(body.prop("usage"), &self.model.0);
        let used_tools = body.arr_prop("toolCalls").is_some_and(|calls| !calls.is_empty());
        match body.str_prop("response") {
            Some(answer) if reply.status == 200 && !used_tools => Ok(answer.to_owned()),
            _ => Err(failed()),
        }
    }

    /// Ends the process, whatever it is doing. Idempotent.
    pub fn dispose(&self) -> Promise<()> {
        self.process.dispose()
    }
}

#[cfg(test)]
mod tests;
