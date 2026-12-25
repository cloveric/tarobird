//! Attachments travel over authenticated HTTP, next to the socket.
use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;
use reqwest::Method;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use tb_js::abort::unless_aborted;
use tb_js::json::ValueExt;
use tb_js::string::encode_uri_component;
use tb_js::{AbortSignal, JsError, Res, Value, bail, blocking, hash, json, obj, schema, z};
use tb_protocol::index::CHUNK_BYTES;

use super::{GatewayChannel, TurnScope};

pub const ARTIFACT_UPLOAD_ERROR: &str = "GatewayArtifactUploadError";
const MAX_SCREENSHOT_BYTES: usize = 4 * 1024 * 1024;
/// Hashing more than this would hold up the event loop.
const INLINE_HASH_BYTES: usize = 256 * 1024;

/// Upload failed before any publish request. Safe to repair with a new call ID.
/// The message is `upload_failed` or `too-large`; `status` and `index` are
/// properties of the error.
pub fn artifact_upload_error(code: &str, status: Option<i64>, index: Option<usize>) -> JsError {
    let mut error = JsError::class(&[ARTIFACT_UPLOAD_ERROR], code);
    if let Some(status) = status {
        error = error.with("status", status);
    }
    if let Some(index) = index {
        error = error.with("index", index as i64);
    }
    error
}

schema! {
    fn created_schema() = z::object([("id", z::string())]);
    fn upload_status_schema() = z::object([("complete", z::boolean()), ("chunks", z::array(z::number()))]);
}

fn fetch_failed(error: reqwest::Error) -> JsError {
    JsError::type_error("fetch failed").with_cause(JsError::new(error.to_string()))
}

async fn sha256_hex(bytes: &Bytes) -> Res<String> {
    if bytes.len() <= INLINE_HASH_BYTES {
        return Ok(hash::sha256_hex(bytes));
    }
    let bytes = bytes.clone();
    blocking(move || hash::sha256_hex(&bytes)).await
}

impl GatewayChannel {
    fn call(&self, method: Method, endpoint: &str) -> reqwest::RequestBuilder {
        let transport = &self.0.transport;
        self.0.client.request(method, format!("{}/api/instance/{endpoint}", transport.http_url())).header(AUTHORIZATION, transport.auth_header())
    }

    pub(super) async fn download(&self, id: &str) -> Res<Bytes> {
        let response = self.call(Method::GET, &format!("attachments/{}", encode_uri_component(id))).send().await.map_err(fetch_failed)?;
        if !response.status().is_success() {
            bail!("resource_download_failed");
        }
        response.bytes().await.map_err(fetch_failed)
    }

    async fn http(&self, endpoint: &str, method: Method, body: Option<Bytes>, signal: Option<&AbortSignal>) -> Res<Value> {
        unless_aborted(signal, async {
            let mut request = self.call(method, endpoint);
            if let Some(body) = body {
                request = request.body(body);
            }
            let response = request.send().await.map_err(fetch_failed)?;
            let status = response.status();
            if !status.is_success() {
                let code = if status.as_u16() == 413 { "too-large" } else { "upload_failed" };
                return Err(artifact_upload_error(code, Some(i64::from(status.as_u16())), None));
            }
            json::parse(&String::from_utf8_lossy(&response.bytes().await.map_err(fetch_failed)?))
        })
        .await
    }

    /// Sends what the Hub does not have yet and completes the upload.
    async fn finish_upload(&self, id: &str, bytes: &Bytes, signal: Option<&AbortSignal>, activity: &dyn Fn()) -> Res {
        let status = upload_status_schema().parse(&self.http(&format!("uploads/{id}"), Method::GET, None, signal).await?)?;
        activity();
        if status["complete"] == true {
            return Ok(());
        }
        let stored: Vec<i64> = status.arr_prop("chunks").into_iter().flatten().filter_map(json::safe_integer).collect();
        for index in 0..bytes.len().div_ceil(CHUNK_BYTES) {
            if stored.contains(&(index as i64)) {
                continue;
            }
            let chunk = bytes.slice(index * CHUNK_BYTES..bytes.len().min((index + 1) * CHUNK_BYTES));
            self.http(&format!("uploads/{id}/{index}"), Method::PUT, Some(chunk), signal).await?;
            activity();
        }
        self.http(&format!("uploads/{id}/complete"), Method::POST, None, signal).await?;
        activity();
        Ok(())
    }

    /// `on_activity` only proves that the upload is alive.
    pub(super) async fn upload(
        &self,
        conversation_id: &str,
        bytes: &Bytes,
        name: &str,
        mime: &str,
        signal: Option<&AbortSignal>,
        on_activity: Option<&dyn Fn()>,
    ) -> Res<String> {
        let activity = || {
            if let Some(on_activity) = on_activity {
                on_activity();
            }
        };
        let request = obj! { "conversationId": conversation_id, "name": name, "mime": mime, "size": bytes.len(), "sha256": sha256_hex(bytes).await? };
        self.start_upload("uploads", request, bytes, signal, &activity).await
    }

    async fn start_upload(&self, endpoint: &str, request: Value, bytes: &Bytes, signal: Option<&AbortSignal>, activity: &dyn Fn()) -> Res<String> {
        let created = created_schema().parse(&self.http(endpoint, Method::POST, Some(json::stringify(&request).into()), signal).await?)?;
        activity();
        let id = created.str_prop("id").unwrap_or("").to_owned();
        self.finish_upload(&id, bytes, signal, activity).await?;
        Ok(id)
    }

    pub async fn workbench_image(&self, bytes: Bytes, mime: &str, name: &str, signal: Option<&AbortSignal>) -> Res<String> {
        let turn = TurnScope::current().filter(|turn| turn.is_user_turn());
        let Some(turn) = turn else { bail!("workbench_user_turn_required") };
        if turn.workbench_context_omitted.is_some() {
            bail!("workbench_context_unavailable");
        }
        let request = obj! {
            "conversationId": turn.conversation_id.as_str(), "contextMessageId": turn.message_id.as_deref(), "name": name, "mime": mime,
            "size": bytes.len(), "sha256": sha256_hex(&bytes).await?
        };
        self.start_upload("workbench/uploads", request, &bytes, signal, &|| {}).await
    }

    pub async fn workbench_screenshot(&self, request_id: &str, attachment_id: &str, signal: Option<&AbortSignal>) -> Res<Bytes> {
        let turn = TurnScope::current();
        let Some((turn, message_id)) = turn.as_ref().and_then(|turn| Some((turn, turn.message_id.as_deref()?))) else { bail!("workbench_user_turn_required") };
        let body = json::stringify(&obj! {
            "requestId": request_id, "attachmentId": attachment_id, "contextMessageId": message_id, "conversationId": turn.conversation_id.as_str()
        });
        unless_aborted(signal, async {
            let request = self.call(Method::POST, "workbench/screenshot").header(CONTENT_TYPE, "application/json").body(body);
            let response = request.send().await.map_err(fetch_failed)?;
            if !response.status().is_success() || response.content_length().is_some_and(|length| length > MAX_SCREENSHOT_BYTES as u64) {
                bail!("workbench_screenshot_download_failed");
            }
            let (mut image, mut chunks) = (BytesMut::new(), response.bytes_stream());
            while let Some(chunk) = chunks.next().await {
                let chunk = chunk.map_err(fetch_failed)?;
                if image.len() + chunk.len() > MAX_SCREENSHOT_BYTES {
                    bail!("workbench_screenshot_too_large");
                }
                image.extend_from_slice(&chunk);
            }
            Ok(image.freeze())
        })
        .await
    }
}
