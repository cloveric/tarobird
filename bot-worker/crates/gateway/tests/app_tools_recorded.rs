//! Tool definitions and tool calls against recorded results of the TypeScript
//! (`bot-worker/vectors/app-tools.ts`).
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{LazyLock, Once};

use async_trait::async_trait;
use bytes::Bytes;
use tb_engine_api::ToolCall;
use tb_engine_kit::Env;
use tb_gateway::agent_instructions::{AppInstructionContext, AppInstructionOptions};
use tb_gateway::app_channel::{AppToolChannel, LiveChannel};
use tb_gateway::app_delivery::{AppDeliveryReceipt, strip_already_delivered_app_artifacts};
use tb_gateway::app_tool_definitions::{registered_contract, tool_contract};
use tb_gateway::app_tool_registration::AppToolRegistration;
use tb_gateway::app_tools::{AppToolsInput, create_app_platform_tools};
use tb_gateway::channel::{ArtifactBatch, WidgetPublication, artifact_upload_error};
use tb_gateway::receipts::Receipts;
use tb_gateway::transport::Json;
use tb_js::hash::{sha256_hex, uuid};
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortController, AbortSignal, JsError, Res, Value, json, obj, re};
use tb_media::delivery_preflight::{
    CoreDeliveryPreflightInput, CoreSendToolName, InvalidSendTool, is_core_send_tool_name, normalize_core_send_tool, preflight_core_delivery_path,
    resolve_core_delivery_roots, resolve_reply_artifact_path,
};
use tb_media::workbench_image::WorkbenchImage;

mod support;
use support::run;

static RECORDED: LazyLock<Value> = LazyLock::new(|| json::parse(include_str!("../../../vectors/app-tools.json")).unwrap());

/// The recording had no settings of a Host or of transcription programs.
fn clean_environment() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let names: Vec<String> = std::env::vars().map(|(name, _)| name).filter(|name| re!("^(?:ASR_|TINGWU|TAROBOT)", "u").test(name)).collect();
        // SAFETY: every test of this program starts here, before it reads the environment.
        unsafe {
            names.iter().for_each(|name| std::env::remove_var(name));
            std::env::set_var("HOME", "/nonexistent");
        }
    });
}

/// "fail:CODE" or "refuse:CODE:STATUS:INDEX"
fn complain(text: &str) -> Res<()> {
    let Some(found) = re!(r"(fail|refuse):([^:]*)(?::(\d*))?(?::(\d*))?", "u").exec(text) else { return Ok(()) };
    if found.at(1) == "fail" {
        return Err(JsError::new(found.at(2)));
    }
    Err(artifact_upload_error(found.at(2), found.at(3).parse().ok(), found.at(4).parse().ok()))
}

struct Channel {
    setup: Value,
    log: RefCell<Vec<Value>>,
}

impl Channel {
    fn log(&self, entry: Value) {
        self.log.borrow_mut().push(entry);
    }

    fn publish(&self, method: &str, input: ArtifactBatch) -> Res<String> {
        let artifacts: Vec<Value> = input
            .artifacts
            .iter()
            .map(|artifact| {
                obj! {
                    "name": artifact.name, "mime": artifact.mime, "kind": artifact.kind.as_str(), "caption" ?: artifact.caption.as_deref(),
                    "size": artifact.bytes.len(), "sha256": sha256_hex(&artifact.bytes)
                }
            })
            .collect();
        let entry = obj! {
            "conversationId": input.conversation_id, "messageId": input.message_id, "replyTo" ?: input.reply_to, "artifacts": artifacts,
            "caption" ?: input.caption.as_deref()
        };
        self.log(json!([method, entry]));
        complain(input.caption.as_deref().unwrap_or(""))?;
        Ok(input.message_id)
    }
}

#[async_trait(?Send)]
impl AppToolChannel for Channel {
    async fn send_artifact(&self, input: ArtifactBatch) -> Res<String> {
        self.publish("artifact", input)
    }
    async fn send_artifact_batch(&self, input: ArtifactBatch) -> Res<String> {
        self.publish("batch", input)
    }
    fn live(&self) -> Option<&dyn LiveChannel> {
        self.setup.prop("live").map(|_| self as _)
    }
}

