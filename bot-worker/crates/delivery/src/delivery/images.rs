//! Pictures of an answer. They arrive together as one card, each with its title
//! above it; only a picture that cannot be stored for a card is sent on its own.
use bytes::Bytes;
use tb_core_api::{Card, MediaKind, SendInput};
use tb_js::json::number_text;
use tb_js::path::basename;
use tb_js::string::trim;
use tb_js::{JsError, Res, Value, obj, re};
use tb_media::delivery_preflight::{CoreFileRejectReason, CoreSendArtifact, CoreSendPathKind, preflight_core_delivery_path};

use super::Delivery;
use super::files::{CORE_BATCH_UPLOAD_MAX_BYTES, Rejection, render_core_file_delivery_error};
use crate::redaction::redact_core_error_detail;

/// A picture as an answer names it.
pub(super) struct ImageArtifact {
    pub path: String,
    pub caption: Option<String>,
}

impl From<CoreSendArtifact> for ImageArtifact {
    fn from(CoreSendArtifact { path, caption, .. }: CoreSendArtifact) -> Self {
        Self { path, caption: caption.filter(|caption| !caption.is_empty()) }
    }
}

struct CheckedImage<'a> {
    artifact: &'a ImageArtifact,
    real_path: String,
    bytes: u64,
}

/// `CoreUploadedImage`
pub(super) struct UploadedImage<'a> {
    pub path: &'a str,
    pub real_path: &'a str,
    pub caption: Option<&'a str>,
    pub key: String,
    pub bytes: usize,
    /// Only a single picture keeps its content until its card is out.
    pub body: Option<Bytes>,
}

