//! The Host's switch for widgets, read at every turn and call. One test: it
//! changes the environment of the whole program.
use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;

use async_trait::async_trait;
use bytes::Bytes;
use tb_engine_api::{AppPlatformTools, Engine, ToolCall, ToolCallResult};
use tb_gateway::agent_instructions::*;
use tb_gateway::app_channel::{AppToolChannel, LiveChannel};
use tb_gateway::app_tools::{AppToolsInput, create_app_platform_tools};
use tb_gateway::channel::{ArtifactBatch, WidgetPublication};
use tb_gateway::receipts::Receipts;
use tb_gateway::transport::Json;
use tb_js::hash::uuid;
use tb_js::json::stringify;
use tb_js::{AbortController, AbortSignal, Res, Value, obj};
use tb_media::workbench_image::WorkbenchImage;

mod support;
use support::run;

#[derive(Default)]
struct Channel(Cell<usize>);

#[async_trait(?Send)]
impl AppToolChannel for Channel {
    async fn send_artifact(&self, _: ArtifactBatch) -> Res<String> {
        unimplemented!()
    }
    async fn send_artifact_batch(&self, _: ArtifactBatch) -> Res<String> {
        unimplemented!()
    }
    fn live(&self) -> Option<&dyn LiveChannel> {
        Some(self)
    }
}

#[async_trait(?Send)]
impl LiveChannel for Channel {
    async fn send_widget(&self, _: WidgetPublication) -> Res<(String, Option<Value>)> {
        self.0.set(self.0.get() + 1);
        Ok(("msg_widget".into(), None))
    }
    fn workbench_context_omitted(&self) -> Option<Value> {
        None
    }
    async fn workbench_context(&self) -> Res<Option<Value>> {
        Ok(None)
    }
    async fn workbench(&self, _: &Value, _: &AbortSignal) -> Res<Value> {
        unimplemented!()
    }
    async fn workbench_image(&self, _: WorkbenchImage, _: &AbortSignal) -> Res<String> {
        unimplemented!()
    }
    async fn workbench_screenshot(&self, _: &str, _: &str, _: &AbortSignal) -> Res<Bytes> {
        unimplemented!()
    }
    fn supports_canvas_agent(&self) -> bool {
        false
    }
    async fn canvas_agent_tools(&self, _: &AbortSignal) -> Res<Json> {
        unimplemented!()
    }
    async fn canvas_agent_call(&self, _: &str, _: Value, _: Option<&str>, _: &AbortSignal) -> Res<Json> {
        unimplemented!()
    }
    fn supports_plugin_agent(&self) -> bool {
        false
    }
    async fn plugin_agent_sessions(&self, _: &AbortSignal) -> Res<Json> {
        unimplemented!()
    }
    async fn plugin_agent_tools(&self, _: Option<&str>, _: Option<&str>, _: &AbortSignal) -> Res<Json> {
        unimplemented!()
    }
    async fn plugin_agent_call(&self, _: &str, _: Value, _: Option<&str>, _: Option<&str>, _: &AbortSignal) -> Res<Json> {
        unimplemented!()
    }
}

fn set(directory: &Path, enabled: bool) {
    let policy = obj! { "format": 1, "revision": uuid(), "enabled": enabled, "receipts": Vec::<Value>::new() };
    let file = directory.join("widget-settings.json");
    std::fs::write(&file, stringify(&policy)).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
}

async fn call(tools: &AppPlatformTools, name: &str, id: &str, arguments: Value) -> ToolCallResult {
    let call = ToolCall {
        name: name.into(),
        arguments,
        call_id: id.into(),
        session_id: "old".into(),
        abort_signal: AbortController::new().signal(),
        on_activity: None,
    };
    (tools.call)(call).await.unwrap()
}

#[test]
fn switching_widgets_off_and_on_keeps_registered_tools_and_receipts() {
    let directory = std::env::temp_dir().join(format!("tb-app-settings-{}", uuid()));
    std::fs::create_dir_all(&directory).unwrap();
    // SAFETY: the only test of this program, before it starts anything.
    unsafe { std::env::set_var("TAROBOT_HOST_DIR", &directory) };
    let state_dir = directory.to_str().unwrap().to_owned();
    run(async {
        let channel = Rc::new(Channel::default());
        let make = || {
            create_app_platform_tools(AppToolsInput {
                turn_text: Some("用图表比较销售数据".into()),
                ..AppToolsInput::new(channel.clone(), Rc::new(Receipts::new(&state_dir)), state_dir.clone(), "chat", AbortController::new().signal())
            })
        };
        let session = async |tools: &AppPlatformTools, id: &str| (tools.for_session.clone().unwrap())(id.into()).await.unwrap().unwrap();
        let widget = || obj! { "title": "Example", "summary": "Total 7", "html": "<p>7</p>" };
        // No setting yet: allowed.
        let on = make();
        (on.register)("old".into()).await.unwrap();
        let published = call(&on, "app_show_widget", "published", widget()).await;
        assert!(published.text.contains(r#""delivered":true"#));

        set(&directory, false);
        for engine in [Engine::Codex, Engine::Claude, Engine::Antigravity, Engine::Kimi, Engine::Deepseek] {
            let options = AppInstructionOptions { engine: Some(engine), ..Default::default() };
            let standing = app_agent_instructions(&options);
            assert!(!["send.widget", "app_show_widget", "proactively"].iter().any(|text| standing.contains(text)));
            assert!(!app_turn_instructions("用图表比较销售数据", &options).unwrap().contains("128 KiB"));
            assert!(app_capability_instructions(AppCapability::Widgets, &options, true).contains("disabled"));
        }
        let off = make();
        assert!(!off.definitions.iter().any(|tool| tool.name == "app_show_widget"));
        assert!(!stringify(&*off.definitions).contains(r#""widgets""#));
        (off.register)("new-off".into()).await.unwrap();
        let resumed = session(&off, "old").await;
        assert_eq!(resumed.definitions, on.definitions);
        assert!(!resumed.instructions.contains("proactively"));
        assert!(resumed.turn_instructions.as_ref().unwrap().contains("disabled"));
        // Also tools that were made before the switch refuse now, but keep what they published.
        for tools in [&on, &resumed] {
            assert!(call(tools, "app_show_widget", "late", widget()).await.text.contains("widgets_disabled"));
            assert!(call(tools, "app_capability", "help", obj! { "topic": "widgets" }).await.text.contains("widgets_disabled"));
            assert_eq!(call(tools, "app_show_widget", "published", widget()).await, published);
        }
        assert_eq!(channel.0.get(), 1);

        set(&directory, true);
        let enabled = make();
        let small = session(&enabled, "new-off").await;
        assert!(small.instructions.contains("send.widget"));
        assert_eq!(small.definitions, off.definitions);
        assert!(call(&enabled, "app_show_widget", "new-on", widget()).await.text.contains(r#""delivered":true"#));
        // A damaged setting allows nothing.
        std::fs::write(directory.join("widget-settings.json"), "broken").unwrap();
        assert!(call(&enabled, "app_show_widget", "damaged", widget()).await.text.contains("widgets_disabled"));
    });
    std::fs::remove_dir_all(&directory).unwrap();
}