#[async_trait(?Send)]
impl LiveChannel for Channel {
    async fn send_widget(&self, input: WidgetPublication) -> Res<(String, Option<Value>)> {
        let title = input.widget.str_prop("title").unwrap().to_owned();
        self.log(json!([
            "widget",
            obj! { "conversationId": input.conversation_id, "messageId": input.message_id, "replyTo" ?: input.reply_to, "widget": input.widget }
        ]));
        complain(&title)?;
        let source = (title == "source").then(|| obj! { "messageId": input.message_id, "blockIndex": 0, "version": 1 });
        Ok((input.message_id, source))
    }
    fn workbench_context_omitted(&self) -> Option<Value> {
        self.setup.prop("omitted").cloned()
    }
    async fn workbench_context(&self) -> Res<Option<Value>> {
        match self.setup.str_prop("contextError") {
            Some(error) => Err(JsError::new(error)),
            None => Ok(self.setup.prop("context").cloned()),
        }
    }
    async fn workbench(&self, request: &Value, _signal: &AbortSignal) -> Res<Value> {
        self.log(json!(["workbench", request.clone()]));
        if let Some(error) = self.setup.str_prop("workbenchError") {
            return Err(JsError::new(error));
        }
        let payload = request.prop("payload").cloned().unwrap_or_default();
        complain(payload.str_prop("fail").unwrap_or(""))?;
        let status = payload.str_prop("status").unwrap_or("success");
        let shot = payload.prop("shot").map(|shot| obj! { "screenshot": shot });
        Ok(obj! { "requestId": request["requestId"], "status": status, "result" ?: shot })
    }
    async fn workbench_image(&self, image: WorkbenchImage, _signal: &AbortSignal) -> Res<String> {
        self.log(json!(["image", obj! { "mime": image.mime, "name": image.name, "size": image.bytes.len() }]));
        Ok("att_image".to_owned())
    }
    async fn workbench_screenshot(&self, request_id: &str, attachment_id: &str, _signal: &AbortSignal) -> Res<Bytes> {
        self.log(json!(["screenshot", request_id, attachment_id]));
        complain(attachment_id)?;
        Ok("shot".into())
    }
    fn supports_canvas_agent(&self) -> bool {
        self.setup["live"] != "old"
    }
    async fn canvas_agent_tools(&self, _signal: &AbortSignal) -> Res<Json> {
        self.log(json!(["canvas tools"]));
        Ok(json!([obj! { "name": "canvas_get_state" }]).into())
    }
    async fn canvas_agent_call(&self, tool: &str, arguments: Value, project_id: Option<&str>, _signal: &AbortSignal) -> Res<Json> {
        self.log(json!(["canvas", tool, arguments, project_id]));
        complain(project_id.unwrap_or(""))?;
        Ok(obj! { "tool": tool }.into())
    }
    fn supports_plugin_agent(&self) -> bool {
        self.setup["live"] == "plugin"
    }
    async fn plugin_agent_sessions(&self, _signal: &AbortSignal) -> Res<Json> {
        self.log(json!(["plugin sessions"]));
        Ok(json!([]).into())
    }
    async fn plugin_agent_tools(&self, plugin_id: Option<&str>, tab_id: Option<&str>, _signal: &AbortSignal) -> Res<Json> {
        self.log(json!(["plugin tools", plugin_id, tab_id]));
        if let Some(tab_id) = tab_id {
            return Err(JsError::new(tab_id));
        }
        Ok(json!([obj! { "name": "tool" }]).into())
    }
    async fn plugin_agent_call(&self, tool: &str, arguments: Value, plugin_id: Option<&str>, tab_id: Option<&str>, _signal: &AbortSignal) -> Res<Json> {
        self.log(json!(["plugin", tool, arguments, plugin_id, tab_id]));
        complain(tool)?;
        Ok(obj! { "ok": tool }.into())
    }
}

#[test]
fn every_registered_tool_set_is_byte_identical() {
    let tools = RECORDED.arr_prop("tools").unwrap();
    let contracts = RECORDED.arr_prop("contracts").unwrap();
    assert_eq!(contracts.len(), 25);
    for recorded in contracts {
        let (version, minimal) = (recorded["version"].as_u64().unwrap() as u8, recorded["minimal"] == true);
        let contract = tool_contract(version, minimal).unwrap();
        let expected: Vec<&str> = recorded.arr_prop("tools").unwrap().iter().map(|index| tools[index.as_u64().unwrap() as usize].as_str().unwrap()).collect();
        let actual: Vec<String> = contract.definitions.iter().map(stringify).collect();
        assert_eq!(actual, expected, "v{version} minimal={minimal}");
        assert_eq!(contract.digest, recorded["digest"], "v{version} minimal={minimal}");
        let found = registered_contract(&contract.digest).unwrap();
        assert_eq!((found.version, found.minimal), (version, minimal));
    }
    assert!(registered_contract("").is_none());
    assert!(tool_contract(8, true).is_none());
}

