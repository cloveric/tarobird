//! `src/codex/loopback-json.ts`: one JSON POST to a server this process
//! started on 127.0.0.1.
use std::cell::OnceCell;

use reqwest::header::{CONNECTION, CONTENT_TYPE};
use reqwest::redirect::Policy;
use tb_js::json::ValueExt;
use tb_js::{AbortSignal, JsError, Res, Value, json};

use crate::http::{local_client, socket_error};

pub mod fake;

const MAX_REPLY_BYTES: usize = 256 * 1024;

pub struct LoopbackJson<'a> {
    pub port: u16,
    pub path: &'a str,
    pub body: &'a Value,
    pub headers: &'a [(&'static str, &'a str)],
    pub signal: &'a AbortSignal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopbackReply {
    pub status: u16,
    pub text: String,
}

impl LoopbackReply {
    /// The reply when it is a JSON object.
    pub fn object(&self) -> Option<Value> {
        json::parse(&self.text).ok().filter(Value::is_object)
    }

    /// Whether the reply is an object with this name in `_tag`.
    pub fn is_tagged(&self, tag: &str) -> bool {
        self.object().is_some_and(|body| body.str_prop("_tag") == Some(tag))
    }
}

/// Every request has a connection of its own, as with `agent: false`.
fn client() -> Option<reqwest::Client> {
    thread_local! {
        static CLIENT: OnceCell<Option<reqwest::Client>> = const { OnceCell::new() };
    }
    let build = || local_client().http1_only().redirect(Policy::none()).retry(reqwest::retry::never()).pool_max_idle_per_host(0).build().ok();
    CLIENT.with(|client| client.get_or_init(build).clone())
}

async fn post(request: &LoopbackJson<'_>) -> Res<LoopbackReply> {
    let client = client().ok_or_else(|| JsError::new("no client"))?;
    let mut call = client.post(format!("http://127.0.0.1:{}{}", request.port, request.path));
    for (name, value) in request.headers {
        call = call.header(*name, *value);
    }
    let call = call.header(CONTENT_TYPE, "application/json").header(CONNECTION, "close").body(json::stringify(request.body));
    let mut response = call.send().await.map_err(|error| socket_error(&error))?;
    let status = response.status().as_u16();
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| JsError::new("Loopback reply was cut off"))? {
        if body.len() + chunk.len() > MAX_REPLY_BYTES {
            return Err(JsError::new("Loopback reply is too large"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(LoopbackReply { status, text: String::from_utf8_lossy(&body).into_owned() })
}

/// Never uses a proxy, never follows a redirect and never retries. Fails when
/// the connection does, when the reply is too large and, with its reason, when
/// `signal` ends the wait. The errors name neither the path nor a header.
pub async fn post_loopback_json(request: LoopbackJson<'_>) -> Res<LoopbackReply> {
    request.signal.throw_if_aborted()?;
    tokio::select! {
        biased;
        reason = request.signal.cancelled() => Err(reason),
        reply = post(&request) => reply,
    }
}

#[cfg(test)]
mod tests;
