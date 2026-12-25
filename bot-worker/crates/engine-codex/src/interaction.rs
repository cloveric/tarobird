//! What the three native request forms (questions, permissions, MCP forms) have
//! in common once they are normalised.
use std::rc::Rc;

use tb_engine_api::ApprovalDecision;
use tb_js::Value;

/// A native question for the user. `response` turns the decision of the App
/// into the JSON-RPC result Codex waits for.
#[derive(Clone)]
pub struct NativeQuestion {
    pub thread_id: String,
    pub turn_id: Option<String>,
    pub item_id: Option<String>,
    pub is_blocking: Option<bool>,
    pub tool_input: Value,
    pub response: Rc<dyn Fn(&ApprovalDecision) -> Value>,
}
