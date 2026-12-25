//! `src/gateway/app-batch.ts`: the `app_send_batch` tool.
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use tb_core_api::MediaKind;
use tb_engine_api::{ToolCall, ToolCallResult, ToolDefinition};
use tb_engine_kit::Env;
use tb_engine_kit::app_artifact_args::batch_args;
use tb_js::hash::sha256_hex;
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortSignal, Promise, Res, Value, obj, path, schema, z};
use tb_protocol::attachment_mime::attachment_mime;
use tb_protocol::index::MAX_FILE_BYTES;

use crate::app_delivery::{AppDeliveryCache, AppDeliveryReceipt, app_artifact_key, read_unchanged};
use crate::app_tool_definitions::{PERMISSION_AWARE_PATH, definition, kind_property, text_property};
use crate::app_tools::{Artifact, Turn, publication, record_accepted_file, refusal, reply};
use crate::channel::{ARTIFACT_UPLOAD_ERROR, ArtifactBatch, GatewayArtifact};
use crate::receipts::ReceiptResult;
use tb_media::delivery_preflight::{preflight_core_delivery_path, resolve_core_delivery_roots};

pub fn batch_definition(permission_aware: bool) -> ToolDefinition {
    let path = if permission_aware { PERMISSION_AWARE_PATH } else { "Absolute workspace/output path." };
    let artifact = obj! {
        "type": "object",
        "properties": obj! { "path": text_property(path), "kind": kind_property(), "caption": text_property("Image title or attachment caption.") },
        "required": ["path", "kind"],
        "additionalProperties": false
    };
    let properties = obj! {
        "artifacts": obj! { "type": "array", "minItems": 1, "maxItems": 50, "items": artifact },
        "caption": text_property("Optional text published with the entire batch.")
    };
    definition(
        "app_send_batch",
        "Deliver a titled image gallery and/or mixed attachments in one message to the current App conversation. Up to 50 artifacts and 512 MiB total; optional batch and per-artifact captions. Returns a receipt only after publication. Do not send these artifacts again with other tools or text markers.",
        obj! { "type": "object", "properties": properties, "required": ["artifacts"], "additionalProperties": false },
    )
}

/// One published file, as it is stored in the receipt.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct SavedFile {
    path: String,
    name: String,
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caption: Option<String>,
    size: Value,
    sha256: String,
}

impl SavedFile {
    fn key(&self, conversation_id: &str) -> String {
        app_artifact_key(conversation_id, &self.path, &self.sha256, &self.kind, self.caption.as_deref())
    }

    /// What `app_send_file` would have returned for this file.
    fn single_result(&self, message_id: &str) -> Value {
        obj! {
            "delivered": true, "path": self.path.as_str(), "name": self.name.as_str(), "size": self.size, "sha256": self.sha256.as_str(),
            "messageId": message_id
        }
    }
}

schema! {
    fn saved_schema() = z::object([
        ("fingerprint", z::string()),
        ("error", z::string().optional()),
        ("delivered", z::boolean().optional()),
        ("messageId", z::string().optional()),
        (
            "files",
            z::array(z::object([
                ("path", z::string()), ("name", z::string()), ("kind", z::choice(["file", "image", "audio", "video"])),
                ("caption", z::string().optional()), ("size", z::number()), ("sha256", z::string()),
            ]))
            .optional(),
        ),
    ])
    .passthrough();
}

fn batch_key(keys: &[String], caption: Option<&str>) -> String {
    format!("batch:{}", sha256_hex(stringify(&(keys, caption.unwrap_or("")))))
}

/// A checked `app_send_batch` call.
struct Batch {
    turn: Rc<Turn>,
    artifacts: Vec<Artifact>,
    caption: Option<String>,
    fingerprint: String,
    message_id: String,
    signal: AbortSignal,
    on_activity: Option<Rc<dyn Fn()>>,
    /// From here on an error may mean that the message is visible.
    sending: Cell<bool>,
}

