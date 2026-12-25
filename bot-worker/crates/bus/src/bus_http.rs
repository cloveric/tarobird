//! `src/bus/bus-http.ts`
use std::error::Error;
use std::io;

use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;
use reqwest::header::{CONNECTION, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, redirect};
use tb_engine_kit::http::local_client;
use tb_js::{AbortSignal, JsError, Res};

/// A complete engine turn can return a large document, but never buffer an
/// unbounded response from another local process.
pub const MAX_BUS_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BusHttpResponse {
    pub status: u16,
    pub body: String,
}

/// Connections are never kept: a peer may stop or be replaced at any time, and
/// a reused connection could end before the peer has seen the request.
fn build_client() -> Client {
    local_client()
        .redirect(redirect::Policy::none())
        .retry(reqwest::retry::never())
        .pool_max_idle_per_host(0)
        .tcp_nodelay(true)
        .build()
        .expect("fixed settings")
}

pub(crate) fn client() -> Client {
    thread_local!(static CLIENT: Client = build_client());
    CLIENT.with(Client::clone)
}

/// Text in a header travels as Latin-1, as Node writes it.
fn header_value(name: &str, value: &str) -> Res<HeaderValue> {
    let bytes: Option<Vec<u8>> = value.chars().map(|ch| u8::try_from(u32::from(ch)).ok()).collect();
    bytes
        .and_then(|bytes| HeaderValue::from_maybe_shared(Bytes::from(bytes)).ok())
        .ok_or_else(|| JsError::type_error(format!("Invalid character in header content [\"{name}\"]")).with_code("ERR_INVALID_CHAR"))
}

fn response_too_large() -> JsError {
    JsError::new("Bus response exceeds the response limit").with_code("BUS_RESPONSE_TOO_LARGE")
}

/// Keeps the one difference callers look at: whether anyone was listening.
fn connection_error(error: &reqwest::Error) -> JsError {
    let mut source = error.source();
    while let Some(cause) = source {
        if let Some(cause) = cause.downcast_ref::<io::Error>()
            && cause.kind() == io::ErrorKind::ConnectionRefused
        {
            return JsError::new("connect ECONNREFUSED").with_code("ECONNREFUSED");
        }
        source = cause.source();
    }
    JsError::new("Bus response was interrupted").with_code("ECONNRESET")
}

/// Single POST, no redirects or retries. The caller owns the absolute deadline:
/// the client imposes none of its own, because a delegated turn may take long.
pub async fn post_bus_turn(url: &str, headers: &[(&'static str, String)], body: Bytes, signal: &AbortSignal) -> Res<BusHttpResponse> {
    let mut all = HeaderMap::new();
    for (name, value) in headers {
        all.insert(HeaderName::from_static(name), header_value(name, value)?);
    }
    all.insert(CONNECTION, HeaderValue::from_static("close"));
    let exchange = async {
        let response = client().post(url).headers(all).body(body).send().await.map_err(|error| connection_error(&error))?;
        let status = response.status().as_u16();
        if response.content_length().is_some_and(|length| length > MAX_BUS_RESPONSE_BYTES as u64) {
            return Err(response_too_large());
        }
        let mut body = BytesMut::new();
        let mut chunks = response.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|error| connection_error(&error))?;
            if body.len() + chunk.len() > MAX_BUS_RESPONSE_BYTES {
                return Err(response_too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(BusHttpResponse { status, body: String::from_utf8_lossy(&body).into_owned() })
    };
    signal.race(exchange).await
}
