//! Which attachments are transcribable, decided by content rather than by the
//! platform's message type: a recording forwarded from another app arrives as
//! an ordinary `file`.
use tb_js::path::extname;
use tb_js::string::trim;

/// Containers ffmpeg/ffprobe can read as audio for transcription.
pub const TRANSCRIBABLE_AUDIO_EXTENSIONS: [&str; 15] =
    [".aac", ".aif", ".aiff", ".amr", ".caf", ".flac", ".m4a", ".m4b", ".mka", ".mp3", ".oga", ".ogg", ".opus", ".wav", ".wma"];

/// Video containers whose audio track is transcribed the same way.
pub const TRANSCRIBABLE_VIDEO_EXTENSIONS: [&str; 10] = [".avi", ".3gp", ".3gpp", ".m4v", ".mkv", ".mov", ".mp4", ".mpeg", ".mpg", ".webm"];

fn extension_of(file_name_or_path: &str) -> String {
    extname(trim(file_name_or_path)).to_lowercase()
}

pub fn has_transcribable_audio_extension(file_name_or_path: &str) -> bool {
    TRANSCRIBABLE_AUDIO_EXTENSIONS.contains(&extension_of(file_name_or_path).as_str())
}

pub fn has_transcribable_video_extension(file_name_or_path: &str) -> bool {
    TRANSCRIBABLE_VIDEO_EXTENSIONS.contains(&extension_of(file_name_or_path).as_str())
}
