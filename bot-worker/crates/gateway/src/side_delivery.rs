//! `src/gateway/side-delivery.ts`
use std::cell::Cell;
use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::{CoreChannel, MediaKind, SharedMap};
use tb_engine_api::{AppPlatformTools, ToolCallResult};
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::promise::LocalFuture;
use tb_js::{AbortSignal, Promise, Res, Value, json, obj};
use tb_protocol::side::side_delivery_schema;

use crate::app_channel::{AppToolChannel, ReceiptRunner};
use crate::channel::{ARTIFACT_UPLOAD_ERROR, ArtifactBatch, GatewayArtifact, GatewayChannel, artifact_upload_error};
use crate::receipts::ReceiptResult;
use crate::side_sessions::PublishDelivery;

pub const SIDE_DELIVERY_BYTES: usize = 256 * 1024 * 1024;
pub const SIDE_DELIVERY_FILES: usize = 50;
const MAX_RECEIPTS: usize = 100;
const TOOLS: [&str; 3] = ["app_send_file", "app_send_batch", "app_capability"];
const INSTRUCTIONS: &str = "App files in this temporary side conversation: use app_send_file or app_send_batch to show generated images and files directly in this side panel. No additional approval is needed for delivery here. These tools return a receipt after the side output is attached, not a main-chat message. Do not ask the user to repeat the request in the main conversation. Only claim delivery after delivered:true; never repeat it with text markers. Existing path and file safety checks still apply. app_show_widget, schedules, questions and parent controls are not provided by this side receiver.";

/// What a side conversation needs of the App connection.
#[async_trait(?Send)]
pub trait SideChannel {
    /// Returns the attachment id.
    async fn upload_side_artifact(
        &self,
        conversation_id: &str,
        artifact: &GatewayArtifact,
        signal: &AbortSignal,
        on_activity: Option<&dyn Fn()>,
    ) -> Res<String>;
    async fn conversation_workspace(&self, conversation_id: &str) -> Res<Option<String>>;
}

#[async_trait(?Send)]
impl SideChannel for GatewayChannel {
    async fn upload_side_artifact(
        &self,
        conversation_id: &str,
        artifact: &GatewayArtifact,
        signal: &AbortSignal,
        on_activity: Option<&dyn Fn()>,
    ) -> Res<String> {
        self.upload_side_artifact(conversation_id, artifact, signal, on_activity).await
    }
    async fn conversation_workspace(&self, conversation_id: &str) -> Res<Option<String>> {
        CoreChannel::conversation_workspace(self, conversation_id).await
    }
}

/// The part of `create_app_platform_tools`'s input a side conversation has.
pub struct SideToolsInput {
    pub channel: Rc<dyn AppToolChannel>,
    pub receipts: Rc<dyn ReceiptRunner>,
    pub state_dir: String,
    pub conversation_id: String,
    pub signal: AbortSignal,
    pub workspace_override: Option<String>,
}

/// `createAppPlatformTools` with `ephemeral: true` and widgets switched off.
pub type CreateSideTools = Rc<dyn Fn(SideToolsInput) -> AppPlatformTools>;

/// What one side handle has already published.
#[derive(Debug, Default)]
pub struct SideDeliveryBudget {
    pub bytes: Cell<usize>,
    pub files: Cell<usize>,
}

impl SideDeliveryBudget {
    fn add(&self, bytes: usize, files: usize) {
        self.bytes.set(self.bytes.get() + bytes);
        self.files.set(self.files.get() + files);
    }
}

pub struct SideDeliveryInput {
    pub channel: Rc<dyn SideChannel>,
    pub state_dir: String,
    pub conversation_id: String,
    pub workspace_override: Option<String>,
    pub signal: AbortSignal,
    pub budget: Rc<SideDeliveryBudget>,
    pub publish: PublishDelivery,
}

/// Uploads files and attaches them to the side exchange.
struct Sender {
    channel: Rc<dyn SideChannel>,
    conversation_id: String,
    signal: AbortSignal,
    budget: Rc<SideDeliveryBudget>,
    publish: PublishDelivery,
}

