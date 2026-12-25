//! Recordings and videos of the message: which attachments they are, and what
//! the request gains from them before the engine sees it.
use std::rc::Rc;

use tb_core_api::{ActiveRun, TranscribeMedia, TranscribeOptions};
use tb_js::string::{head16, trim};
use tb_js::{JsError, Res, obj, path, re};
use tb_locale::core_locale::{TranscriptionFailure, render_core_audio_transcription_failure};
use tb_locale::host_t;
use tb_media::asr_cloud::{TranscribeMediaOptions, is_cloud_asr_cancelled_error, is_cloud_asr_required_error};
use tb_media::media_transcript::{format_bridge_media_transcript, format_bridge_partial_media_transcript, partial_media_transcription};
use tb_media::message_normalizer::AttachmentKind;
use tb_media::shared_local_asr::{is_no_local_speech_error, is_qing_yu_unavailable_error, no_local_speech_error};
use tb_media::video_input::{PreparedVideoInput, VideoInputMode, VideoInputOptions, format_prepared_video_input};
use tb_media::voice::{TranscribeVoice, VoiceOptions, create_default_transcribe_voice, is_missing_speech_converter_error};
use tb_state::timeline_log::TimelineEventType;

use super::{Entry, Turn};
use crate::shared_turn::{is_transcribable_core_attachment, is_video_core_attachment};
use tb_delivery::files::DownloadedCoreAttachment;

pub(super) fn is_transcribable_core_media(downloaded: &DownloadedCoreAttachment) -> bool {
    is_transcribable_core_attachment(&downloaded.attachment, Some(&downloaded.local_path))
}

pub(super) fn is_video_core_media(downloaded: &DownloadedCoreAttachment) -> bool {
    is_video_core_attachment(&downloaded.attachment, Some(&downloaded.local_path))
}

/// The transcriber of this host. Its local settings are read once.
fn default_transcribe_media(path: String, options: TranscribeOptions) -> tb_js::promise::LocalFuture<'static, Res<String>> {
    thread_local!(static TRANSCRIBE: TranscribeVoice = create_default_transcribe_voice(VoiceOptions::default()));
    let TranscribeOptions { message_text, media_kind, state_dir, reuse, abort_signal, answers_failure: _ } = options;
    TRANSCRIBE.with(Rc::clone)(path, TranscribeMediaOptions { message_text, media_kind, state_dir, reuse, abort_signal })
}

/// `requestText.trim() ? `${requestText.trim()}\n${block}` : block`
fn append_block(request_text: &mut String, block: &str) {
    let text = trim(request_text);
    *request_text = if text.is_empty() { block.to_owned() } else { format!("{text}\n{block}") };
}

/// Marks a run as still preparing its media.
struct PreparingMedia(Rc<ActiveRun>);

impl PreparingMedia {
    fn new(run: &Rc<ActiveRun>) -> Self {
        run.preparing_media.set(true);
        Self(run.clone())
    }
}

impl Drop for PreparingMedia {
    fn drop(&mut self) {
        self.0.preparing_media.set(false);
    }
}

fn display_name(media: &DownloadedCoreAttachment) -> &str {
    media.attachment.file_name.as_deref().unwrap_or_else(|| path::basename(&media.local_path))
}

fn unavailable_marker(media: &DownloadedCoreAttachment) -> String {
    let name = re!(r"[\r\n\t]+").replace_all(display_name(media), " ");
    format!("[Bridge media transcription unavailable for {}; inspect or transcribe the attached file if needed.]", head16(&name, 240))
}

/// What the request text gained, and whether this was the end of the turn.
enum Transcribed {
    Next,
    TurnEnded,
}

impl Turn {
    /// Adds transcripts and video descriptions to the request and returns the
    /// paths the engine gets for the videos. `None`: a voice message could not
    /// be understood, the user knows, and the turn is over.
    pub(super) async fn prepare_media(&self, downloads: &[DownloadedCoreAttachment], request_text: &mut String) -> Res<Option<Vec<String>>> {
        let mut engine_video_paths = Vec::new();
        if downloads.is_empty() {
            return Ok(Some(engine_video_paths));
        }
        let _preparing = PreparingMedia::new(&self.run);
        let transcribe: TranscribeMedia = self.input.runtime.transcribe_media.clone().unwrap_or_else(|| Rc::new(default_transcribe_media));
        for media in downloads {
            let video = is_video_core_media(media);
            if video {
                let prepared = self.prepare_video(media).await?;
                let mode = prepared.mode;
                append_block(request_text, &format_prepared_video_input(display_name(media), &prepared));
                engine_video_paths.extend(prepared.frame_paths);
                engine_video_paths.push(media.local_path.clone());
                // Long/unprobeable clips are handed directly to the agent. It can
                // choose its own inspection strategy instead of paying for an
                // automatic full-audio transcription the user did not request.
                if mode == VideoInputMode::Direct {
                    continue;
                }
            }
            if let Err(error) = self.transcribe(&transcribe, media, video, request_text).await
                && let Transcribed::TurnEnded = self.without_transcript(media, video, error, request_text).await?
            {
                return Ok(None);
            }
        }
        Ok(Some(engine_video_paths))
    }

    async fn prepare_video(&self, media: &DownloadedCoreAttachment) -> Res<PreparedVideoInput> {
        let options = VideoInputOptions { abort_signal: Some(self.signal.clone()), ..VideoInputOptions::default() };
        match self.hooks.prepare_video_input()(media.local_path.clone(), options).await {
            Err(error) if self.signal.is_aborted() => Err(error),
            Err(_) => Ok(PreparedVideoInput { duration_seconds: None, frame_paths: Vec::new(), mode: VideoInputMode::Direct }),
            prepared => prepared,
        }
    }

