//! Every command the original's tests run (`vectors/pi-commands.json`), with
//! the same questions, native calls and reply, in the same order.
use std::cell::RefCell;
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::errors::pi_native_rejected;
use tb_engine_api::{Locale, PiLiveSession};
use tb_engine_pi::pi_native_commands::*;
use tb_engine_pi::pi_native_types::*;
use tb_engine_pi::pi_rpc_client::Unsubscribe;
use tb_engine_pi::pi_rpc_protocol::PiModelRef;
use tb_js::json::ValueExt;
use tb_js::{AbortController, JsError, Res, Value, json};

use crate::calls::{round, sparse, vectors};
use crate::common::{TempDir, run};

fn text(value: &Value, key: &str) -> String {
    value.str_prop(key).unwrap_or_default().to_owned()
}

fn maybe(value: &Value, key: &str) -> Option<String> {
    value.str_prop(key).map(str::to_owned)
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().map(|item| item.as_str().unwrap().to_owned()).collect()
}

fn number(value: &Value, key: &str) -> f64 {
    value.f64_prop(key).unwrap_or_default()
}

fn flag(value: &Value, key: &str) -> bool {
    value.bool_prop(key) == Some(true)
}

fn state(value: &Value) -> PiNativeState {
    let model = value.get("model").map(|model| PiNativeModel {
        provider: text(model, "provider"),
        model_id: text(model, "modelId"),
        name: text(model, "name"),
        reasoning: flag(model, "reasoning"),
        input: texts(&model["input"]),
        context_window: number(model, "contextWindow"),
    });
    PiNativeState {
        session_id: text(value, "sessionId"),
        session_name: maybe(value, "sessionName"),
        model,
        model_source: PiModelSource::from_name(&text(value, "modelSource")).unwrap(),
        thinking_level: text(value, "thinkingLevel"),
        available_thinking_levels: texts(&value["availableThinkingLevels"]),
        is_streaming: flag(value, "isStreaming"),
        is_compacting: flag(value, "isCompacting"),
        steering_mode: text(value, "steeringMode"),
        follow_up_mode: text(value, "followUpMode"),
        auto_compaction_enabled: flag(value, "autoCompactionEnabled"),
        pending: PiQueue { steering: texts(&value["pending"]["steering"]), follow_up: texts(&value["pending"]["followUp"]) },
        bridge: if value["bridge"] == "connected" { "connected" } else { "unavailable" },
        ui: PiUiState::default(),
    }
}

fn error(value: &Value) -> JsError {
    let (name, message, operation) = (text(value, "name"), text(value, "message"), text(value, "operation"));
    match name.as_str() {
        PI_NATIVE_BUSY => pi_native_busy(&operation),
        PI_NATIVE_BRIDGE_UNAVAILABLE => pi_native_bridge_unavailable(&operation),
        PI_NATIVE_UNCERTAIN => pi_native_uncertain(&operation, None),
        PI_NATIVE_REJECTED => {
            let reason = match text(value, "reason").as_str() {
                "model-unavailable" => "model-unavailable",
                "thinking-unsupported" => "thinking-unsupported",
                "not-found" => "not-found",
                _ => "invalid",
            };
            pi_native_rejected(message, reason, value.get("allowed").map(texts))
        }
        // Something else than an error was thrown: nothing to say about it.
        "Error" | "" => JsError::new(message),
        other => panic!("{other} is not rebuilt here"),
    }
}

/// Answers each call as recorded; a call other than the recorded next one is a difference.
struct Recorded {
    log: Vec<Value>,
    at: RefCell<usize>,
    differences: RefCell<Vec<String>>,
}

