//! What the App tools of the running turn may ask the Host for.
use std::rc::Rc;

use tb_js::json::ValueExt;
use tb_js::{AbortSignal, JsError, Map, Res, Value, bail, obj};
use tb_protocol::infinite_canvas::CANVAS_AGENT_HOST_CAPABILITY;
use tb_protocol::plugin_agent::PLUGIN_AGENT_HOST_CAPABILITY;
use tb_protocol::steering_outcome::STEERING_WORKBENCH_CAPABILITY;
use tb_protocol::workbench::{WORKBENCH_CAPABILITY, WORKBENCH_MARKDOWN_CAPABILITY, workbench_context_schema, workbench_receipt_schema};
use tb_protocol::workbench_design::{
    WORKBENCH_DESIGN_OPEN_CAPABILITY, WORKBENCH_SLIDES_CAPABILITY, design_operation_capability, is_slides_request, workbench_design_error,
};

use super::{GatewayChannel, TurnScope};
use crate::transport::Json;

type Fields = Map<String, Value>;

/// Which tool a plugin call is for.
#[derive(Clone, Copy, Debug, Default)]
pub struct PluginTarget<'a> {
    pub plugin_id: Option<&'a str>,
    pub tab_id: Option<&'a str>,
}

fn present(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !text.is_empty())
}

impl GatewayChannel {
    pub async fn workbench_context(&self) -> Res<Option<Value>> {
        let transport = &self.0.transport;
        let Some(turn) = TurnScope::current().filter(|turn| turn.is_user_turn() && transport.supports(WORKBENCH_CAPABILITY)) else {
            return Ok(None);
        };
        if !transport.supports(STEERING_WORKBENCH_CAPABILITY) {
            return Ok(turn.workbench.clone());
        }
        let scope = obj! { "conversationId": turn.conversation_id.as_str(), "contextMessageId": turn.message_id.as_deref() };
        let live = async {
            let live = transport.request_live("workbench.context", scope, Some(&AbortSignal::timeout(5_000))).await?;
            if live.is_null() { Ok(None) } else { workbench_context_schema().parse(&live).map(Some) }
        };
        live.await.map_err(|error: JsError| if error.message() == "workbench_input_pending" { error } else { JsError::new("workbench_context_unavailable") })
    }

    /// `request` has passed `workbench_request_schema`.
    pub async fn workbench(&self, request: &Value, signal: Option<&AbortSignal>) -> Res<Value> {
        let transport = &self.0.transport;
        let Some(turn) = TurnScope::current().filter(|turn| turn.is_user_turn()) else { bail!("workbench_user_turn_required") };
        if turn.workbench_context_omitted.is_some() {
            bail!("workbench_context_unavailable");
        }
        if !transport.supports(WORKBENCH_CAPABILITY) {
            bail!("workbench_host_update_required");
        }
        if let Some(error) = workbench_design_error(request) {
            bail!("{error}");
        }
        let operation = request.str_prop("operation").unwrap_or("");
        if design_operation_capability(operation).is_some_and(|feature| !transport.supports(feature)) {
            bail!("workbench_design_suite_host_update_required");
        }
        if (is_slides_request(request) || operation.starts_with("design.")) && !transport.supports(WORKBENCH_SLIDES_CAPABILITY) {
            bail!("workbench_slides_host_update_required");
        }
        // The Host resolves the opener of the latest input that reached this turn.
        if operation == "design.open" && !transport.supports(WORKBENCH_DESIGN_OPEN_CAPABILITY) {
            bail!("workbench_design_open_host_update_required");
        }
        if operation.starts_with("markdown.") && !transport.supports(WORKBENCH_MARKDOWN_CAPABILITY) {
            bail!("workbench_markdown_host_update_required");
        }
        let message_id = turn.message_id.as_deref();
        let mut command = request.clone();
        command["contextMessageId"] = message_id.into();
        let params = obj! { "conversationId": turn.conversation_id.as_str(), "contextMessageId": message_id, "request": command };
        let receipt = match transport.request_live("workbench.command", params, signal).await {
            Ok(receipt) => workbench_receipt_schema().parse(&receipt),
            Err(error) => Err(error),
        };
        if receipt.is_err() && signal.is_some_and(AbortSignal::is_aborted) {
            let cancel = obj! {
                "conversationId": turn.conversation_id.as_str(), "contextMessageId": message_id, "requestId": request["requestId"].clone()
            };
            let _ = transport.request_live("workbench.cancel", cancel, Some(&AbortSignal::timeout(2_000))).await;
        }
        receipt
    }