/// `buildCoreImageCard`
fn build_core_image_card(images: &[UploadedImage<'_>]) -> Value {
    let mut elements = Vec::with_capacity(images.len() * 2);
    for image in images {
        if let Some(caption) = image.caption {
            elements.push(obj! { "tag": "markdown", "content": caption });
        }
        let alt = obj! { "tag": "plain_text", "content": image.caption.unwrap_or("图片") };
        elements.push(obj! { "tag": "img", "img_key": image.key.as_str(), "alt": alt });
    }
    obj! {
        "schema": "2.0",
        "config": obj! { "update_multi": true },
        "body": obj! { "direction": "vertical", "padding": "12px 12px 12px 12px", "elements": Value::Array(elements) },
    }
}

/// A part of an error: another error or a value attached to one.
enum Record {
    Error(JsError),
    Value(Value),
}

impl Record {
    fn get(&self, key: &str) -> Option<Record> {
        match (self, key) {
            (Self::Error(error), "message") => Some(Self::Value(error.message().into())),
            (Self::Error(error), "code") if error.code().is_some() => error.code().map(|code| Self::Value(code.into())),
            (Self::Error(error), "cause") if error.cause().is_some() => error.cause().cloned().map(Self::Error),
            (Self::Error(error), _) => error.get(key).map(Self::Value),
            (Self::Value(value), _) => value.get(key).cloned().map(Self::Value),
        }
    }

    fn text(&self, key: &str) -> Option<String> {
        match self.get(key)? {
            Self::Value(Value::String(text)) => Some(text),
            Self::Value(Value::Number(number)) => number.as_f64().map(number_text),
            _ => None,
        }
    }
}

/// `isExplicitCoreCardSizeError`. The App or a proxy says so with a status or in
/// words, in the error itself or in what caused it.
fn is_explicit_core_card_size_error(error: &JsError) -> bool {
    let mut records = vec![Record::Error(error.clone())];
    let mut next = 0;
    while next < records.len() && next < 8 {
        for key in ["cause", "response", "data", "error"] {
            let found = records[next].get(key);
            records.extend(found.filter(|found| matches!(found, Record::Error(_) | Record::Value(Value::Object(_) | Value::Array(_)))));
        }
        next += 1;
    }
    records.truncate(8);
    let too_large = |record: &Record| {
        let status = ["statusCode", "status"].iter().find_map(|key| record.get(key).filter(|status| !matches!(status, Record::Value(Value::Null))));
        match status {
            Some(Record::Value(Value::Number(status))) => status.as_f64() == Some(413.0),
            Some(Record::Value(Value::String(status))) => trim(&status).parse() == Ok(413.0),
            _ => false,
        }
    };
    if records.iter().any(too_large) {
        return true;
    }
    let mut evidence = vec![error.message().to_owned()];
    evidence.extend(records.iter().flat_map(|record| ["message", "msg", "error", "code"].iter().filter_map(|key| record.text(key))));
    let evidence = evidence.join(" ");
    re!(r"(?:card|message|payload|request|entity).{0,48}(?:too large|oversi(?:ze|zed)|exceeds?.{0,24}(?:size|limit))", "iu").test(&evidence)
        || re!(r"(?:too large|oversi(?:ze|zed)|exceeds?.{0,24}(?:size|limit)).{0,48}(?:card|message|payload|request|entity)", "iu").test(&evidence)
}

impl Delivery<'_> {
    /// `sendCoreImageArtifactBatch`. All paths are checked before the first
    /// picture is read. `false` also when nothing is left to send.
    pub(super) async fn send_images(&self, images: &[ImageArtifact]) -> Res<bool> {
        let roots = self.roots().await;
        let (mut ok, mut batches, mut batch_bytes) = (true, Vec::<Vec<CheckedImage<'_>>>::new(), 0);
        for artifact in images {
            let file = match preflight_core_delivery_path(&artifact.path, &roots).await {
                Ok(file) => file,
                Err(refused) => {
                    ok = false;
                    let text = self.refused(&artifact.path, CoreSendPathKind::Image, refused).await;
                    self.notice(text).await?;
                    continue;
                }
            };
            let image = CheckedImage { artifact, real_path: file.real_path, bytes: file.file_bytes };
            match batches.last_mut().filter(|_| batch_bytes + image.bytes <= CORE_BATCH_UPLOAD_MAX_BYTES) {
                Some(batch) => {
                    batch_bytes += image.bytes;
                    batch.push(image);
                }
                None => {
                    batch_bytes = image.bytes;
                    batches.push(vec![image]);
                }
            }
        }
        if batches.is_empty() {
            return Ok(false);
        }
        for batch in &batches {
            ok &= self.send_image_batch(batch).await?;
        }
        Ok(ok)
    }

    /// `deliverCorePendingImages`: a titled series arrives as one card rather
    /// than one card per picture. A picture is read only when it is its turn, so
    /// that a long series is never in memory at once.
    async fn send_image_batch(&self, images: &[CheckedImage<'_>]) -> Res<bool> {
        let (mut ok, mut uploaded) = (true, Vec::with_capacity(images.len()));
        for CheckedImage { artifact, real_path, .. } in images {
            let path = artifact.path.as_str();
            let Some(body) = self.read(path, real_path, CoreSendPathKind::Image).await? else {
                ok = false;
                continue;
            };
            let bytes = body.len();
            match self.upload_image(&body).await {
                Some(key) => uploaded.push(UploadedImage { path, real_path, caption: artifact.caption.as_deref(), key, bytes, body: None }),
                None => ok &= self.send_bare_image(body, path, real_path).await,
            }
        }
        Ok(self.send_image_card(&uploaded).await && ok)
    }

    /// `uploadCoreImageKey`
    pub(super) async fn upload_image(&self, body: &Bytes) -> Option<String> {
        self.input.channel.upload_image(body.clone()).await.ok().flatten().filter(|key| !key.is_empty())
    }

    /// `sendCoreImageCardOrSplit`: one card for all pictures. It is split only
    /// after an explicit size rejection, never after a timeout or connection
    /// reset: those errors may happen after the App accepted the card, so
    /// retrying would duplicate the pictures.
    pub(super) async fn send_image_card(&self, images: &[UploadedImage<'_>]) -> bool {
        let (mut ok, mut parts) = (true, vec![images]);
        while let Some(part) = parts.pop().filter(|part| !part.is_empty()) {
            let Err(error) = self.send(SendInput::Card(Card::from(build_core_image_card(part)))).await else {
                for image in part {
                    self.accepted(basename(image.real_path), image.bytes, CoreSendPathKind::Image, None).await;
                }
                continue;
            };
            if !is_explicit_core_card_size_error(&error) {
                ok = false;
                let reason = CoreFileRejectReason::DeliveryUncertain;
                for UploadedImage { path, real_path, .. } in part {
                    let detail = Some(redact_core_error_detail(&error));
                    self.rejected(Rejection { path, real_path: Some(real_path), reason, detail, kind: CoreSendPathKind::Image }).await;
                }
                let _ = self.notice(render_core_file_delivery_error(reason, self.locale, None, None, None)).await;
            } else if let [only] = part {
                let body = match &only.body {
                    Some(body) => Some(body.clone()),
                    None => self.read(only.path, only.real_path, CoreSendPathKind::Image).await.ok().flatten(),
                };
                ok &= match body {
                    Some(body) => self.send_bare_image(body, only.path, only.real_path).await,
                    None => false,
                };
            } else {
                let (first, second) = part.split_at(part.len() / 2);
                parts.extend([second, first]);
            }
        }
        ok
    }

    /// `sendCoreImageWithFileFallback`: a picture that the App does not accept
    /// as one is sent as a file.
    pub(super) async fn send_bare_image(&self, source: Bytes, path: &str, real_path: &str) -> bool {
        let (bytes, file_name) = (source.len(), basename(real_path));
        let reason = CoreFileRejectReason::UploadFailed;
        let image = SendInput::Media { kind: MediaKind::Image, source: source.clone(), file_name: None, caption: None };
        let Err(error) = self.send(image).await else {
            self.accepted(file_name, bytes, CoreSendPathKind::Image, None).await;
            return true;
        };
        let detail = Some(format!("image delivery failed; falling back to file: {}", error.message()));
        self.rejected(Rejection { path, real_path: Some(real_path), reason, detail, kind: CoreSendPathKind::Image }).await;
        let file = SendInput::Media { kind: MediaKind::File, source, file_name: Some(file_name.to_owned()), caption: None };
        let Err(error) = self.send(file).await else {
            self.accepted(file_name, bytes, CoreSendPathKind::File, Some(CoreSendPathKind::Image)).await;
            return true;
        };
        let detail = Some(format!("image file fallback failed: {}", error.message()));
        self.rejected(Rejection { path, real_path: Some(real_path), reason, detail, kind: CoreSendPathKind::File }).await;
        let _ = self.notice(render_core_file_delivery_error(reason, self.locale, None, Some(file_name), None)).await;
        false
    }
}