impl Recorded {
    fn next(&self, name: &str, args: Value) -> Res<Value> {
        let index = self.at.replace_with(|at| *at + 1);
        let expected = self.log.get(index);
        let args: Vec<Value> = args.as_array().unwrap().iter().map(|arg| round(&sparse(arg.clone()))).collect();
        let same = expected.is_some_and(|expected| {
            // `undefined` arguments are recorded as null, or not at all.
            let recorded: Vec<Value> = expected["args"].as_array().unwrap().iter().map(|arg| sparse(arg.clone())).collect();
            expected["name"] == name
                && (0..args.len().max(recorded.len())).all(|at| args.get(at).unwrap_or(&Value::Null) == recorded.get(at).unwrap_or(&Value::Null))
        });
        let Some(expected) = expected.filter(|_| same) else {
            self.differences.borrow_mut().push(format!(
                "call {index}\n  ours     {name}({})\n  original {}",
                Value::Array(args),
                expected.map_or("nothing".into(), Value::to_string)
            ));
            return Err(JsError::new("not the recorded call"));
        };
        match expected.get("error") {
            Some(failure) => Err(error(failure)),
            None => Ok(expected["result"].clone()),
        }
    }
}

struct Controls(Rc<Recorded>);

fn replaced(value: &Value) -> PiReplacedSession {
    PiReplacedSession { session_id: text(value, "sessionId"), text: text(value, "text"), cancelled: flag(value, "cancelled") }
}

fn trust(value: &Value) -> PiNativeProjectTrust {
    PiNativeProjectTrust { has_project_files: flag(value, "hasProjectFiles"), decision: maybe(value, "decision"), loaded: value.bool_prop("loaded") }
}

fn scope(value: &Value) -> PiNativeModelScope {
    let models = value["scope"].as_array().unwrap().iter().map(|model| PiModelRef::new(text(model, "provider"), text(model, "modelId"))).collect();
    PiNativeModelScope { scope: models, native_patterns: texts(&value["nativePatterns"]) }
}

