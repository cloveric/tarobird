//! Requests to speech recognition services. Clients are made on first use.
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{CONTENT_TYPE, LOCATION};
use reqwest::redirect::Policy;
use reqwest::{Client, Response};
use tb_js::{AbortSignal, JsError, Res};

use crate::exec::{aborted, cancelled};

/// Same transcript budget as the shared local ASR and command-line routes.
const MAX_TRANSCRIPT_BYTES: usize = 1024 * 1024;

/// `fetch` follows this many redirects.
const MAX_REDIRECTS: usize = 20;

fn build(redirects: Policy) -> Option<Client> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = rustls_platform_verifier::Verifier::new(provider.clone()).ok()?;
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    // Never through a proxy: neither `fetch` nor `http.request` uses one, and
    // recordings must not reach a host that nobody configured.
    Client::builder().tls_backend_preconfigured(tls).no_proxy().redirect(redirects).pool_max_idle_per_host(0).build().ok()
}

thread_local! {
    static FOLLOWING: Option<Client> = build(Policy::limited(MAX_REDIRECTS));
    static DIRECT: Option<Client> = build(Policy::none());
}

pub struct TextResponse {
    pub status: u16,
    pub text: String,
}

fn fetch_failed() -> JsError {
    JsError::type_error("fetch failed")
}

/// `fetch(url, { method: "POST", json, signal })` with `AbortSignal.timeout`.
/// The body is read only for a success status, as in the original.
pub async fn fetch_json(url: &str, body: String, timeout_ms: u64, follow_redirects: bool, signal: Option<&AbortSignal>) -> Res<TextResponse> {
    let request = async {
        let client = if follow_redirects { FOLLOWING.with(Clone::clone) } else { DIRECT.with(Clone::clone) };
        #[cfg(test)]
        let url = routes::url(url).ok_or_else(fetch_failed)?;
        let request = client.ok_or_else(fetch_failed)?.post(url).header(CONTENT_TYPE, "application/json").body(body);
        let response = request.send().await.map_err(|_| fetch_failed())?;
        let status = response.status();
        if !follow_redirects && status.is_redirection() && response.headers().contains_key(LOCATION) {
            return Err(fetch_failed());
        }
        let text = if status.is_success() { read_limited(response, MAX_TRANSCRIPT_BYTES, None).await? } else { String::new() };
        Ok(TextResponse { status: status.as_u16(), text })
    };
    tokio::select! {
        biased;
        reason = cancelled(signal) => Err(reason),
        result = request => result,
        () = tokio::time::sleep(Duration::from_millis(timeout_ms)) => {
            Err(JsError::class(&["TimeoutError"], "The operation was aborted due to timeout"))
        }
    }
}

/// `http.request` to a fixed port of this computer: no proxy, no redirect.
/// With `body` a POST. A reply longer than `limit` bytes is an error.
pub async fn loopback(port: u16, path: &str, body: Option<String>, limit: usize, signal: Option<&AbortSignal>) -> Res<TextResponse> {
    let request = async {
        let client = DIRECT.with(Clone::clone).ok_or_else(|| JsError::new("HTTP is not available"))?;
        #[cfg(test)]
        let port = routes::port(port).ok_or_else(|| JsError::new("connect ECONNREFUSED").with_code("ECONNREFUSED"))?;
        let url = format!("http://127.0.0.1:{port}{path}");
        let request = match body {
            Some(body) => client.post(url).header(CONTENT_TYPE, "application/json").body(body),
            None => client.get(url),
        };
        let response = request.send().await.map_err(|error| request_error(&error, port))?;
        let status = response.status().as_u16();
        let text = if status == 200 { read_limited(response, limit, Some(port)).await? } else { String::new() };
        Ok(TextResponse { status, text })
    };
    tokio::select! {
        biased;
        _ = cancelled(signal) => Err(aborted()),
        result = request => result,
    }
}

async fn read_limited(mut response: Response, limit: usize, port: Option<u16>) -> Res<String> {
    let mut data = Vec::new();
    let failed = |error| port.map_or_else(|| JsError::type_error("terminated"), |port| request_error(&error, port));
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        if chunk.len() > limit.saturating_sub(data.len()) {
            return Err(JsError::new(if port.is_some() { "Local speech response too large" } else { "Speech response too large" }));
        }
        data.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&data).into_owned())
}

