//! New messages: text, cards, widgets and files.
use std::rc::Rc;

use bytes::Bytes;
use tb_core_api::{MediaKind, SendInput, SendOptions};
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortSignal, JsError, Res, Value, bail, obj, path};
use tb_media::channel_profile::record_final_artifact;
use tb_protocol::attachment_mime::attachment_mime;
use tb_protocol::forwarding::message_attachment_ids;
use tb_protocol::widget::widget_block;
use tb_protocol::workbench::workbench_published_source;

use super::cards::card_status;
use super::http::{ARTIFACT_UPLOAD_ERROR, artifact_upload_error};
use super::{GatewayChannel, blocks, is_type, new_id};
use crate::widget::validate_widget;
use crate::widget_policy::widgets_enabled;

#[derive(Clone, Debug)]
pub struct GatewayArtifact {
    pub bytes: Bytes,
    pub name: String,
    pub mime: String,
    pub kind: MediaKind,
    pub caption: Option<String>,
}

/// One message with one or more files. The caller owns path validation and the
/// durable tool-call receipt.
pub struct ArtifactBatch {
    pub conversation_id: String,
    pub message_id: String,
    pub reply_to: Option<String>,
    pub artifacts: Vec<GatewayArtifact>,
    pub caption: Option<String>,
    pub signal: AbortSignal,
    /// Proof that a long upload is alive.
    pub on_activity: Option<Rc<dyn Fn()>>,
}

pub struct WidgetPublication {
    pub conversation_id: String,
    pub message_id: String,
    pub reply_to: Option<String>,
    pub widget: Value,
    pub signal: AbortSignal,
}

fn text_block(text: &str) -> Value {
    obj! { "type": "text", "text": text }
}

fn file_block(attachment_id: &str, kind: MediaKind, name: &str, size: usize, mime: &str) -> Value {
    if kind == MediaKind::Audio {
        obj! { "type": "audio", "attachmentId": attachment_id, "name": name }
    } else {
        obj! { "type": "file", "attachmentId": attachment_id, "name": name, "size": size, "mime": mime }
    }
}

fn audio_mime(name: &str) -> &'static str {
    match path::extname(name).to_lowercase().as_str() {
        ".ogg" | ".opus" => "audio/ogg",
        ".mp3" => "audio/mpeg",
        ".m4a" | ".mp4" => "audio/mp4",
        ".aac" => "audio/aac",
        ".wav" => "audio/wav",
        ".flac" => "audio/flac",
        ".webm" => "audio/webm",
        _ => "application/octet-stream",
    }
}

fn record_artifact(message: &Value) {
    let own = |key: &str| message.str_prop(key).unwrap_or("");
    record_final_artifact(own("id"), own("conversationId"), message.str_prop("replyTo"));
}

/// The error of a failed upload; anything else that went wrong is one too.
fn as_upload_error(error: &JsError, index: Option<usize>) -> JsError {
    if !error.is(ARTIFACT_UPLOAD_ERROR) {
        return artifact_upload_error("upload_failed", None, index);
    }
    artifact_upload_error(error.message(), error.get("status").and_then(|status| status.as_i64()), index)
}

impl GatewayChannel {
    pub(super) async fn send_message(&self, to: &str, input: SendInput, options: SendOptions) -> Res<String> {
        let mut id = new_id("msg");
        let (mut content, mut widget_fallback, mut status, mut after_publish) = (Vec::new(), None, "complete", None);
        match input {
            SendInput::Text(text) | SendInput::Markdown(text) => content.push(text_block(&text)),
            SendInput::Widget(raw) => {
                let widget = validate_widget(&raw)?;
                let own = |key: &str| widget.str_prop(key).unwrap_or("");
                let fallback = text_block(&format!("{}\n\n{}", own("title"), own("summary")));
                if widgets_enabled() {
                    content.push(widget_block(&widget)?);
                    widget_fallback = Some(fallback);
                } else {
                    content.push(fallback);
                }
            }
            SendInput::Card(card) => {
                let index = card.body.prop("appRunSegment").and_then(|segment| segment.i64_prop("index")).filter(|index| *index > 0);
                if let Some(index) = index {
                    // Continuation cards use monotonically ordered `msg_z<index>_<hex>` IDs
                    // (lexicographically greater than standard `msg_<hex>` IDs and ordered by
                    // segment index) so Hub `(created_at, id)` and App `compareMessages` agree
                    // even when adjacent messages share the exact same millisecond.
                    let count = self.0.segment_card_seq.get() + 1;
                    self.0.segment_card_seq.set(count);
                    id = new_id(&format!("msg_z{index:06}_{count:06}"));
                }
                status = card_status(&card);
                let prepared = self.run_card(card, &id, to).await?;
                content.push(prepared.block);
                after_publish = Some(prepared.after_publish);
            }
            SendInput::Post(post) => {
                if !post.is_object() {
                    bail!("invalid_post");
                }
                content.push(text_block(&stringify(&post)));
            }
            SendInput::Media { kind, source, file_name, caption } => {
                content.extend(caption.as_deref().map(text_block));
                let name = file_name.unwrap_or_else(|| {
                    match kind {
                        MediaKind::Image => "image.png",
                        MediaKind::Audio => "recording.ogg",
                        _ => "attachment.bin",
                    }
                    .to_owned()
                });
                let mime = match kind {
                    MediaKind::Image => "image/png",
                    MediaKind::Audio => audio_mime(&name),
                    _ => attachment_mime(&name),
                };
                let attachment_id = self.upload(to, &source, &name, mime, None, None).await?;
                content.push(match kind {
                    MediaKind::Image => obj! { "type": "image", "attachmentId": attachment_id },
                    _ => file_block(&attachment_id, kind, &name, source.len(), mime),
                });
            }
        }
        let request = |content: &[Value]| {
            obj! {
                "id": id.as_str(), "conversationId": to, "blocks": content.to_vec(), "replyTo" ?: options.reply_to.as_deref(),
                "version": 1, "status": status
            }
        };
        let mut published = self.publish(request(&content)).await;
        if let (Err(error), Some(fallback)) = (&published, widget_fallback)
            && matches!(error.message(), "widgets_disabled" | "widget_settings_unavailable")
        {
            // A compatibility directive cannot receive a native error result. Keep
            // its useful conclusion if the host disabled the visual in flight.
            content[0] = fallback;
            published = self.publish(request(&content)).await;
        }
        let message = published?;
        if !message_attachment_ids(blocks(&message)).is_empty() {
            record_artifact(&message);
        }
        self.remember_message(message);
        drop(after_publish);
        Ok(id)
    }

