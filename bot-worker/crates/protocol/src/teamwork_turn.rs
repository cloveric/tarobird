//! `src/client-protocol/teamwork-turn.ts`
use tb_js::{schema, z};

schema! {
    /// Only the Hub workflow runner can select this question policy. The App runner
    /// uses a separate settlement-only context.
    fn id() = z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "");
    pub fn teamwork_turn_schema() = z::object([("runId", id()), ("nodeId", id()), ("goal", z::string().max(1000)), ("policy", z::literal("auto_resolve"))]).strict();
}
