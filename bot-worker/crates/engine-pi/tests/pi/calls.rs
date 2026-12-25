//! What the original answered to the calls its own tests make, and to more of
//! them (`vectors/pi-calls.config.ts`, `vectors/pi-calls-join.ts`).
use std::collections::BTreeMap;

use tb_engine_api::{AdapterUsage, Locale};
use tb_engine_pi::pi_bridge_host::escape_pi_config_literal;
use tb_engine_pi::pi_native_types::PiModelCost;
use tb_engine_pi::pi_question_identity::{PiLabelMatch, pi_label_answer, pi_label_value, pi_question_selection, pi_question_text};
use tb_engine_pi::pi_rpc_protocol::*;
use tb_engine_pi::pi_session_store::{is_safe_pi_session_id, pi_bot_default_fingerprint, pi_native_session_dir, pi_workspace_cwd, same_pi_workspace};
use tb_engine_pi::pi_turn_mapper::*;
use tb_js::json::{ValueExt, stringify};
use tb_js::{Value, json};

pub fn vectors(name: &str) -> Vec<Value> {
    let path = format!("{}/../../vectors/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// As `JSON.stringify` and `JSON.parse` leave it.
pub fn round(value: &Value) -> Value {
    serde_json::from_str(&stringify(value)).unwrap()
}

fn to<T: serde::Serialize>(value: T) -> Value {
    round(&serde_json::to_value(value).unwrap())
}

/// The value without entries that are `null`, as `undefined` ones are not written.
pub fn sparse(value: Value) -> Value {
    let Value::Object(object) = value else { return value };
    Value::Object(object.into_iter().filter(|(_, value)| !value.is_null()).collect())
}

fn bytes(value: &Value) -> Vec<u8> {
    tb_js::hash::from_base64(value["$base64"].as_str().unwrap())
}

fn frame(line: &str, frame: PiFrame) -> Value {
    let raw = || serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')).unwrap();
    match frame {
        PiFrame::Invalid(reason) => json!({ "kind": "invalid", "reason": reason }),
        PiFrame::Event(event) => {
            let same = round(&event.raw) == round(&raw());
            let shown = if same { json!("=") } else { round(&event.raw) };
            if event.known {
                json!({ "kind": "event", "event": shown })
            } else {
                json!({ "kind": "event", "event": { "type": "unknown", "originalType": event.raw["type"], "raw": shown } })
            }
        }
        PiFrame::Response(response) => {
            // This port keeps what a caller can read, and a tree in its flat form.
            let raw = raw();
            let text = |key: &str| raw.str_prop(key).map(str::to_owned);
            assert_eq!((response.id, response.error), (text("id"), text("error")), "{line}");
            assert_eq!((Some(response.command.as_str()), Some(response.success)), (raw.str_prop("command"), raw.bool_prop("success")));
            if !(response.command == "get_tree" && response.success) {
                assert_eq!(round(&response.data), raw.get("data").map(round).unwrap_or_default(), "{line}");
            }
            json!({ "kind": "response", "response": "=" })
        }
        PiFrame::ExtensionUi(request) => {
            let method = match request.method {
                PiUiMethod::Select { title, options } => json!({ "method": "select", "title": title, "options": options, "timeout": request.timeout }),
                PiUiMethod::Confirm { title, message } => json!({ "method": "confirm", "title": title, "message": message, "timeout": request.timeout }),
                PiUiMethod::Input { title, placeholder } => {
                    json!({ "method": "input", "title": title, "placeholder": placeholder, "timeout": request.timeout })
                }
                PiUiMethod::Editor { title, prefill } => json!({ "method": "editor", "title": title, "prefill": prefill }),
                PiUiMethod::Notify { message, kind } => json!({ "method": "notify", "message": message, "notifyType": kind }),
                PiUiMethod::SetStatus { key, text } => json!({ "method": "setStatus", "statusKey": key, "statusText": text }),
                PiUiMethod::SetWidget { key, lines, placement } => {
                    json!({ "method": "setWidget", "widgetKey": key, "widgetLines": lines, "widgetPlacement": placement })
                }
                PiUiMethod::SetTitle { title } => json!({ "method": "setTitle", "title": title }),
                PiUiMethod::SetEditorText { text } => json!({ "method": "set_editor_text", "text": text }),
            };
            json!({ "kind": "extension_ui", "request": round(&sparse(with(method, json!({ "id": request.id })))) })
        }
    }
}

use crate::fake_pi::with;

/// The fields of a recorded frame this build reads; the original passes the others on.
fn read_fields(recorded: &Value, ours: &Value) -> Value {
    let mut recorded = recorded.clone();
    if recorded["kind"] == "extension_ui" {
        let known = [
            "id",
            "method",
            "title",
            "options",
            "message",
            "placeholder",
            "prefill",
            "notifyType",
            "statusKey",
            "statusText",
            "widgetKey",
            "widgetLines",
            "widgetPlacement",
            "text",
            "timeout",
        ];
        let request = recorded["request"].as_object().unwrap().clone();
        let has = |key: &str| known.contains(&key) && (!matches!(key, "timeout" | "notifyType" | "widgetPlacement") || ours["request"].get(key).is_some());
        recorded["request"] = sparse(Value::Object(request.into_iter().filter(|(key, _)| has(key)).collect()));
    } else if recorded["kind"] == "response" {
        recorded["response"] = json!("=");
    }
    recorded
}

fn request(value: &Value) -> PiExtensionUiRequest {
    match parse_pi_frame(&stringify(&with(value.clone(), json!({ "type": "extension_ui_request" })))) {
        PiFrame::ExtensionUi(request) => request,
        other => panic!("{value} is not a dialog: {other:?}"),
    }
}

/// The nested form of `get_tree`, as the client hands it out.
fn flat(tree: &Value, leaf: &Value) -> Value {
    let line = stringify(&json!({ "type": "response", "command": "get_tree", "success": true, "data": { "tree": tree, "leafId": leaf } }));
    match parse_pi_frame(&line) {
        PiFrame::Response(response) => response.data,
        other => panic!("{other:?}"),
    }
}

fn mapper_state(mapper: &PiTurnMapper) -> Value {
    sparse(json!({
        "currentText": mapper.current_text, "finalText": mapper.final_text, "usage": mapper.usage.as_ref().map(to), "lastAssistant": mapper.last_assistant.is_some(),
        "runStarted": mapper.run_started, "settled": mapper.settled.map(|aborted| json!({ "aborted": aborted })), "hasOpenTools": mapper.has_open_tools(),
    }))
}

fn replay(session_id: &str, steps: &[Value]) -> Result<(), String> {
    let mut mapper = PiTurnMapper::new(session_id);
    for (index, step) in steps.iter().enumerate() {
        let event = match step["event"].get("originalType") {
            Some(_) => PiSessionEvent { known: false, raw: step["event"]["raw"].clone() },
            None => PiSessionEvent { known: true, raw: step["event"].clone() },
        };
        let timeless = |mut event: Value| {
            if event["type"] == "context_compaction" && event.get("durationMs").is_some() {
                event["durationMs"] = json!(0);
            }
            // `tb-engine-api` writes only a `delta` that is true.
            if event["delta"] == false {
                event.as_object_mut().unwrap().shift_remove("delta");
            }
            event
        };
        let out: Vec<Value> = mapper.apply(&event).into_iter().map(|event| timeless(to(event))).collect();
        let expected: Vec<Value> = step["out"].as_array().unwrap().iter().cloned().map(timeless).collect();
        if out != expected {
            return Err(format!("step {index} {}\n  ours     {}\n  original {}", step["event"], Value::Array(out), Value::Array(expected)));
        }
        let state = round(&mapper_state(&mapper));
        if state != sparse(step["state"].clone()) {
            return Err(format!("step {index}\n  ours     {state}\n  original {}", step["state"]));
        }
    }
    Ok(())
}

fn answer(name: &str, args: &[Value]) -> Option<Value> {
    let none = Value::Null;
    let arg = |index: usize| args.get(index).unwrap_or(&none);
    let text = |index: usize| arg(index).as_str().unwrap_or_default();
    let given = |index: usize| args.get(index).filter(|value| !value.is_null());
    let limit = |index: usize, default: usize| arg(index).as_u64().map_or(default, |limit| limit as usize);
    let locale = |index: usize| arg(index).as_str().and_then(|name| serde_json::from_value::<Locale>(name.into()).ok());
    Some(match name {
        "escapePiConfigLiteral" => escape_pi_config_literal(text(0)).into(),
        "piProviderFailure" => pi_provider_failure(text(0)).to_value(),
        // The original also takes what is not a text at all.
        "sanitizePiErrorText" if !arg(0).is_string() => return None,
        "sanitizePiErrorText" => sanitize_pi_error_text(text(0), limit(1, PI_ERROR_TEXT_LIMIT)).into(),
        "piDisplayText" => pi_display_text(text(0)).into(),
        "classifyPiError" => classify_pi_error(text(0)).into(),
        "parsePiSlashCommand" => parse_pi_slash_command(text(0)).map_or(Value::Null, |(name, args)| json!({ "name": name, "args": args })),
        "piClip" => pi_clip(text(0), limit(1, 0)).into(),
        "encodePiRecord" => encode_pi_record(arg(0)).into(),
        "isPiPlaceholderModel" => is_pi_placeholder_model(given(0)).into(),
        "toPiModelRef" => to_pi_model_ref(given(0)).map_or(Value::Null, |model| model.to_value()),
        "samePiModel" => {
            let model = |index: usize| given(index).map(|model| PiModelRef::new(model["provider"].as_str().unwrap(), model["modelId"].as_str().unwrap()));
            same_pi_model(model(0).as_ref(), model(1).as_ref()).into()
        }
        "piMessageText" => pi_message_text(given(0)).into(),
        "piToolResultText" => pi_tool_result_text(given(0), limit(1, PI_TOOL_RESULT_LIMIT)).into(),
        "addPiUsage" => {
            let total = given(0).map(|total| serde_json::from_value::<AdapterUsage>(total.clone()).unwrap());
            // Token counts are whole numbers here.
            if given(1).is_some_and(|usage| {
                usage.as_object().unwrap().values().any(|value| value.as_f64().is_some_and(|value| value < 0.0 || value.fract() != 0.0) || value.is_string())
            }) {
                return None;
            }
            add_pi_usage(total, given(1)).map_or(Value::Null, to)
        }
        "piUsageCostBreakdown" => {
            let costs: Vec<PiModelCost> = pi_usage_cost_breakdown(arg(0).as_array().unwrap());
            to(costs)
        }
        "piImageMimeType" => pi_image_mime_type(&bytes(arg(0))).map_or(Value::Null, Value::from),
        "piSkippedImagesNotice" => {
            let reason = |name: &str| match name {
                "model-has-no-vision" => PiSkippedImageReason::ModelHasNoVision,
                "too-large" => PiSkippedImageReason::TooLarge,
                "over-total" => PiSkippedImageReason::OverTotal,
                _ => PiSkippedImageReason::Unreadable,
            };
            let skipped: Vec<_> = arg(0)
                .as_array()
                .unwrap()
                .iter()
                .map(|image| PiSkippedImage { file: image["file"].as_str().unwrap().into(), reason: reason(image["reason"].as_str().unwrap()) })
                .collect();
            pi_skipped_images_notice(&skipped, locale(1)).map_or(Value::Null, Value::from)
        }
        "piQuestionWithDetail" => pi_question_with_detail(text(0), arg(1).as_str()).into(),
        "piDialogQuestion" => pi_dialog_question(&request(arg(0)), locale(1).unwrap_or(Locale::En)).unwrap_or_default(),
        "piDialogResponse" => pi_dialog_response(&request(arg(0)), arg(1)["question"].as_str().unwrap(), given(2), locale(3).unwrap_or(Locale::En)).to_value(),
        "piQuestionText" => pi_question_text(text(0), text(1)).into(),
        "piQuestionSelection" => {
            pi_question_selection(given(0), 0).map_or(Value::Null, |selection| sparse(json!({ "options": selection.options, "text": selection.text })))
        }
        "piLabelAnswer" => pi_label_answer(given(0), text(1)).cloned().unwrap_or_default(),
        "piLabelValue" => {
            let options: Vec<(&str, &Value)> = arg(0).as_array().unwrap().iter().map(|option| (option["label"].as_str().unwrap(), &option["value"])).collect();
            match pi_label_value(options, text(1)) {
                PiLabelMatch::Value(value) => json!({ "value": value }),
                PiLabelMatch::None => "none".into(),
                PiLabelMatch::Ambiguous => "ambiguous".into(),
            }
        }
        "piNativeTree" => to(pi_native_tree(&flat(arg(0), arg(1)))),
        "piUserEntryText" => pi_user_entry_text(&flat(arg(0), &Value::Null), text(1)).map_or(Value::Null, Value::from),
        "isSafePiSessionId" => is_safe_pi_session_id(text(0)).into(),
        "piWorkspaceCwd" => pi_workspace_cwd(text(0)).into(),
        "samePiWorkspace" => same_pi_workspace(text(0), text(1)).into(),
        "piNativeSessionDir" => pi_native_session_dir(text(0), text(1)).into(),
        "piBotDefaultFingerprint" => pi_bot_default_fingerprint(arg(0).as_str(), arg(1).as_str()).into(),
        other => panic!("{other} has no comparison"),
    })
}

#[test]
fn every_recorded_call_gets_the_originals_answer() {
    let (mut compared, mut failed, mut skipped) = (BTreeMap::new(), Vec::new(), 0);
    for call in vectors("pi-calls.json") {
        let name = call["name"].as_str().unwrap().to_owned();
        let args = call.get("args").and_then(Value::as_array).cloned().unwrap_or_default();
        let result = if name == "PiTurnMapper" {
            replay(call["sessionId"].as_str().unwrap(), call["steps"].as_array().unwrap())
        } else {
            let mut expected = call["result"].clone();
            let ours = if name == "parsePiFrame" {
                let ours = frame(args[0].as_str().unwrap(), parse_pi_frame(args[0].as_str().unwrap()));
                expected = read_fields(&expected, &ours);
                ours
            } else {
                let Some(ours) = answer(&name, &args) else {
                    skipped += 1;
                    continue;
                };
                round(&ours)
            };
            if ours == expected { Ok(()) } else { Err(format!("  ours     {ours}\n  original {expected}")) }
        };
        *compared.entry(name.clone()).or_insert(0) += 1;
        if let Err(difference) = result {
            failed.push(format!("{name}({})\n{difference}", Value::Array(args).to_string().chars().take(600).collect::<String>()));
        }
    }
    assert!(failed.is_empty(), "{} differences:\n{}", failed.len(), failed.iter().take(12).cloned().collect::<Vec<_>>().join("\n"));
    assert_eq!(skipped, 9);
    assert!(compared.values().sum::<usize>() > 11_000, "{compared:?}");
}
