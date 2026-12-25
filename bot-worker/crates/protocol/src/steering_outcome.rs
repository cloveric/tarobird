//! `src/client-protocol/steering-outcome.ts`
use tb_js::{schema, z};

pub const STEERING_OUTCOME_CAPABILITY: &str = "steering.outcome.v1";
/// Host and Gateway advertise this when explicit in-turn steering accepts open Workbench panel context.
pub const STEERING_WORKBENCH_CAPABILITY: &str = "steering.workbench.v1";

schema! {
    /// Native observation of input adoption, distinct from admission or task success.
    pub fn steering_application_schema() = z::tagged(
        "status",
        [
            z::object([("status", z::literal("applied")), ("via", z::choice(["fold", "continuation"]))]).strict(),
            z::object([("status", z::literal("absorbed"))]).strict(),
            z::object([
                ("status", z::literal("dropped")),
                ("reason", z::choice(["stopped", "turn_failed", "not_started", "engine_exit"])),
            ])
            .strict(),
        ],
    );
}
