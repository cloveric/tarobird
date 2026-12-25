//! `src/client-protocol/persona.ts`
use tb_js::{schema, z};

pub const PERSONA_MAX_LENGTH: usize = 16_000;

schema! {
    pub fn persona_settings_schema() = z::object([
        ("scope", z::literal("bot")),
        ("revision", z::string().regex(r"^[a-f0-9]{64}$", "")),
        ("text", z::string().max(PERSONA_MAX_LENGTH as f64)),
        ("activeTurns", z::number().int().nonnegative()),
    ])
    .strict();
    pub fn persona_patch_schema() = persona_settings_schema().pick(&["revision", "text"]);
    pub fn persona_error_schema() = z::choice(["persona_conflict", "persona_unreadable", "persona_too_large", "persona_unwritable"]);
}