#[async_trait(?Send)]
impl PiNativeControls for Controls {
    fn get_live_session(&self, _: &str) -> Option<Rc<dyn PiLiveSession>> {
        None
    }
    async fn get_state(&self, id: &str) -> Res<PiNativeState> {
        self.0.next("getState", json!([id])).map(|value| state(&value))
    }
    async fn list_models(&self, id: &str) -> Res<Vec<Value>> {
        self.0.next("listModels", json!([id])).map(|value| value.as_array().unwrap().clone())
    }
    async fn list_commands(&self, id: &str) -> Res<Vec<PiNativeCommand>> {
        let command = |value: &Value| PiNativeCommand {
            name: text(value, "name"),
            description: maybe(value, "description"),
            source: text(value, "source"),
            scope: maybe(value, "scope"),
        };
        self.0.next("listCommands", json!([id])).map(|value| value.as_array().unwrap().iter().map(command).collect())
    }
    async fn get_stats(&self, id: &str) -> Res<PiNativeStats> {
        let value = self.0.next("getStats", json!([id]))?;
        let tokens = &value["tokens"];
        let costs = value.get("costByModel").map(|costs| {
            costs
                .as_array()
                .unwrap()
                .iter()
                .map(|cost| PiModelCost { key: text(cost, "key"), cost_usd: number(cost, "costUsd"), tokens: number(cost, "tokens") })
                .collect()
        });
        Ok(PiNativeStats {
            user_messages: number(&value, "userMessages"),
            assistant_messages: number(&value, "assistantMessages"),
            tool_calls: number(&value, "toolCalls"),
            total_messages: number(&value, "totalMessages"),
            tokens: PiTokens {
                input: number(tokens, "input"),
                output: number(tokens, "output"),
                cache_read: number(tokens, "cacheRead"),
                cache_write: number(tokens, "cacheWrite"),
                total: number(tokens, "total"),
            },
            cost_usd: number(&value, "costUsd"),
            cost_by_model: costs,
            context: value.get("context").map(|context| PiContextStats {
                tokens: context.f64_prop("tokens"),
                context_window: number(context, "contextWindow"),
                percent: context.f64_prop("percent"),
            }),
        })
    }
    async fn get_tree(&self, id: &str) -> Res<PiNativeTree> {
        let value = self.0.next("getTree", json!([id]))?;
        let node = |node: &Value| PiNativeTreeNode {
            id: text(node, "id"),
            parent_id: maybe(node, "parentId"),
            kind: text(node, "type"),
            role: maybe(node, "role"),
            preview: text(node, "preview"),
            label: maybe(node, "label"),
            timestamp: maybe(node, "timestamp"),
            child_ids: texts(&node["childIds"]),
        };
        Ok(PiNativeTree { nodes: value["nodes"].as_array().unwrap().iter().map(node).collect(), leaf_id: maybe(&value, "leafId") })
    }
    async fn list_fork_points(&self, id: &str) -> Res<Vec<(String, String)>> {
        self.0
            .next("listForkPoints", json!([id]))
            .map(|value| value.as_array().unwrap().iter().map(|point| (text(point, "entryId"), text(point, "text"))).collect())
    }
    async fn get_last_assistant_text(&self, id: &str) -> Res<Option<String>> {
        self.0.next("getLastAssistantText", json!([id])).map(|value| value.as_str().map(str::to_owned))
    }
    async fn list_tools(&self, id: &str) -> Res<Vec<PiNativeTool>> {
        self.0.next("listTools", json!([id])).map(|_| vec![])
    }
    fn subscribe(&self, _: &str, _: Rc<dyn Fn(&PiNativeEvent)>) -> Unsubscribe {
        unreachable!("commands do not subscribe")
    }
    async fn set_model(&self, id: &str, model: Option<PiModelRef>) -> Res<PiNativeState> {
        self.0.next("setModel", json!([id, model.map(|model| model.to_value())])).map(|value| state(&value))
    }
    async fn set_thinking_level(&self, id: &str, level: Option<&str>) -> Res<PiNativeState> {
        self.0.next("setThinkingLevel", json!([id, level])).map(|value| state(&value))
    }
    async fn set_session_name(&self, id: &str, name: &str) -> Res {
        self.0.next("setSessionName", json!([id, name])).map(drop)
    }
    async fn follow_up(&self, id: &str, text: &str, files: Vec<String>) -> Res<String> {
        self.0.next("followUp", json!([id, { "text": text, "files": files }])).map(|value| value.as_str().unwrap().to_owned())
    }
    async fn clear_queue(&self, id: &str) -> Res<PiQueue> {
        self.0.next("clearQueue", json!([id])).map(|_| PiQueue::default())
    }
    async fn compact(&self, id: &str, instructions: Option<&str>) -> Res<PiNativeCompaction> {
        let input = instructions.map(|instructions| json!({ "instructions": instructions }));
        let value = self.0.next("compact", json!([id, input]))?;
        Ok(PiNativeCompaction {
            summary: text(&value, "summary"),
            tokens_before: value.f64_prop("tokensBefore"),
            estimated_tokens_after: value.f64_prop("estimatedTokensAfter"),
        })
    }
    async fn abort_retry(&self, id: &str) -> Res {
        self.0.next("abortRetry", json!([id])).map(drop)
    }
    async fn run_user_bash(&self, id: &str, input: PiUserBash) -> Res<PiNativeBashResult> {
        let value = self.0.next("runUserBash", json!([id, { "command": input.command, "excludeFromContext": input.exclude_from_context }]))?;
        Ok(PiNativeBashResult {
            output: text(&value, "output"),
            exit_code: value.f64_prop("exitCode"),
            cancelled: flag(&value, "cancelled"),
            truncated: flag(&value, "truncated"),
            full_output_path: maybe(&value, "fullOutputPath"),
        })
    }
    async fn export_html(&self, id: &str, output_path: Option<&str>) -> Res<String> {
        let input = json!({ "outputPath": output_path });
        self.0.next("exportHtml", json!([id, input])).map(|value| text(&value, "path"))
    }
    async fn set_active_tools(&self, id: &str, names: Vec<String>) -> Res<Vec<PiNativeTool>> {
        self.0.next("setActiveTools", json!([id, names])).map(|_| vec![])
    }
    async fn reload(&self, id: &str) -> Res {
        self.0.next("reload", json!([id])).map(drop)
    }
    async fn set_label(&self, id: &str, entry_id: &str, label: Option<&str>) -> Res {
        let input = json!({ "entryId": entry_id, "label": label });
        self.0.next("setLabel", json!([id, input])).map(drop)
    }
    async fn navigate_tree(&self, id: &str, input: PiTreeNavigation) -> Res<PiNavigated> {
        let input = json!({ "targetId": input.target_id, "summarize": input.summarize, "customInstructions": input.custom_instructions, "label": input.label });
        let value = self.0.next("navigateTree", json!([id, input]))?;
        Ok(PiNavigated { cancelled: flag(&value, "cancelled"), leaf_id: maybe(&value, "leafId"), editor_text: maybe(&value, "editorText") })
    }
    async fn fork(&self, id: &str, entry_id: &str) -> Res<PiReplacedSession> {
        self.0.next("fork", json!([id, { "entryId": entry_id }])).map(|value| replaced(&value))
    }
    async fn clone_session(&self, id: &str) -> Res<PiReplacedSession> {
        self.0.next("clone", json!([id])).map(|value| replaced(&value))
    }
    async fn new_session(&self, id: &str) -> Res<PiReplacedSession> {
        self.0.next("newSession", json!([id])).map(|value| replaced(&value))
    }
    async fn get_project_trust(&self, id: &str) -> Res<PiNativeProjectTrust> {
        self.0.next("getProjectTrust", json!([id])).map(|value| trust(&value))
    }
    async fn set_project_trust(&self, id: &str, decision: &str) -> Res<PiNativeProjectTrust> {
        self.0.next("setProjectTrust", json!([id, decision])).map(|value| trust(&value))
    }
    async fn export_jsonl(&self, id: &str, output_path: &str) -> Res<(String, usize)> {
        self.0.next("exportJsonl", json!([id, { "outputPath": output_path }])).map(|value| (text(&value, "path"), number(&value, "entries") as usize))
    }
    async fn inspect_import(&self, id: &str, path: &str) -> Res<Option<PiImportInspection>> {
        let value = self.0.next("inspectImport", json!([id, { "path": path }]))?;
        Ok(value.is_object().then(|| PiImportInspection {
            session_id: text(&value, "sessionId"),
            name: maybe(&value, "name"),
            same_workspace: flag(&value, "sameWorkspace"),
            already_present: flag(&value, "alreadyPresent"),
        }))
    }
    async fn import_session(&self, id: &str, path: &str) -> Res<PiReplacedSession> {
        self.0.next("importSession", json!([id, { "path": path }])).map(|value| replaced(&value))
    }
    async fn get_model_scope(&self, id: &str) -> Res<PiNativeModelScope> {
        self.0.next("getModelScope", json!([id])).map(|value| scope(&value))
    }
    async fn set_model_scope(&self, id: &str, models: Vec<PiModelRef>) -> Res<PiNativeModelScope> {
        // An empty scope and no scope are the same request here.
        let models = (!models.is_empty()).then(|| models.iter().map(PiModelRef::to_value).collect::<Vec<_>>());
        self.0.next("setModelScope", json!([id, models])).map(|value| scope(&value))
    }
    async fn set_native_global_setting(&self, id: &str, setting: PiNativeGlobalSetting) -> Res {
        let (key, value) = match setting {
            PiNativeGlobalSetting::SteeringMode(mode) => ("steeringMode", Value::from(mode)),
            PiNativeGlobalSetting::FollowUpMode(mode) => ("followUpMode", mode.into()),
            PiNativeGlobalSetting::AutoCompaction(on) => ("autoCompaction", on.into()),
            PiNativeGlobalSetting::AutoRetry(on) => ("autoRetry", on.into()),
        };
        self.0.next("setNativeGlobalSetting", json!([id, { "key": key, "value": value }])).map(drop)
    }
}

