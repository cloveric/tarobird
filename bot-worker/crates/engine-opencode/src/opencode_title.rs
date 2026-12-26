//! `src/codex/opencode-title.ts`: a conversation title is one stateless text
//! generation in an OpenCode server of its own (`opencode serve`), reachable
//! on 127.0.0.1 with a password made for it. OpenCode's text route takes a
//! prompt and a model. It has no session, and a request to it cannot carry
//! tools.
//!
//! Run against OpenCode 2.6.7 with a loopback model and an owner configuration
//! with a plugin, an MCP server, AGENTS.md files and a skill: the request held
//! the one user message and nothing else. The route uses the owner's global
//! configuration and ignores the workspace's. Starting it loads the owner's
//! plugins and MCP servers, as every OpenCode start does; plugins can supply
//! the model's sign-in, so they are not switched off.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_kit::loopback_json::{LoopbackJson, LoopbackReply, post_loopback_json};
use tb_engine_kit::title_process::TitleProcess;
use tb_engine_kit::{ChildProcess, Env, SpawnFn, SpawnOptions};
use tb_js::json::ValueExt;
use tb_js::time::{monotonic_ms, sleep};
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value, hash, json, obj};

use crate::opencode_acp_adapter::KillProcessTreeFn;

pub const OPENCODE_TITLE_ARGS: [&str; 5] = ["serve", "--hostname", "127.0.0.1", "--port", "0"];
const ROUTE: &str = "/api/experimental/generate/text";
const MAX_START_LINE: usize = 256;
const STARTUP_TIMEOUT_MS: u64 = 10_000;
/// The route's configuration loads on first use; until then it knows no model.
const CATALOG_TIMEOUT_MS: f64 = 6_000.0;
const CATALOG_RETRY_MS: u64 = 100;
const KILL_GRACE_MS: u64 = 500;

const TITLE_ERROR: &str = "OpenCodeTitleError";

/// This OpenCode has no such route, so asking again will not help.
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

pub struct OpenCodeTitleOptions {
    pub executable: String,
    pub cwd: String,
    pub env: Env,
    /// `provider/model`. Absent: OpenCode's own default.
    pub model: Option<String>,
    pub signal: Option<AbortSignal>,
    pub spawn_fn: SpawnFn,
    pub kill_process_tree_fn: KillProcessTreeFn,
}

pub struct OpenCodeTitleServer {
    process: TitleProcess,
    port: u16,
    authorization: String,
    model: Option<Value>,
}

fn model_ref(model: Option<&str>) -> Option<Value> {
    let (provider, id) = model?.split_once('/')?;
    (!provider.is_empty() && !id.is_empty()).then(|| json!({ "providerID": provider, "id": id }))
}

/// Only trust the complete server announcement, never a URL in a warning.
/// Drop entire oversized lines, including any fragments still to arrive.
#[derive(Default)]
struct ListeningLines {
    line: Vec<u8>,
    skipping: bool,
}

impl ListeningLines {
    fn push(&mut self, chunk: &[u8]) -> Option<u16> {
        for &byte in chunk {
            if matches!(byte, b'\r' | b'\n') {
                let port = (!self.skipping).then(|| printed_port(&self.line)).flatten();
                self.line.clear();
                self.skipping = false;
                if port.is_some() {
                    return port;
                }
            } else if self.line.len() < MAX_START_LINE {
                self.line.push(byte);
            } else {
                self.skipping = true;
            }
        }
        None
    }
}

fn printed_port(line: &[u8]) -> Option<u16> {
    let line = std::str::from_utf8(line).ok()?.trim();
    let suffix = line.strip_prefix("opencode ").unwrap_or(line).strip_prefix("server listening on http://127.0.0.1:")?;
    let digits = suffix.strip_suffix('/').unwrap_or(suffix);
    if digits.len() > 5 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|port| *port > 0)
}

/// `starting` ends with the process, also when it could not be started.
async fn listening_port(child: &ChildProcess, starting: &AbortSignal) -> Res<u16> {
    let listening = Deferred::new();
    child.stderr().resume();
    // Keep reading after the port is known: an unread pipe would block the server.
    let (lines, found) = (RefCell::new(ListeningLines::default()), listening.clone());
    child.stdout().on_data(move |chunk| {
        if !found.is_settled()
            && let Some(port) = lines.borrow_mut().push(chunk)
        {
            found.resolve(port);
        }
    });
    starting.race(listening.promise()).await
}

