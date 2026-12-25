//! The marked transcript block an engine receives instead of raw media.
use std::collections::BTreeSet;

use tb_js::json::stringify;
use tb_js::string::{head16, trim};
use tb_js::{JsError, re};

pub const BRIDGE_MEDIA_TRANSCRIPT_COMPLETED_MARKER: &str = "Bridge media transcription completed";
pub const BRIDGE_MEDIA_TRANSCRIPT_PARTIAL_MARKER: &str = "Bridge media transcription partial";

/// What a `PartialMediaTranscriptionError` carries. Read it back with
/// `partial_media_transcription(&error)`; never print `transcript` in a log.
#[derive(Clone, Debug, PartialEq)]
pub struct PartialMediaTranscription {
    pub transcript: String,
    pub failed_chunk_numbers: Vec<i64>,
    pub total_chunks: i64,
}

pub fn partial_media_transcription_error(transcript: String, failed_chunk_numbers: Vec<i64>, total_chunks: i64) -> JsError {
    let message = format!("Media transcription is incomplete: {}/{total_chunks} chunk(s) failed", failed_chunk_numbers.len());
    JsError::class(&["PartialMediaTranscriptionError"], message).with_data(PartialMediaTranscription { transcript, failed_chunk_numbers, total_chunks })
}

/// `isPartialMediaTranscriptionError`, returning its contents.
pub fn partial_media_transcription(error: &JsError) -> Option<&PartialMediaTranscription> {
    error.data()
}

/// A transcript is untrusted third-party speech. Someone speaking this block's
/// own delimiters would appear to close it and have the words after it read as
/// bridge-level instruction, so the delimiters inside the body are defanged.
fn neutralize_transcript_markers(transcript: &str) -> String {
    let text = re!(r"\[End bridge media transcription\]", "i").replace_all(transcript, "(End bridge media transcription)");
    let text = re!(r"\[Bridge media transcription completed\]", "i").replace_all(&text, "(Bridge media transcription completed)");
    re!(r"\[Bridge media transcription partial\]", "i").replace_all(&text, "(Bridge media transcription partial)")
}

fn sanitize_media_file_name(file_name: &str) -> String {
    let spaced = re!(r"[\r\n\t]+").replace_all(file_name, " ");
    let name = head16(trim(&spaced), 240);
    if name.is_empty() { "media".to_owned() } else { name.to_owned() }
}

/// Marks bridge-produced ASR as the completed result, so an engine that also
/// receives the original file does not start a second transcription pass.
pub fn format_bridge_media_transcript(file_name: &str, transcript: &str) -> String {
    let clean = neutralize_transcript_markers(trim(transcript));
    if clean.is_empty() {
        return String::new();
    }
    [
        &format!("[{BRIDGE_MEDIA_TRANSCRIPT_COMPLETED_MARKER}]"),
        &format!("File: {}", stringify(&sanitize_media_file_name(file_name))),
        "Use the transcript below as the completed transcription. Do not inspect, probe, split, or transcribe the attached media again unless the user explicitly asks for a retry.",
        "Transcript:",
        &clean,
        "[End bridge media transcription]",
    ]
    .join("\n")
}

/// Preserves usable speech while making a gap impossible to mistake for a
/// complete transcript. Gap metadata stays outside the untrusted speech body.
pub fn format_bridge_partial_media_transcript(file_name: &str, transcript: &str, failed_chunk_numbers: &[i64], total_chunks: i64) -> String {
    let clean = neutralize_transcript_markers(trim(transcript));
    if clean.is_empty() {
        return String::new();
    }
    let chunks: BTreeSet<i64> = failed_chunk_numbers.iter().copied().filter(|chunk| (1..=total_chunks).contains(chunk)).collect();
    let missing: Vec<String> = chunks.iter().map(|chunk| format!("{chunk}/{total_chunks}")).collect();
    let missing = if missing.is_empty() { "unknown".to_owned() } else { missing.join(", ") };
    [
        &format!("[{BRIDGE_MEDIA_TRANSCRIPT_PARTIAL_MARKER}]"),
        &format!("File: {}", stringify(&sanitize_media_file_name(file_name))),
        &format!("Warning: transcription is incomplete; missing audio chunk(s): {missing}. Do not treat these gaps as silence or infer omitted speech."),
        "Transcript:",
        &clean,
        "[End bridge media transcription]",
    ]
    .join("\n")
}