impl Sender {
    async fn send(&self, batch: ArtifactBatch, caption: Option<String>) -> Res<String> {
        let ArtifactBatch { message_id, artifacts, signal, on_activity, .. } = batch;
        signal.throw_if_aborted()?;
        self.signal.throw_if_aborted()?;
        let bytes = artifacts.iter().map(|artifact| artifact.bytes.len()).sum();
        let budget = &self.budget;
        if budget.bytes.get() + bytes > SIDE_DELIVERY_BYTES || budget.files.get() + artifacts.len() > SIDE_DELIVERY_FILES {
            return Err(artifact_upload_error("too-large", None, None));
        }
        // Reserve before the first upload, including parallel calls.
        budget.add(bytes, artifacts.len());
        let attached = async {
            let mut attachments = Vec::new();
            for artifact in &artifacts {
                let id = self.channel.upload_side_artifact(&self.conversation_id, artifact, &signal, on_activity.as_deref()).await?;
                signal.throw_if_aborted()?;
                self.signal.throw_if_aborted()?;
                let caption = artifact.caption.as_deref().filter(|caption| !caption.is_empty());
                attachments.push(if artifact.kind == MediaKind::Image {
                    obj! { "type": "image", "attachmentId": id, "title": artifact.name, "caption" ?: caption }
                } else {
                    obj! {
                        "type": "file", "attachmentId": id, "name": artifact.name, "size": artifact.bytes.len(), "mime": artifact.mime,
                        "caption" ?: caption,
                    }
                });
            }
            let caption = caption.filter(|caption| !caption.is_empty());
            (self.publish)(side_delivery_schema().parse(&obj! { "id": message_id, "caption" ?: caption, "attachments": attachments })?)
        };
        if let Err(error) = attached.await {
            budget.bytes.set(budget.bytes.get() - bytes);
            budget.files.set(budget.files.get() - artifacts.len());
            return Err(if error.is(ARTIFACT_UPLOAD_ERROR) { error } else { artifact_upload_error("upload_failed", None, None) });
        }
        Ok(message_id)
    }
}

#[async_trait(?Send)]
impl AppToolChannel for Sender {
    async fn send_artifact(&self, input: ArtifactBatch) -> Res<String> {
        self.send(input, None).await
    }
    async fn send_artifact_batch(&self, mut input: ArtifactBatch) -> Res<String> {
        let caption = input.caption.take();
        self.send(input, caption).await
    }
}

/// Receipts live only in this turn.
#[derive(Default)]
struct TurnReceipts(SharedMap<Promise<ReceiptResult>>);

impl ReceiptRunner for TurnReceipts {
    fn run(&self, key: &str, operation: LocalFuture<'static, Res<Value>>) -> LocalFuture<'static, Res<ReceiptResult>> {
        if let Some(running) = self.0.get(key) {
            return Box::pin(running);
        }
        if self.0.len() >= MAX_RECEIPTS {
            return Box::pin(async { Ok(ReceiptResult::Failed) });
        }
        let result = Promise::start(async move {
            // Not before the receipt is known.
            tb_js::next_turn().await;
            Ok(operation.await.map_or(ReceiptResult::Failed, |value| ReceiptResult::Done(Some(value))))
        });
        self.0.set(key, result.clone());
        Box::pin(result)
    }
}

fn refuse(error: &str) -> Res<ToolCallResult> {
    Ok(ToolCallResult { text: stringify(&json!({ "error": error })), is_error: true })
}

/// Reuse main-chat preflight, content deduplication and byte checks, but bind
/// publication to the active side exchange.
pub fn create_side_delivery_tools(input: SideDeliveryInput, create_tools: &CreateSideTools) -> AppPlatformTools {
    let SideDeliveryInput { channel, state_dir, conversation_id, workspace_override, signal, budget, publish } = input;
    let sender = Sender { channel, conversation_id: conversation_id.clone(), signal: signal.clone(), budget, publish };
    let base = create_tools(SideToolsInput {
        channel: Rc::new(sender),
        receipts: Rc::new(TurnReceipts::default()),
        state_dir,
        conversation_id,
        signal: signal.clone(),
        workspace_override,
    });
    let definitions = base.definitions.iter().filter(|tool| TOOLS.contains(&tool.name.as_str())).cloned().collect();
    AppPlatformTools {
        background_artifact_signal: None,
        codex_background_artifacts: None,
        definitions: Rc::new(definitions),
        instructions: INSTRUCTIONS.to_owned(),
        turn_instructions: None,
        execution_instructions: None,
        is_registered: Rc::new(|_| Box::pin(async { Ok(true) })),
        for_session: None,
        register: Rc::new(|_| Box::pin(async { Ok(()) })),
        call: Rc::new(move |call| {
            let (signal, deliver) = (signal.clone(), base.call.clone());
            Box::pin(async move {
                if signal.is_aborted() || call.abort_signal.is_aborted() {
                    return refuse("turn_ended");
                }
                if call.name == "app_capability" {
                    return Ok(ToolCallResult { text: INSTRUCTIONS.to_owned(), is_error: false });
                }
                if !TOOLS.contains(&call.name.as_str()) {
                    return refuse("side_tool_unavailable");
                }
                let result = deliver(call).await?;
                // Preserve the common receipt key for compatibility, but make the
                // target explicit: this id is an ephemeral side output, never a Hub
                // message. Anything else is an error text to keep.
                Ok(match parse(&result.text) {
                    Ok(Value::Object(mut receipt)) if receipt.get("delivered").is_some_and(ValueExt::truthy) => {
                        receipt.insert("destination".to_owned(), "side".into());
                        receipt.insert("temporary".to_owned(), true.into());
                        ToolCallResult { text: stringify(&receipt), ..result }
                    }
                    _ => result,
                })
            })
        }),
    }
}
