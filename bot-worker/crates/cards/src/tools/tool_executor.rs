//! `src/tools/tool-executor.ts`
use tb_js::{Value, obj};
use tb_runtime::timeline_events::append_timeline_event_best_effort;
use tb_state::timeline_log::TimelineEventType;

use super::tool_registry::execute_registered_tool;
use super::{CoreToolContext, CoreToolResult};

/// Runs a tool and notes it in the timeline. `payload` is what the engine
/// wrote: an object, or a text with its JSON.
pub async fn execute_core_tool(name: &str, payload: &Value, context: &CoreToolContext) -> CoreToolResult {
    let result = execute_registered_tool(name, payload, context).await;
    let status = result.status();
    let metadata = obj! { "toolName": name, "status": status, "ok": result.ok };
    let event = context.timeline_event(TimelineEventType::ToolExecuted, status, result.error.as_deref(), metadata);
    append_timeline_event_best_effort(&context.state_dir, event, "tool execution timeline event").await;
    result
}