fn options(value: Option<&Value>) -> AppInstructionOptions {
    let Some(value) = value else { return AppInstructionOptions::default() };
    AppInstructionOptions {
        engine: value.str_prop("engine").map(|name| serde_json::from_value(name.into()).unwrap()),
        claude_chrome: value["claudeChrome"] == true,
        widgets_enabled: value.bool_prop("widgetsEnabled"),
        context: AppInstructionContext::Chat,
        ..Default::default()
    }
}

fn write(directory: &Path, name: &str, bytes: &[u8]) {
    let path = directory.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// One recorded case in its own directory, `$D` in the recording.
async fn replay(case: &Value, directory: PathBuf) {
    let root = directory.to_str().unwrap().to_owned();
    for (name, content) in RECORDED.obj_prop("files").unwrap() {
        // Buffer.from(content, "latin1") keeps the low byte of each UTF-16 unit.
        let bytes: Vec<u8> = content.as_str().unwrap().encode_utf16().map(|unit| unit as u8).collect();
        write(&directory, name, &bytes);
    }
    for (name, size) in RECORDED.obj_prop("sparse").unwrap() {
        std::fs::File::create(directory.join(name)).unwrap().set_len(size.as_u64().unwrap()).unwrap();
    }
    let setup = &case["setup"];
    let state_dir = format!("{root}/state");
    if let Some(config) = setup.prop("config") {
        write(&directory, "state/config.json", stringify(config).as_bytes());
    }
    if let Some(text) = setup.str_prop("botEnv") {
        write(&directory, "state/bot.env", text.as_bytes());
    }
    if let Some(digest) = setup.str_prop("session") {
        AppToolRegistration::new(&state_dir, "session").write(digest).await.unwrap();
    }
    let given = |name: &str| setup.str_prop(name).map(str::to_owned);
    let channel = Rc::new(Channel { setup: setup.clone(), log: RefCell::default() });
    let delivered: Rc<RefCell<Vec<Value>>> = Rc::default();
    let (seen, controller, stopped) = (delivered.clone(), AbortController::new(), AbortController::new());
    stopped.abort();
    let mut tools = create_app_platform_tools(AppToolsInput {
        reply_to: given("replyTo"),
        request_output_dir: (setup["output"] != false).then(|| format!("{root}/out")),
        workspace_override: Some(format!("{root}/workspace")),
        options: options(setup.prop("options")),
        turn_instructions: given("turnInstructions"),
        turn_text: given("turnText"),
        execution_instructions: given("executionInstructions"),
        suppress_delivery: setup["suppressDelivery"] == true,
        ephemeral: setup["ephemeral"] == true,
        on_delivered: Some(Rc::new(move |file: AppDeliveryReceipt| {
            seen.borrow_mut().push(obj! { "path": file.path, "messageId": file.message_id, "sha256": file.sha256 });
        })),
        ..AppToolsInput::new(channel.clone(), Rc::new(Receipts::new(&state_dir)), state_dir.clone(), "conv", controller.signal())
    });
    let mut actual = obj! { "newest": sha256_hex(stringify(&*tools.definitions)), "registered": (tools.is_registered)("session".into()).await.unwrap() };
    if let Some(own) = (tools.for_session.clone().unwrap())("session".into()).await.unwrap() {
        tools = own;
    }
    (tools.register)("fresh".into()).await.unwrap();
    if setup["ended"] == true {
        controller.abort();
    }
    let mut results = Vec::new();
    for (index, call) in case.arr_prop("calls").unwrap().iter().enumerate() {
        for (name, content) in call.obj_prop("change").into_iter().flatten() {
            write(&directory, name, content.as_str().unwrap().as_bytes());
        }
        let arguments = json::parse(&stringify(call.prop("arguments").unwrap_or(&Value::Null)).replace("$D", &root)).unwrap();
        let activity = Rc::new(RefCell::new(0));
        let counted = activity.clone();
        let result = (tools.call)(ToolCall {
            name: call.str_prop("name").unwrap().into(),
            arguments,
            call_id: call.str_prop("id").map_or_else(|| format!("call{index}"), str::to_owned),
            session_id: call.str_prop("session").unwrap_or("s").into(),
            abort_signal: if call["aborted"] == true { stopped.signal() } else { AbortController::new().signal() },
            on_activity: Some(Rc::new(move || *counted.borrow_mut() += 1)),
        })
        .await;
        results.push(match result {
            Ok(result) => obj! { "text": result.text, "isError": result.is_error, "activity": *activity.borrow() },
            Err(error) => obj! { "thrown": error.message() },
        });
    }
    let short = |text: &str| if tb_js::string::len16(text) > 1200 { sha256_hex(text) } else { text.to_owned() };
    actual["definitions"] = sha256_hex(stringify(&*tools.definitions)).into();
    actual["instructions"] = short(&tools.instructions).into();
    if let Some(text) = &tools.turn_instructions {
        actual["turnInstructions"] = short(text).into();
    }
    if let Some(text) = &tools.execution_instructions {
        actual["executionInstructions"] = text.as_str().into();
    }
    actual["fresh"] = AppToolRegistration::new(&state_dir, "fresh").read().await.unwrap().into();
    actual["results"] = results.into();
    actual["log"] = channel.log.take().into();
    actual["delivered"] = delivered.take().into();
    let timeline = std::fs::read_to_string(directory.join("state/timeline.log.jsonl")).unwrap_or_default();
    let event = |line: &str| {
        let mut event = json::parse(line).unwrap().as_object().unwrap().clone();
        assert!(event.shift_remove("timestamp").is_some());
        Value::from(event)
    };
    actual["events"] = timeline.lines().map(event).collect::<Vec<_>>().into();
    let names: BTreeSet<String> = std::fs::read_dir(&state_dir).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    actual["stateFiles"] = names.into_iter().collect::<Vec<_>>().into();
    std::fs::remove_dir_all(&directory).unwrap();
    let text = re!("workbench-[0-9a-f-]{36}", "u").replace_all(&stringify(&actual).replace(&root, "$D"), "workbench-UUID");
    let actual = json::parse(&text).unwrap();
    // Piece by piece: a difference shows where it is.
    let label = stringify(setup);
    for (index, call) in case.arr_prop("calls").unwrap().iter().enumerate() {
        let what: String = stringify(call).chars().take(400).collect();
        assert_eq!(stringify(&actual["results"][index]), stringify(&case["results"][index]), "{label}\n{what}");
    }
    for (index, (one, other)) in actual.arr_prop("log").unwrap().iter().zip(case.arr_prop("log").unwrap()).enumerate() {
        assert_eq!(stringify(one), stringify(other), "{label}: log {index}");
    }
    for (name, value) in actual.as_object().unwrap() {
        assert_eq!(stringify(value), stringify(&case[name.as_str()]), "{label}: {name}");
    }
    let compared = actual.as_object().unwrap().len() + 2;
    assert_eq!(compared, case.as_object().unwrap().len(), "{label}: {:?}", case.as_object().unwrap().keys());
}

#[test]
fn recorded_calls_have_the_recorded_results_and_effects() {
    clean_environment();
    run(async {
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("tb-app-tools-{}", uuid()));
        let cases = RECORDED.arr_prop("cases").unwrap();
        for (index, case) in cases.iter().enumerate() {
            replay(case, base.join(format!("case{index}"))).await;
        }
        assert!(cases.len() >= 80);
        std::fs::remove_dir_all(&base).unwrap();
    });
}