pub(crate) async fn deliver_app_batch(turn: Rc<Turn>, call: ToolCall, signal: AbortSignal) -> Res<ToolCallResult> {
    let Some(args) = batch_args().ok(&call.arguments) else {
        let expected = "1-50 artifacts with absolute path, kind and optional caption (12000 characters each, 200 KiB combined); no recipient override";
        return refusal(obj! { "error": "invalid_batch_arguments", "expected": expected });
    };
    let fingerprint = sha256_hex(stringify(&args));
    let key = format!("app-batch:{}:{}:{}", turn.input.conversation_id, call.session_id, call.call_id);
    let caption = args.str_prop("caption").map(str::to_owned);
    let batch = Batch {
        turn: turn.clone(),
        artifacts: args.arr_prop("artifacts").into_iter().flatten().map(Artifact::new).collect(),
        caption: caption.clone(),
        fingerprint: fingerprint.clone(),
        message_id: format!("msg_{}", &sha256_hex(&key)[..32]),
        signal: signal.clone(),
        on_activity: call.on_activity,
        sending: Cell::new(false),
    };
    let ReceiptResult::Done(saved) = turn.input.receipts.run(&key, Box::pin(async move { batch.run().await })).await? else {
        let error = if signal.is_aborted() { "turn_ended" } else { "delivery_uncertain" };
        return refusal(obj! { "error": error, "hint": "Check the conversation before retrying. This call will not publish twice." });
    };
    let Some(Value::Object(mut saved)) = saved_schema().parse_opt(saved.as_ref())? else { unreachable!("an object schema") };
    if saved.get("fingerprint").and_then(Value::as_str) != Some(fingerprint.as_str()) {
        return refusal(obj! { "error": "tool_call_id_reused_with_different_arguments" });
    }
    let files: Option<Vec<SavedFile>> = saved.shift_remove("files").map(serde_json::from_value).transpose()?;
    let message_id = saved.get("messageId").and_then(Value::as_str).filter(|id| !id.is_empty()).map(str::to_owned);
    if saved.get("delivered") == Some(&Value::Bool(true))
        && let (Some(message_id), Some(files)) = (message_id, &files)
    {
        // A durable call replay also seeds the current turn's content cache.
        let seed = |id: String, value: &dyn Fn() -> Value| {
            if publication(&turn.publications, &id).is_none() {
                turn.publications.borrow_mut().insert(id, Promise::resolved(value()));
            }
        };
        let keys: Vec<String> = files.iter().map(|file| file.key(&turn.input.conversation_id)).collect();
        seed(batch_key(&keys, caption.as_deref()), &|| obj! { ..saved, "files": files });
        for (file, key) in files.iter().zip(keys) {
            seed(key, &|| file.single_result(&message_id));
            if let Some(on_delivered) = &turn.input.on_delivered {
                on_delivered(AppDeliveryReceipt { path: file.path.clone(), message_id: message_id.clone(), sha256: file.sha256.clone() });
            }
        }
    }
    saved.shift_remove("fingerprint");
    if let Some(files) = files {
        let public = |file: SavedFile| {
            obj! { "name": file.name, "kind": file.kind, "caption" ?: file.caption, "size": file.size, "sha256": file.sha256 }
        };
        saved.insert("files".into(), files.into_iter().map(public).collect());
    }
    let failed = saved.get("error").is_some_and(ValueExt::truthy);
    if failed { refusal(saved.into()) } else { reply(saved.into()) }
}

impl Batch {
    async fn run(self) -> Res<Value> {
        let error = match self.publish().await {
            Ok(result) => return Ok(result),
            Err(error) => error,
        };
        let upload = error.is(ARTIFACT_UPLOAD_ERROR);
        if self.sending.get() && !upload {
            return Err(error);
        }
        let ended = self.signal.is_aborted();
        let code = if ended {
            "turn_ended"
        } else if upload {
            error.message()
        } else {
            "read-error"
        };
        Ok(obj! {
            "fingerprint": self.fingerprint.as_str(), "error": code, "published": false, "retryable": !ended,
            "hint": "No message was published. Correct the files or connection before retrying with a new call ID.",
            "status" ?: error.get("status").filter(|status| upload && status.truthy()),
            "index" ?: error.get("index").filter(|_| upload)
        })
    }