    /// Returns the message id and the source for the Workbench.
    pub async fn send_widget(&self, input: WidgetPublication) -> Res<(String, Option<Value>)> {
        input.signal.throw_if_aborted()?;
        if !widgets_enabled() {
            bail!("widgets_disabled");
        }
        let block = widget_block(&validate_widget(&input.widget)?)?;
        let message = self.publish_new(&input.message_id, &input.conversation_id, input.reply_to.as_deref(), vec![block]).await?;
        let source = workbench_published_source(&message)?;
        Ok((message.str_prop("id").unwrap_or("").to_owned(), source))
    }

    async fn publish_new(&self, id: &str, conversation_id: &str, reply_to: Option<&str>, blocks: Vec<Value>) -> Res<Rc<Value>> {
        let message = self
            .publish(obj! {
                "id": id, "conversationId": conversation_id, "replyTo" ?: reply_to, "blocks": blocks, "version": 1, "status": "complete"
            })
            .await?;
        self.remember_message(message.clone());
        Ok(message)
    }

    /// Uploads all files; only then may something become visible.
    async fn upload_all(&self, input: &ArtifactBatch, numbered: bool) -> Res<Vec<String>> {
        let mut uploaded = Vec::new();
        let mut run = async || {
            for artifact in &input.artifacts {
                input.signal.throw_if_aborted()?;
                let id = self
                    .upload(&input.conversation_id, &artifact.bytes, &artifact.name, &artifact.mime, Some(&input.signal), input.on_activity.as_deref())
                    .await?;
                uploaded.push(id);
            }
            input.signal.throw_if_aborted()
        };
        let ran = run().await;
        match ran {
            Ok(()) => Ok(uploaded),
            Err(error) => {
                let index = Some(uploaded.len()).filter(|index| numbered && *index < input.artifacts.len());
                Err(as_upload_error(&error, index))
            }
        }
    }

    async fn publish_artifacts(&self, input: &ArtifactBatch, content: Vec<Value>) -> Res<String> {
        let message = self.publish_new(&input.message_id, &input.conversation_id, input.reply_to.as_deref(), content).await?;
        record_artifact(&message);
        Ok(message.str_prop("id").unwrap_or("").to_owned())
    }

    /// Native App delivery publishes the caption and the one attachment in one
    /// message.
    pub async fn send_artifact(&self, input: ArtifactBatch) -> Res<String> {
        let uploaded = self.upload_all(&input, false).await?;
        let mut content: Vec<Value> = input.caption.as_deref().filter(|caption| !caption.is_empty()).map(text_block).into_iter().collect();
        for (artifact, id) in input.artifacts.iter().zip(&uploaded) {
            content.push(match artifact.kind {
                MediaKind::Image => obj! { "type": "image", "attachmentId": id.as_str(), "title": artifact.name.as_str() },
                kind => file_block(id, kind, &artifact.name, artifact.bytes.len(), &artifact.mime),
            });
        }
        self.publish_artifacts(&input, content).await
    }

    /// Publish only after every upload has completed. No partial visible gallery.
    pub async fn send_artifact_batch(&self, input: ArtifactBatch) -> Res<String> {
        let uploaded = self.upload_all(&input, true).await?;
        let mut content: Vec<Value> = input.caption.as_deref().filter(|caption| !caption.is_empty()).map(text_block).into_iter().collect();
        for (artifact, id) in input.artifacts.iter().zip(&uploaded) {
            let caption = artifact.caption.as_deref().filter(|caption| !caption.is_empty());
            if artifact.kind == MediaKind::Image {
                let image = obj! { "type": "image", "attachmentId": id.as_str(), "name": artifact.name.as_str(), "text": caption.unwrap_or(&artifact.name) };
                let gallery = content.last_mut().filter(|block| is_type(block, "card")).and_then(|card| card["elements"].as_array_mut());
                match gallery {
                    Some(images) => images.push(image),
                    None => content.push(obj! { "type": "card", "elements": vec![image] }),
                }
                continue;
            }
            content.extend(caption.map(text_block));
            content.push(file_block(id, artifact.kind, &artifact.name, artifact.bytes.len(), &artifact.mime));
        }
        self.publish_artifacts(&input, content).await
    }

    /// Stage a temporary side output through normal authenticated uploads. No
    /// message is published; unreferenced blobs use the existing orphan policy.
    pub async fn upload_side_artifact(
        &self,
        conversation_id: &str,
        artifact: &GatewayArtifact,
        signal: &AbortSignal,
        on_activity: Option<&dyn Fn()>,
    ) -> Res<String> {
        signal.throw_if_aborted()?;
        self.upload(conversation_id, &artifact.bytes, &artifact.name, &artifact.mime, Some(signal), on_activity).await
    }
}