fn question(question: &PiCommandQuestion) -> Value {
    let options: Vec<Value> =
        question.options.iter().map(|option| sparse(json!({ "label": option.label, "value": option.value, "description": option.description }))).collect();
    let input = question.text.as_ref().map(|text| sparse(json!({ "placeholder": text.placeholder, "prefill": text.prefill, "multiline": text.multiline })));
    json!({ "title": question.title, "message": question.message, "options": options, "text": input, "multiple": question.multiple.then_some(true) })
}

fn answered(value: &Value) -> PiCommandAnswer {
    if let Some(value) = maybe(value, "value") {
        PiCommandAnswer::Value(value)
    } else if let Some(values) = value.get("values") {
        PiCommandAnswer::Values(texts(values))
    } else if let Some(text) = maybe(value, "text") {
        PiCommandAnswer::Text(text)
    } else {
        PiCommandAnswer::Cancelled
    }
}

async fn compare(call: &Value) -> Vec<String> {
    let recorded = Rc::new(Recorded { log: call["log"].as_array().unwrap().clone(), at: RefCell::new(0), differences: RefCell::default() });
    let (given, can) = (&call["context"], &call["can"]);
    // The original also takes a system locale such as `zh-CN` here; this port's type is the language already.
    let locale = match text(given, "locale").get(..2) {
        Some("zh") => Locale::Zh,
        Some("ja") => Locale::Ja,
        _ => Locale::En,
    };
    let mut context = PiNativeCommandContext::new(text(given, "sessionId"), Rc::new(Controls(recorded.clone())), locale);
    context.bypass_approvals = given["approvalMode"] == "bypass";
    context.output_dir = maybe(given, "outputDir");
    if flag(can, "ask") {
        let recorded = recorded.clone();
        context.ask = Some(Rc::new(move |asked| {
            let answer = recorded.next("ask", json!([question(&asked)])).map(|value| answered(&value));
            Box::pin(async move { answer })
        }));
    }
    if flag(can, "approveBash") {
        let recorded = recorded.clone();
        context.approve_bash = Some(Rc::new(move |command| {
            let answer = recorded.next("approveBash", json!([command])).map(|value| value == true);
            Box::pin(async move { answer })
        }));
    }
    if flag(can, "readNativeSettings") {
        let recorded = recorded.clone();
        context.read_native_settings = Some(Rc::new(move || {
            let answer = recorded.next("readNativeSettings", json!([])).map(|value| value.as_object().cloned().unwrap_or_default());
            Box::pin(async move { answer })
        }));
    }
    let stop = AbortController::new();
    context.abort_signal = Some(stop.signal());
    if flag(call, "stopped") {
        stop.abort();
    }
    let ours = match run_pi_native_command(call["text"].as_str().unwrap(), context).await {
        PiNativeCommandResult::NotHandled => json!({ "handled": false }),
        PiNativeCommandResult::Handled { text, session_id, file } => sparse(json!({ "handled": true, "text": text, "sessionId": session_id, "file": file })),
    };
    let mut differences = recorded.differences.take();
    if *recorded.at.borrow() < recorded.log.len() {
        differences.push(format!("not called: {}", recorded.log[*recorded.at.borrow()]));
    }
    if ours != call["result"] {
        differences.push(format!("  ours     {ours}\n  original {}", call["result"]));
    }
    differences
}

#[test]
fn every_recorded_command_asks_calls_and_answers_as_the_original() {
    let root = TempDir::new("pi-commands");
    let path = format!("{}/../../vectors/pi-commands.json", env!("CARGO_MANIFEST_DIR"));
    let calls: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap().replace("{ROOT}", &root.0)).unwrap();
    assert!(calls.len() > 500 && vectors("pi-commands.json").len() == calls.len());
    let mut failed = Vec::new();
    for call in &calls {
        let differences = run(compare(call));
        if !differences.is_empty() {
            failed.push(format!("{} {}\n{}", call["text"], call["context"], differences.join("\n")));
        }
    }
    assert!(failed.is_empty(), "{} of {} differ:\n{}", failed.len(), calls.len(), failed.iter().take(8).cloned().collect::<Vec<_>>().join("\n"));
}