    async fn transcribe(&self, transcribe: &TranscribeMedia, media: &DownloadedCoreAttachment, video: bool, request_text: &mut String) -> Res {
        let kind = media.attachment.kind;
        // Message text enables the 强制云端转写/强制本地转写 routing
        // overrides; the state folder hosts cloud ASR job dirs (`asr-jobs/`).
        let message_text = self.normalized.asr_routing_text.clone().unwrap_or_else(|| self.normalized.text.clone());
        let options = TranscribeOptions {
            message_text: Some(message_text),
            media_kind: Some(if video {
                "video"
            } else if kind == AttachmentKind::Audio {
                "audio"
            } else {
                "unknown"
            }),
            state_dir: Some(self.input.state_dir.clone()),
            reuse: Some((self.normalized.chat_id.clone(), media.attachment.file_key.clone())),
            // /stop and the run-card stop button must actually kill a cloud
            // transcription: without this the child ran to its wall clock while
            // the chat's queue slot stayed held and the stop reported success.
            abort_signal: Some(self.signal.clone()),
            // A genuine voice message has nothing but its words: a failure ends
            // the turn, with the reason as the reply.
            answers_failure: !video && kind != AttachmentKind::File,
        };
        let transcript = transcribe(media.local_path.clone(), options).await?;
        if !trim(&transcript).is_empty() {
            append_block(request_text, &format_bridge_media_transcript(display_name(media), &transcript));
        } else if kind == AttachmentKind::File {
            append_block(request_text, &unavailable_marker(media));
        } else if !video {
            // An empty voice transcript has no usable engine input. Use the
            // existing failure path instead of dispatching an empty turn.
            return Err(no_local_speech_error());
        }
        Ok(())
    }

    async fn without_transcript(&self, media: &DownloadedCoreAttachment, video: bool, error: JsError, request_text: &mut String) -> Res<Transcribed> {
        // An operator stop is not a transcription failure: reporting it as one
        // produced a misleading "转写失败" notice plus an error timeline entry
        // right after the user pressed stop. The turn's own abort path already
        // reports the interruption.
        if is_cloud_asr_cancelled_error(&error) || self.signal.is_aborted() {
            return Err(error);
        }
        let (kind, file_name) = (media.attachment.kind, media.attachment.file_name.as_deref());
        if let Some(partial) = partial_media_transcription(&error) {
            let block = format_bridge_partial_media_transcript(display_name(media), &partial.transcript, &partial.failed_chunk_numbers, partial.total_chunks);
            append_block(request_text, &block);
            let entry = Entry::outcome("partial").detail("media transcription incomplete; partial transcript preserved").metadata(obj! {
                "fileName" ?: file_name, "kind": kind.as_str(), "failedChunkNumbers": partial.failed_chunk_numbers.as_slice(),
                "totalChunks": partial.total_chunks, "phase": "prepare"
            });
            self.timeline(TimelineEventType::FileAccepted, entry).await;
            return Ok(Transcribed::Next);
        }
        let cloud_required = is_cloud_asr_required_error(&error);
        if cloud_required {
            append_block(
                request_text,
                "[Bridge cloud-only transcription did not produce usable text. Do not automatically re-upload, retry transcription, or switch to local. Explain the result to the user; wait for an explicit retry request.]",
            );
        }
        let passed_through = obj! { "fileName" ?: file_name, "kind": kind.as_str(), "phase": "prepare" };
        // A video always has a usable fallback: extracted frames for a short
        // clip, or the original local path for a long/unprobeable one. Silent
        // clips and ASR outages must not prevent the model from seeing the
        // visual content.
        if video {
            let entry = Entry::outcome("accepted").detail("video audio transcription failed; visual input passed through").metadata(passed_through);
            self.timeline(TimelineEventType::FileAccepted, entry).await;
            return Ok(Transcribed::Next);
        }
        // A PROMOTED file (a recording sent as a document) still has the file
        // itself to work with, so a failed transcription must NOT end the turn
        // with "转写失败" — before this promotion existed the file simply reached
        // the engine. Log it and fall through; the engine gets the path and can
        // handle it. A genuine voice/video MESSAGE has nothing else, so it keeps
        // the failure reply.
        if kind == AttachmentKind::File {
            if !cloud_required {
                append_block(request_text, &unavailable_marker(media));
            }
            let entry = Entry::outcome("accepted").detail("promoted media transcription failed; file passed through").metadata(passed_through);
            self.timeline(TimelineEventType::FileAccepted, entry).await;
            return Ok(Transcribed::Next);
        }
        let text = if is_no_local_speech_error(&error) {
            host_t!(self.locale, "请检查录音内容后重试。")
        } else {
            render_core_audio_transcription_failure(self.locale, failure_reason(&error))
        };
        self.reply_text(text).await?;
        let entry = Entry::outcome("error").detail("lark media transcription failed").metadata(obj! { "phase": "prepare", "kind": kind.as_str() });
        self.timeline(TimelineEventType::TurnCompleted, entry).await;
        Ok(Transcribed::TurnEnded)
    }
}

fn failure_reason(error: &JsError) -> TranscriptionFailure {
    if is_cloud_asr_required_error(error) {
        return match error.get_str("reason").as_deref() {
            Some("failed") => TranscriptionFailure::Failed,
            Some("empty") => TranscriptionFailure::Empty,
            Some("audio") => TranscriptionFailure::Audio,
            _ => TranscriptionFailure::Unknown,
        };
    }
    if is_qing_yu_unavailable_error(error) {
        TranscriptionFailure::Qingyu
    } else if is_missing_speech_converter_error(error) {
        TranscriptionFailure::Converter
    } else {
        TranscriptionFailure::Unknown
    }
}