/// The code of the socket error behind it, `ECONNREFUSED` above all.
fn request_error(error: &reqwest::Error, port: u16) -> JsError {
    let mut source = error.source();
    while let Some(current) = source {
        if let Some(io) = current.downcast_ref::<std::io::Error>() {
            let code = match io.kind() {
                std::io::ErrorKind::ConnectionRefused => "ECONNREFUSED".to_owned(),
                std::io::ErrorKind::UnexpectedEof => "ECONNRESET".to_owned(),
                _ => tb_js::fs::io_error(io, "connect", None).code().unwrap_or("EIO").to_owned(),
            };
            return JsError::new(format!("connect {code} 127.0.0.1:{port}")).with_code(code);
        }
        source = current.source();
    }
    JsError::new("socket hang up").with_code("ECONNRESET")
}

/// A real speech service may be running on the computer that runs the tests.
/// Here its fixed ports lead to a test server, or nowhere.
#[cfg(test)]
pub mod routes {
    use std::cell::RefCell;
    use std::collections::HashMap;

    const REAL: [u16; 4] = [8412, 18412, 18413, 18414];
    thread_local!(static ROUTES: RefCell<HashMap<u16, u16>> = RefCell::default());

    #[cfg(unix)]
    pub fn set(real: u16, test: Option<u16>) {
        ROUTES.with_borrow_mut(|routes| match test {
            Some(test) => routes.insert(real, test),
            None => routes.remove(&real),
        });
    }
    pub fn port(port: u16) -> Option<u16> {
        if REAL.contains(&port) { ROUTES.with_borrow(|routes| routes.get(&port).copied()) } else { Some(port) }
    }
    pub fn url(text: &str) -> Option<String> {
        let mut url = url::Url::parse(text).ok()?;
        let target = port(url.port_or_known_default()?)?;
        url.set_port(Some(target)).ok()?;
        Some(url.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Reply, Server, local};

    #[test]
    fn a_transcript_is_bounded_even_on_the_configured_http_route() {
        local(async {
            let server = Server::start(|request| {
                let count = if request.path == "/at-limit" { 1024 * 1024 } else { 1024 * 1024 + 1 };
                Reply::text(200, "x".repeat(count))
            })
            .await;
            let fetch = async |path: &str| fetch_json(&format!("http://127.0.0.1:{}{path}", server.port), "{}".into(), 5000, true, None).await;
            assert_eq!(fetch("/at-limit").await.unwrap().text.len(), 1024 * 1024);
            assert!(fetch("/above-limit").await.is_err());
        });
    }

    #[test]
    fn requests_and_failures_look_like_those_of_node() {
        local(async {
            let server = Server::start(|request| match request.path.as_str() {
                "/ok" => Reply::text(200, format!("{} {}", request.method, request.body)),
                "/move" => Reply { location: Some("/ok".into()), ..Reply::text(307, "") },
                "/hang" => Reply::hang(),
                "/drop" => Reply::drop(),
                "/long" => Reply::text(200, "x".repeat(100)),
                _ => Reply::text(404, "secret"),
            })
            .await;
            let url = |path: &str| format!("http://127.0.0.1:{}{path}", server.port);
            let fetch = async |path: &str, timeout, follow| fetch_json(&url(path), "{}".into(), timeout, follow, None).await;
            let answer = fetch("/ok", 5000, true).await.unwrap();
            assert_eq!((answer.status, answer.text.as_str()), (200, "POST {}"));
            assert_eq!(server.requests.borrow()[0].content_type, "application/json");
            assert_eq!(fetch("/move", 5000, true).await.unwrap().text, "POST {}");
            let refused = fetch("/move", 5000, false).await.err().unwrap();
            assert_eq!((refused.name().to_owned(), refused.message()), ("TypeError".to_owned(), "fetch failed"));
            let answer = fetch("/other", 5000, true).await.unwrap();
            assert_eq!((answer.status, answer.text.as_str()), (404, ""));
            assert_eq!(fetch("/drop", 5000, true).await.err().unwrap().message(), "fetch failed");
            let late = fetch("/hang", 60, true).await.err().unwrap();
            assert_eq!((late.name().to_owned(), late.message()), ("TimeoutError".to_owned(), "The operation was aborted due to timeout"));
            let get = async |path: &str, limit| loopback(server.port, path, None, limit, None).await;
            assert_eq!(get("/ok", 100).await.unwrap().text, "GET ");
            assert_eq!(get("/move", 100).await.unwrap().status, 307);
            assert_eq!(get("/long", 99).await.err().unwrap().message(), "Local speech response too large");
            assert_eq!(get("/long", 100).await.unwrap().text.len(), 100);
            // The port of a server that has gone.
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            assert!(loopback(port, "/health", None, 10, None).await.err().unwrap().has_code("ECONNREFUSED"));
        });
    }
}