async fn post(port: u16, authorization: &str, body: &Value, signal: &AbortSignal) -> Res<LoopbackReply> {
    post_loopback_json(LoopbackJson { port, path: ROUTE, body, headers: &[("authorization", authorization)], signal }).await
}

async fn start(process: &TitleProcess, authorization: &str, caller: Option<&AbortSignal>) -> Res<u16> {
    let starting = process.starting(STARTUP_TIMEOUT_MS, caller);
    let port = listening_port(process.child(), &starting).await?;
    // An empty request: the route names the field it misses. Anything else is another API.
    let probe = post(port, authorization, &json!({}), &starting).await?;
    if probe.status != 400 || !probe.is_tagged("InvalidRequestError") || !probe.text.contains("prompt") {
        return Err(unsupported());
    }
    Ok(port)
}

/// Starts the server and proves it has the text route before any excerpt is
/// written to it. The model has not been asked anything when this returns.
pub async fn open_opencode_title(options: OpenCodeTitleOptions) -> Res<OpenCodeTitleServer> {
    tb_js::abort::check(options.signal.as_ref())?;
    let password = hash::random_hex(24);
    let mut env = options.env;
    // The server refuses every request without it, also from this machine.
    env.set("OPENCODE_PASSWORD", &password);
    env.set("OPENCODE_SERVER_PASSWORD", &password);
    env.set("OPENCODE_SERVER_USERNAME", "opencode");
    let spawn_options = SpawnOptions { cwd: Some(options.cwd), env: Some(env), windows_hide: true, ..SpawnOptions::default() };
    let child = (options.spawn_fn)(&options.executable, &OPENCODE_TITLE_ARGS.map(str::to_owned), spawn_options)?;
    let kill = options.kill_process_tree_fn;
    let process = TitleProcess::new(child, Rc::new(move |pid| kill(pid, Some(KILL_GRACE_MS))));
    let authorization = format!("Basic {}", hash::base64(format!("opencode:{password}")));
    match start(&process, &authorization, options.signal.as_ref()).await {
        Ok(port) => Ok(OpenCodeTitleServer { process, port, authorization, model: model_ref(options.model.as_deref()) }),
        Err(error) => {
            let _ = process.dispose().await;
            Err(title_error(error, options.signal.as_ref()))
        }
    }
}

impl OpenCodeTitleServer {
    /// One question, one answer. A second call is refused.
    pub async fn ask(&self, text: &str, signal: &AbortSignal) -> Res<String> {
        if !self.process.take_question() {
            return Err(failed());
        }
        self.answer(text, &self.process.asking(signal)).await.map_err(|error| title_error(error, Some(signal)))
    }

    async fn answer(&self, text: &str, active: &AbortSignal) -> Res<String> {
        let body = obj! { "prompt": text, "model" ?: self.model.clone() };
        let catalog_deadline = monotonic_ms() + CATALOG_TIMEOUT_MS;
        loop {
            let reply = post(self.port, &self.authorization, &body, active).await?;
            if reply.status == 200 {
                let answer = reply.object().and_then(|body| Some(body.prop("data")?.str_prop("text")?.to_owned()));
                return answer.ok_or_else(failed);
            }
            // Refused before any model was called: the catalog is still loading. A provider's
            // own failure has another tag, and the question is then not asked again.
            let loading = match reply.status {
                404 => reply.is_tagged("ModelNotFoundError") || reply.is_tagged("ProviderNotFoundError"),
                503 => self.model.is_none() && reply.is_tagged("ServiceUnavailableError"),
                _ => false,
            };
            if !loading || monotonic_ms() >= catalog_deadline {
                return Err(failed());
            }
            let pause = async {
                sleep(CATALOG_RETRY_MS).await;
                Ok(())
            };
            active.race(pause).await?;
        }
    }

    /// Ends the server, whatever it is doing. Idempotent.
    pub fn dispose(&self) -> Promise<()> {
        self.process.dispose()
    }
}

#[cfg(test)]
mod tests;
