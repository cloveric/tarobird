//! What the App tools need from the outside. The original takes a `Pick` of
//! `GatewayChannel` and of `GatewayReceipts`: a side conversation passes its
//! own uploads and keeps its receipts in memory.
use async_trait::async_trait;
use bytes::Bytes;
use tb_js::promise::LocalFuture;
use tb_js::{AbortSignal, Res, Value};

use crate::channel::{ArtifactBatch, GatewayChannel, PluginTarget, WidgetPublication};
use crate::receipts::{ReceiptResult, Receipts};
use crate::transport::Json;
use tb_media::workbench_image::WorkbenchImage;

#[async_trait(?Send)]
pub trait AppToolChannel {
    /// Publishes one file and returns the message id. The caption of the one
    /// artifact is the caption of the batch.
    async fn send_artifact(&self, input: ArtifactBatch) -> Res<String>;
    async fn send_artifact_batch(&self, input: ArtifactBatch) -> Res<String>;
    /// `None` for a side conversation, which only gets files.
    fn live(&self) -> Option<&dyn LiveChannel> {
        None
    }
}

/// What only an App conversation of the Hub offers.
#[async_trait(?Send)]
pub trait LiveChannel {
    async fn send_widget(&self, input: WidgetPublication) -> Res<(String, Option<Value>)>;
    /// Why the turn has no saved Workbench context.
    fn workbench_context_omitted(&self) -> Option<Value>;
    async fn workbench_context(&self) -> Res<Option<Value>>;
    async fn workbench(&self, request: &Value, signal: &AbortSignal) -> Res<Value>;
    /// Uploads a generated image and returns its attachment id.
    async fn workbench_image(&self, image: WorkbenchImage, signal: &AbortSignal) -> Res<String>;
    async fn workbench_screenshot(&self, request_id: &str, attachment_id: &str, signal: &AbortSignal) -> Res<Bytes>;
    fn supports_canvas_agent(&self) -> bool;
    async fn canvas_agent_tools(&self, signal: &AbortSignal) -> Res<Json>;
    async fn canvas_agent_call(&self, tool: &str, arguments: Value, project_id: Option<&str>, signal: &AbortSignal) -> Res<Json>;
    fn supports_plugin_agent(&self) -> bool;
    async fn plugin_agent_sessions(&self, signal: &AbortSignal) -> Res<Json>;
    async fn plugin_agent_tools(&self, plugin_id: Option<&str>, tab_id: Option<&str>, signal: &AbortSignal) -> Res<Json>;
    async fn plugin_agent_call(&self, tool: &str, arguments: Value, plugin_id: Option<&str>, tab_id: Option<&str>, signal: &AbortSignal) -> Res<Json>;
}

#[async_trait(?Send)]
impl AppToolChannel for GatewayChannel {
    async fn send_artifact(&self, input: ArtifactBatch) -> Res<String> {
        self.send_artifact(input).await
    }
    async fn send_artifact_batch(&self, input: ArtifactBatch) -> Res<String> {
        self.send_artifact_batch(input).await
    }
    fn live(&self) -> Option<&dyn LiveChannel> {
        Some(self)
    }
}

#[async_trait(?Send)]
impl LiveChannel for GatewayChannel {
    async fn send_widget(&self, input: WidgetPublication) -> Res<(String, Option<Value>)> {
        self.send_widget(input).await
    }
    fn workbench_context_omitted(&self) -> Option<Value> {
        self.current_turn()?.workbench_context_omitted.clone()
    }
    async fn workbench_context(&self) -> Res<Option<Value>> {
        self.workbench_context().await
    }
    async fn workbench(&self, request: &Value, signal: &AbortSignal) -> Res<Value> {
        self.workbench(request, Some(signal)).await
    }
    async fn workbench_image(&self, image: WorkbenchImage, signal: &AbortSignal) -> Res<String> {
        self.workbench_image(image.bytes, image.mime, &image.name, Some(signal)).await
    }
    async fn workbench_screenshot(&self, request_id: &str, attachment_id: &str, signal: &AbortSignal) -> Res<Bytes> {
        self.workbench_screenshot(request_id, attachment_id, Some(signal)).await
    }
    fn supports_canvas_agent(&self) -> bool {
        self.supports_canvas_agent()
    }
    async fn canvas_agent_tools(&self, signal: &AbortSignal) -> Res<Json> {
        self.canvas_agent_tools(Some(signal)).await
    }
    async fn canvas_agent_call(&self, tool: &str, arguments: Value, project_id: Option<&str>, signal: &AbortSignal) -> Res<Json> {
        self.canvas_agent_call(tool, arguments, project_id, Some(signal)).await
    }
    fn supports_plugin_agent(&self) -> bool {
        self.supports_plugin_agent()
    }
    async fn plugin_agent_sessions(&self, signal: &AbortSignal) -> Res<Json> {
        self.plugin_agent_sessions(Some(signal)).await
    }
    async fn plugin_agent_tools(&self, plugin_id: Option<&str>, tab_id: Option<&str>, signal: &AbortSignal) -> Res<Json> {
        self.plugin_agent_tools(PluginTarget { plugin_id, tab_id }, Some(signal)).await
    }
    async fn plugin_agent_call(&self, tool: &str, arguments: Value, plugin_id: Option<&str>, tab_id: Option<&str>, signal: &AbortSignal) -> Res<Json> {
        self.plugin_agent_call(tool, arguments, PluginTarget { plugin_id, tab_id }, Some(signal)).await
    }
}

/// Runs an operation at most once per key.
pub trait ReceiptRunner {
    fn run(&self, key: &str, operation: LocalFuture<'static, Res<Value>>) -> LocalFuture<'static, Res<ReceiptResult>>;
}

impl ReceiptRunner for Receipts {
    fn run(&self, key: &str, operation: LocalFuture<'static, Res<Value>>) -> LocalFuture<'static, Res<ReceiptResult>> {
        let (receipts, key) = (self.clone(), key.to_owned());
        Box::pin(async move { receipts.run(&key, operation).await })
    }
}
