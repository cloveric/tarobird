//! `src/client-protocol/native-input.ts`
use tb_js::{schema, z};

/// Negotiated Hub/Gateway support, independently of the native CLI's flags.
pub const NATIVE_INPUT_CAPABILITY: &str = "claude.native-input.v1";
/// Hub/Gateway support for an ordinary input sent while Claude reviews a
/// finished background task: the Gateway starts a new foreground turn whose
/// prompt is admitted natively. Claude may take it into the running review, which
/// then continues as that new turn; it is never a steer of the review.
pub const NATIVE_REVIEW_INPUT_CAPABILITY: &str = "claude.native-input.review.v1";

schema! {
    pub fn native_input_capability_schema() = z::object([("sendNow", z::boolean()), ("cancel", z::boolean()), ("modelReceipt", z::boolean())]).strict();
    /// Admission, dequeueing and a model reply correlated to this input are
    /// separate observations. None of these states means the user's work is done.
    pub fn native_input_progress_schema() = z::object([
        ("state", z::choice(["queued", "dequeued", "received", "cancelled", "dropped", "unknown"])),
        ("reason", z::string().max(200).optional()),
    ])
    .strict();
    pub fn native_input_action_schema() = z::choice(["send-now", "cancel"]);
    pub fn native_input_control_result_schema() = z::object([
        ("outcome", z::choice(["accepted", "rejected", "unknown"])),
        ("result", z::choice(["delivering", "stopped", "nothing_waiting", "cancelled", "not_queued"]).optional()),
        ("reason", z::choice(["unsupported", "stale", "uncertain", "binding_changed"]).optional()),
    ])
    .strict();
}