#[test]
fn delivered_files_leave_the_reply_text() {
    clean_environment();
    run(async {
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("tb-app-strip-{}", uuid()));
        for name in ["a.txt", "b.txt", "sub/c d.png"] {
            write(&base, name, name.as_bytes());
        }
        let root = base.to_str().unwrap();
        let real = |value: &Value| value.as_str().unwrap().replace("$D", root);
        let receipts: Vec<AppDeliveryReceipt> = RECORDED
            .arr_prop("receipts")
            .unwrap()
            .iter()
            .map(|receipt| AppDeliveryReceipt { path: real(&receipt["path"]), message_id: real(&receipt["messageId"]), sha256: real(&receipt["sha256"]) })
            .collect();
        for case in RECORDED.arr_prop("strip").unwrap() {
            let queued: Vec<String> = case.arr_prop("queued").unwrap().iter().map(real).collect();
            let result = strip_already_delivered_app_artifacts(&real(&case["reply"]), &receipts, &queued).await;
            assert_eq!(result.replace(root, "$D"), case["result"], "{case}");
        }
        std::fs::remove_dir_all(&base).unwrap();
    });
}

#[test]
fn send_directives_are_read_as_recorded() {
    for case in RECORDED.arr_prop("sendTools").unwrap() {
        let name = CoreSendToolName::from_name(case.str_prop("name").unwrap()).unwrap();
        let result = match normalize_core_send_tool(name, &case["payload"]) {
            Ok(request) => {
                let artifact = |one: &tb_media::delivery_preflight::CoreSendArtifact| {
                    obj! { "path": one.path, "kind": one.kind.as_str(), "caption" ?: one.caption.as_deref() }
                };
                obj! { "ok": true, "artifacts": request.artifacts.iter().map(artifact).collect::<Vec<_>>(), "message": request.message }
            }
            Err(InvalidSendTool::RequiresPath) => obj! { "ok": false, "reason": "requires_path" },
            Err(InvalidSendTool::StringArray(field)) => obj! { "ok": false, "reason": "string_array", "field": field },
            Err(InvalidSendTool::FileEntries) => obj! { "ok": false, "reason": "file_entries", "field": "files" },
            Err(InvalidSendTool::ImageEntries) => obj! { "ok": false, "reason": "image_entries", "field": "images" },
        };
        assert_eq!(result, case["result"], "{} {}", case["name"], case["payload"]);
    }
    for pair in RECORDED.arr_prop("sendNames").unwrap() {
        assert_eq!(is_core_send_tool_name(pair[0].as_str().unwrap()), pair[1], "{pair}");
    }
}

