//! `src/client-protocol/voice-presentation.ts`
use tb_js::{re, schema, z};

schema! {
    /// Gateway-authored marker for an in-flight Host audio transcription card.
    pub fn transcription_state_schema() = z::object([("version", z::literal(1)), ("active", z::boolean()), ("at", z::number().int().nonnegative().optional())]).strict();
}

pub fn is_generated_voice_filename(name: &str) -> bool {
    re!(r"^voice-\d{10,}\.(?:m4a|mp4|webm|ogg|wav)$", "i").test(name)
}
