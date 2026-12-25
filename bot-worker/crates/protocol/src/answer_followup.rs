//! `src/client-protocol/answer-followup.ts`
use tb_js::{schema, z};
use tb_locale::locale::locale_schema;

schema! {
    /// Optional card metadata: older clients still render its ordinary text.
    pub fn answer_followup_schema() = z::object([
        ("version", z::literal(1)),
        ("startedAt", z::number().int().nonnegative()),
        ("locale", locale_schema()),
        ("phase", z::choice(["queued", "sent", "processing", "finished", "interrupted", "failed", "skipped", "blocked"])),
    ])
    .strict();
}