#[cfg(unix)]
#[test]
fn paths_are_checked_as_recorded() {
    clean_environment();
    run(async {
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("tb-app-paths-{}", uuid()));
        let root = base.to_str().unwrap().to_owned();
        for name in RECORDED.arr_prop("tree").unwrap() {
            write(&base, name.as_str().unwrap(), name.as_str().unwrap().as_bytes());
        }
        for (name, to) in RECORDED.obj_prop("links").unwrap() {
            std::os::unix::fs::symlink(base.join(to.as_str().unwrap()), base.join(name)).unwrap();
        }
        let shown = |value: Value| json::parse(&re!("inode:\\d+:\\d+", "u").replace_all(&stringify(&value).replace(&root, "$D"), "inode")).unwrap();
        for case in RECORDED.arr_prop("preflight").unwrap() {
            let input = json::parse(&stringify(&case["input"]).replace("$D", &root)).unwrap();
            let one = |name: &str| input.str_prop(name).map(str::to_owned);
            let many = |name: &str| input.arr_prop(name).into_iter().flatten().map(|path| path.as_str().unwrap().to_owned()).collect();
            let input = CoreDeliveryPreflightInput {
                state_dir: one("stateDir"),
                request_output_dir: one("requestOutputDir"),
                workspace_override: one("workspaceOverride"),
                group_workspaces: many("groupWorkspaces"),
                explicit_allowed_roots: many("explicitAllowedRoots"),
            };
            let roots = resolve_core_delivery_roots(&input, &Env::current()).await;
            let actual = obj! {
                "allowedRoots": roots.allowed_roots, "workspaceRoot" ?: roots.workspace_root.as_deref(), "allowAnyAbsolutePath": roots.allow_any_absolute_path
            };
            assert_eq!(shown(actual), case["roots"], "{}", case["input"]);
            for (path, expected) in RECORDED.arr_prop("paths").unwrap().iter().zip(case.arr_prop("results").unwrap()) {
                let actual = match preflight_core_delivery_path(&path.as_str().unwrap().replace("$D", &root), &roots).await {
                    Ok(file) => obj! {
                        "ok": true, "realPath": file.real_path, "fileIdentity": file.file_identity, "fileBytes": file.file_bytes,
                        "workspaceRoot" ?: file.workspace_root
                    },
                    Err(file) => obj! {
                        "ok": false, "reason": file.reason.as_str(), "realPath" ?: file.real_path, "detail" ?: file.detail,
                        "fileBytes" ?: file.file_bytes, "workspaceRoot" ?: file.workspace_root
                    },
                };
                assert_eq!(shown(actual), *expected, "{} {path}", case["input"]);
            }
        }
        for pair in RECORDED.arr_prop("replyPaths").unwrap() {
            let path = resolve_reply_artifact_path(&pair[0].as_str().unwrap().replace("$D", &root)).await;
            assert_eq!(path.replace(&root, "$D"), pair[1], "{pair}");
        }
        std::fs::remove_dir_all(&base).unwrap();
    });
}