    /// A turn whose connected canvas and plugins may be used.
    fn agent_turn(&self) -> Option<Rc<TurnScope>> {
        TurnScope::current().filter(|turn| {
            turn.is_user_turn()
                && !turn.conversation_id.is_empty()
                && turn.workbench_context_omitted.is_none()
                && !turn.message_id.as_ref().is_some_and(|id| self.0.processing_agent_bus.has(id))
        })
    }

    async fn agent_call(&self, kind: &str, method: &str, more: Fields, signal: Option<&AbortSignal>) -> Res<Json> {
        let Some(turn) = self.agent_turn() else { bail!("{kind}_agent_user_turn_required") };
        let params = obj! { "conversationId": turn.conversation_id.as_str(), "contextMessageId": turn.message_id.as_deref(), ..more };
        self.0.transport.request_live(&format!("{kind}.agent.{method}"), params, signal).await
    }

    /// The Host announces the canvas agent methods in instance.ready; an older Hub closes the socket on them.
    pub fn supports_canvas_agent(&self) -> bool {
        self.0.transport.supports(CANVAS_AGENT_HOST_CAPABILITY)
    }

    pub fn has_canvas_for_turn(&self) -> bool {
        self.supports_canvas_agent() && self.agent_turn().is_some_and(|turn| turn.canvas_connected)
    }

    pub async fn canvas_agent_tools(&self, signal: Option<&AbortSignal>) -> Res<Json> {
        self.agent_call("canvas", "tools", Fields::new(), signal).await
    }

    pub async fn canvas_agent_call(&self, name: &str, arguments: Value, project_id: Option<&str>, signal: Option<&AbortSignal>) -> Res<Json> {
        let more = obj! { "name": name, "arguments": arguments, "projectId" ?: present(project_id) };
        self.agent_call("canvas", "call", into_map(more), signal).await
    }

    pub fn supports_plugin_agent(&self) -> bool {
        self.0.transport.supports(PLUGIN_AGENT_HOST_CAPABILITY)
    }

    /// `PluginAgentTurnSummary[]`
    pub fn connected_plugins_for_turn(&self) -> Vec<Value> {
        let turn = self.agent_turn().filter(|_| self.supports_plugin_agent());
        turn.and_then(|turn| turn.connected_plugins.as_ref()?.as_array().cloned()).unwrap_or_default()
    }

    pub async fn plugin_agent_sessions(&self, signal: Option<&AbortSignal>) -> Res<Json> {
        self.agent_call("plugin", "sessions", Fields::new(), signal).await
    }

    pub async fn plugin_agent_tools(&self, target: PluginTarget<'_>, signal: Option<&AbortSignal>) -> Res<Json> {
        let more = obj! { "pluginId" ?: present(target.plugin_id), "tabId" ?: present(target.tab_id) };
        self.agent_call("plugin", "tools", into_map(more), signal).await
    }

    pub async fn plugin_agent_call(&self, tool: &str, arguments: Value, target: PluginTarget<'_>, signal: Option<&AbortSignal>) -> Res<Json> {
        let more = obj! { "tool": tool, "arguments": arguments, "pluginId" ?: present(target.plugin_id), "tabId" ?: present(target.tab_id) };
        self.agent_call("plugin", "call", into_map(more), signal).await
    }
}

fn into_map(value: Value) -> Fields {
    match value {
        Value::Object(map) => map,
        _ => Fields::new(),
    }
}
