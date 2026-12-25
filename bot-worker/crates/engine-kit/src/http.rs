//! `fetch` for services on this computer: one client for the whole worker.
//!
//! It behaves like Node's `fetch` where the ported calls can notice it: no
//! proxy, no cookies, 10 s to connect, 300 s without a byte, the same redirect
//! modes, `TypeError: fetch failed` with the socket error as cause, and the
//! abort reason after an abort. Two differences: compressed answers are not
//! asked for, and `https` is refused (`fetch failed`). Every service used here
//! is plain HTTP on the loopback interface; an `https` origin there would need
//! a certificate this computer trusts, which none of them has. Calls to cloud
//! services belong to `tb-media`, which has a TLS client.
//!
//! Errors contain neither the URL nor a header: both can hold a token.
use std::error::Error;
use std::time::Duration;

use reqwest::header::{CONTENT_LENGTH, LOCATION};
use reqwest::redirect::Policy;
use tb_js::{AbortSignal, JsError, Res};

pub use bytes::Bytes;
pub use reqwest::Method;

/// `fetch` follows this many redirects.
const MAX_REDIRECTS: usize = 20;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SILENCE_TIMEOUT: Duration = Duration::from_secs(300);
/// How long Node keeps an idle connection.
const KEEP_ALIVE: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Redirect {
    #[default]
    Follow,
    /// A redirect fails the request.
    Error,
    /// A redirect is the response.
    Manual,
}

/// The second argument of `fetch`. The default is a `GET`.
#[derive(Clone, Default)]
pub struct FetchOptions {
    pub method: Method,
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<Bytes>,
    pub redirect: Redirect,
    /// Ends the request and the reading of its body with the abort reason.
    pub signal: Option<AbortSignal>,
}

pub struct Response {
    inner: reqwest::Response,
    signal: Option<AbortSignal>,
}

/// A client for plain HTTP on this computer. reqwest is built with TLS for the
/// cloud calls of `tb-media`, and an ordinary client would then need a crypto
/// provider and load the certificates of this computer. This one trusts none,
/// so it costs neither and refuses `https`.
pub fn local_client() -> reqwest::ClientBuilder {
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports the default versions of TLS")
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    reqwest::Client::builder().tls_backend_preconfigured(tls).no_proxy()
}

fn client(follow: bool) -> Option<reqwest::Client> {
    thread_local! {
        static CLIENTS: [std::cell::OnceCell<Option<reqwest::Client>>; 2] = Default::default();
    }
    let build = || {
        local_client()
            .redirect(if follow { Policy::limited(MAX_REDIRECTS) } else { Policy::none() })
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(SILENCE_TIMEOUT)
            .pool_idle_timeout(KEEP_ALIVE)
            .build()
            .ok()
    };
    CLIENTS.with(|clients| clients[usize::from(follow)].get_or_init(build).clone())
}

fn fetch_failed(cause: JsError) -> JsError {
    JsError::type_error("fetch failed").with_cause(cause)
}

/// The socket error behind a failure, with Node's code and message.
pub(crate) fn socket_error(error: &reqwest::Error) -> JsError {
    let mut source = error.source();
    while let Some(current) = source {
        if let Some(io) = current.downcast_ref::<std::io::Error>() {
            let code = tb_js::fs::io_error(io, "", None).code().unwrap_or("EIO").to_owned();
            return JsError::new(format!("connect {code}")).with_code(code);
        }
        source = current.source();
    }
    if error.is_timeout() {
        return JsError::new("Connect Timeout Error").with_code("UND_ERR_CONNECT_TIMEOUT");
    }
    JsError::new("other side closed").with_code("UND_ERR_SOCKET")
}

async fn race<T>(signal: Option<&AbortSignal>, work: impl Future<Output = Res<T>>) -> Res<T> {
    let Some(signal) = signal else { return work.await };
    tokio::select! {
        biased;
        reason = signal.cancelled() => Err(reason),
        result = work => result,
    }
}

pub async fn fetch(url: &str, options: FetchOptions) -> Res<Response> {
    let FetchOptions { method, headers, body, redirect, signal } = options;
    let request = async {
        let client = client(redirect == Redirect::Follow).ok_or_else(|| fetch_failed(JsError::new("no client")))?;
        let mut request = client.request(method, url);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        if let Some(body) = body {
            request = request.body(body);
        }
        let response = request.send().await.map_err(|error| fetch_failed(socket_error(&error)))?;
        if redirect == Redirect::Error && response.status().is_redirection() && response.headers().contains_key(LOCATION) {
            return Err(fetch_failed(JsError::new("unexpected redirect")));
        }
        Ok(response)
    };
    let inner = race(signal.as_ref(), request).await?;
    Ok(Response { inner, signal })
}

/// Dropping a response closes its connection unless the body was read.
impl Response {
    pub fn status(&self) -> u16 {
        self.inner.status().as_u16()
    }

    /// `response.ok`
    pub fn is_ok(&self) -> bool {
        self.inner.status().is_success()
    }

    /// A header's text; `None` when it is missing.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.inner.headers().get(name)?.to_str().ok()
    }

    /// The next piece of the body, `None` at its end.
    pub async fn chunk(&mut self) -> Res<Option<Bytes>> {
        let next = async { self.inner.chunk().await.map_err(|error| JsError::type_error("terminated").with_cause(socket_error(&error))) };
        race(self.signal.as_ref(), next).await
    }

    /// The whole body, or `None` as soon as it is known to be longer than
    /// `limit` bytes.
    pub async fn bytes_within(mut self, limit: usize) -> Res<Option<Vec<u8>>> {
        let announced = self.header(CONTENT_LENGTH.as_str()).and_then(|length| length.trim().parse::<u64>().ok());
        if announced.is_some_and(|length| length > limit as u64) {
            return Ok(None);
        }
        let mut body = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            if body.len() + chunk.len() > limit {
                return Ok(None);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Some(body))
    }

    /// The same as text.
    pub async fn text_within(self, limit: usize) -> Res<Option<String>> {
        let body = self.bytes_within(limit).await?;
        Ok(body.map(|body| String::from_utf8(body).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())))
    }
}