    async fn publish(&self) -> Res<Value> {
        let input = &self.turn.input;
        self.signal.throw_if_aborted()?;
        let roots = resolve_core_delivery_roots(&input.preflight(), &Env::current()).await;
        let refused = |error: &str, index: Option<usize>, hint: Option<&str>| {
            Ok(obj! { "fingerprint": self.fingerprint.as_str(), "error": error, "index" ?: index, "published": false, "hint" ?: hint })
        };
        let (mut checked, mut total) = (Vec::new(), 0);
        for (index, artifact) in self.artifacts.iter().enumerate() {
            self.signal.throw_if_aborted()?;
            let safe = match preflight_core_delivery_path(&artifact.path, &roots).await {
                Ok(safe) => safe,
                Err(rejected) => return refused(rejected.reason.as_str(), Some(index), None),
            };
            if safe.file_bytes == 0 {
                let hint = "The Hub does not accept empty attachments. Write the file contents before sending.";
                return refused("empty_file", Some(index), Some(hint));
            }
            total += safe.file_bytes;
            if total > MAX_FILE_BYTES as u64 {
                return Ok(obj! {
                    "fingerprint": self.fingerprint.as_str(), "error": "batch_too_large", "maxBytes": MAX_FILE_BYTES, "published": false
                });
            }
            checked.push(safe);
        }
        let (mut artifacts, mut files) = (Vec::new(), Vec::new());
        for (index, (safe, artifact)) in checked.iter().zip(&self.artifacts).enumerate() {
            self.signal.throw_if_aborted()?;
            // Every file has the size it had above, so the sum still fits.
            let Some(content) = read_unchanged(&safe.real_path, safe.file_bytes, &safe.file_identity, None).await? else {
                return refused("file_changed", Some(index), None);
            };
            let name = path::basename(&safe.real_path).to_owned();
            let mime = attachment_mime(&name);
            if artifact.kind == MediaKind::Image && !mime.starts_with("image/") {
                return refused("unsupported_image_type", Some(index), Some("Use kind=file for this format."));
            }
            files.push(SavedFile {
                path: safe.real_path.clone(),
                name: name.clone(),
                kind: artifact.kind.as_str().to_owned(),
                caption: artifact.caption.clone(),
                size: content.bytes.len().into(),
                sha256: content.sha256,
            });
            artifacts.push(GatewayArtifact { bytes: content.bytes, name, mime: mime.to_owned(), kind: artifact.kind, caption: artifact.caption.clone() });
        }
        self.signal.throw_if_aborted()?;
        let keys: Vec<String> = files.iter().map(|file| file.key(&input.conversation_id)).collect();
        if keys.iter().collect::<HashSet<_>>().len() != keys.len() {
            return refused("duplicate_batch_artifact", None, None);
        }
        let cache = &self.turn.publications;
        let batch_key = batch_key(&keys, self.caption.as_deref());
        let sent = match publication(cache, &batch_key) {
            Some(sent) => sent,
            None if keys.iter().any(|key| publication(cache, key).is_some()) => {
                return refused(
                    "batch_overlaps_existing_delivery",
                    None,
                    Some("Some identical artifacts have already been sent or are in flight. Verify their receipts; send only the remaining artifacts."),
                );
            }
            None => self.start(batch_key, keys, artifacts, files, cache),
        };
        self.sending.set(true);
        let mut result = sent.await?;
        result["fingerprint"] = self.fingerprint.as_str().into();
        Ok(result)
    }

    fn start(&self, batch_key: String, keys: Vec<String>, artifacts: Vec<GatewayArtifact>, files: Vec<SavedFile>, cache: &AppDeliveryCache) -> Promise<Value> {
        let input = &self.turn.input;
        let message = ArtifactBatch {
            conversation_id: input.conversation_id.clone(),
            message_id: self.message_id.clone(),
            reply_to: input.reply_to.clone(),
            artifacts,
            caption: self.caption.clone(),
            signal: self.signal.clone(),
            on_activity: self.on_activity.clone(),
        };
        let (turn, listed) = (self.turn.clone(), files.clone());
        let sent = Promise::start(async move {
            let message_id = turn.input.channel.send_artifact_batch(message).await?;
            for file in &listed {
                record_accepted_file(&turn, &file.path, &file.size, &file.kind, &message_id, "app_send_batch").await;
            }
            Ok(obj! { "delivered": true, "messageId": message_id, "files": listed })
        });
        cache.borrow_mut().insert(batch_key, sent.clone());
        // Reserve each member synchronously. Concurrent single-file calls share
        // this publication; overlapping batches cannot produce duplicate members.
        for (file, key) in files.into_iter().zip(keys) {
            let sent = sent.clone();
            let member = Promise::start(async move { Ok(file.single_result(sent.await?.str_prop("messageId").unwrap_or(""))) });
            cache.borrow_mut().insert(key, member);
        }
        sent
    }
}
