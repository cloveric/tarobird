//! `src/client-protocol/context-usage.ts`
use tb_js::{schema, z};

/// Advertised by a Bot worker that answers `context.usage`, and by a Host that serves
/// `GET /api/conversations/:id/context-usage`. Older peers simply have no reading.
pub const CONTEXT_USAGE_CAPABILITY: &str = "conversations.context-usage.v1";

schema! {
    fn tokens() = z::number().int().nonnegative().max(2_000_000_000);
    /// What the engine itself reports for this conversation's session; no estimate is made here.
    /// `supported: false` means this engine has no source. Without the numbers there is no sample yet.
    pub fn context_usage_schema() = z::object([
        ("supported", z::boolean()),
        ("usedTokens", tokens().optional()),
        ("windowTokens", tokens().positive().optional()),
        // Where the engine compacts by itself, when it says so.
        ("autoCompactTokens", tokens().positive().optional()),
    ])
    .strict();
}
