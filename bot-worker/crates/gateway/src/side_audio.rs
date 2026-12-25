//! `src/gateway/side-audio.ts`
use tb_core_api::{TranscribeMedia, TranscribeOptions};
use tb_engine_api::SideAttachment;
use tb_js::fs::{Flag, write};
use tb_js::string::{head16, len16};
use tb_js::{AbortSignal, Res, re};
use tb_media::media_extensions::has_transcribable_audio_extension;
use tb_media::media_transcript::{format_bridge_media_transcript, format_bridge_partial_media_transcript, partial_media_transcription};
use tb_protocol::voice_presentation::is_generated_voice_filename;

use crate::side_attachments::SIDE_INLINE_TEXT_LIMIT;
use crate::side_sessions::{SideAttachmentRef, side_session_error};
use tb_media::asr_cloud::is_cloud_asr_cancelled_error;

fn is_audio(mime: &str) -> bool {
    re!(r"^audio\/", "i").test(mime)
}

/// Audio recordings an engine could otherwise receive only as opaque bytes.
/// Uploaded audio files and video keep their existing binary delivery.
pub fn is_side_audio(file: &SideAttachment, reference: &SideAttachmentRef) -> bool {
    file.kind == "binary" && is_audio(&reference.mime) && reference.recording.unwrap_or_else(|| is_generated_voice_filename(&reference.name))
}

pub struct SideAudioInput<'a> {
    pub files: Vec<SideAttachment>,
    pub refs: &'a [SideAttachmentRef],
    pub transcribe: TranscribeMedia,
    pub state_dir: String,
    /// Asked again for every recording.
    pub question: &'a dyn Fn() -> Option<String>,
    pub signal: AbortSignal,
}

/// Replaces verified private audio copies with host-ASR transcripts, through
/// the main conversation's transcriber and cloud routing. Nothing is published
/// or kept: no progress card, message, parent-session input or host transcript
/// cache entry; the transcript lives beside the private copy until release.
/// A failed or empty transcription is an error before any engine call, so the
/// question stays retryable; the turn's signal stops the ASR itself.
pub async fn transcribe_side_audio(input: SideAudioInput<'_>) -> Res<Vec<SideAttachment>> {
    let SideAudioInput { files, refs, transcribe, state_dir, question, signal } = input;
    // Transcripts share the inline budget left after ordinary text attachments.
    let inlined: usize = files.iter().filter(|file| file.kind == "text").filter_map(|file| file.text.as_deref()).map(len16).sum();
    let mut budget = SIDE_INLINE_TEXT_LIMIT.saturating_sub(inlined);
    let mut result = Vec::new();
    for file in files {
        let recording = refs.iter().find(|reference| reference.id == file.attachment_id).filter(|reference| is_side_audio(&file, reference));
        let Some(reference) = recording else {
            result.push(file);
            continue;
        };
        signal.throw_if_aborted()?;
        // Declared type alone never skips the stream check before a cloud upload.
        let certain = is_audio(&reference.mime) && has_transcribable_audio_extension(&reference.name);
        let options = TranscribeOptions {
            message_text: question().filter(|text| !text.is_empty()),
            media_kind: Some(if certain { "audio" } else { "unknown" }),
            state_dir: Some(state_dir.clone()),
            reuse: None,
            abort_signal: Some(signal.clone()),
            answers_failure: false,
        };
        let block = match transcribe(file.path.clone(), options).await {
            Ok(transcript) => format_bridge_media_transcript(&reference.name, &transcript),
            Err(error) if signal.is_aborted() => return Err(error),
            Err(error) if is_cloud_asr_cancelled_error(&error) => return Err(side_session_error("cancelled")),
            Err(error) => match partial_media_transcription(&error) {
                // As in the main conversation, usable speech survives with its
                // gaps marked.
                Some(partial) => {
                    format_bridge_partial_media_transcript(&reference.name, &partial.transcript, &partial.failed_chunk_numbers, partial.total_chunks)
                }
                None => return Err(side_session_error("failed")),
            },
        };
        if block.is_empty() {
            return Err(side_session_error("failed"));
        }
        signal.throw_if_aborted()?;
        // Path-reading engines open the transcript, never the opaque recording.
        let path = format!("{}.transcript.txt", file.path);
        write(&path, &block, Some(0o600), Flag::CreateNew).await?;
        let text = head16(&block, budget).to_owned();
        budget -= len16(&text);
        result.push(SideAttachment {
            path,
            mime: "text/plain".to_owned(),
            size: block.len() as u64,
            kind: "text",
            partial: text.len() < block.len(),
            text: Some(text),
            ..file
        });
    }
    Ok(result)
}
