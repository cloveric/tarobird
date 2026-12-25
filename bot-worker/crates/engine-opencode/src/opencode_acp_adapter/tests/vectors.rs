//! The recorded results of `bot-worker/vectors/opencode.ts`.
use tb_config::opencode_model_discovery::to_opencode_effort;
use tb_engine_kit::acp_connection::request_error;
use tb_engine_kit::acp_schema;
use tb_engine_kit::engine_timeouts::format_timeout_minutes;
use tb_js::z::{Issue, Schema};

use super::super::parse::*;
use super::super::start::launch_key;
use super::super::types::{ConfigSelect, SubagentStatus, ToolState};
use super::*;
use crate::testing::{Check, sorted, vectors};

fn mode(name: &str) -> Permission {
    match name {
        "read-only" => Permission::ReadOnly,
        "bypass" => Permission::Mode(ApprovalMode::Bypass),
        _ => Permission::Mode(ApprovalMode::Normal),
    }
}

/// A value of the recording; JSON has only `null` for `undefined`.
fn set(value: &Value) -> Option<&Value> {
    Some(value).filter(|value| !value.is_null())
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().map(|text| text.as_str().unwrap().to_owned()).collect()
}

fn shown(options: &[ConfigSelect]) -> Value {
    json!(options.iter().map(|option| json!([option.id, option.category, option.current_value, option.options])).collect::<Vec<_>>())
}

/// The `ToolState` a recording gave to a function.
fn tool(state: &Value) -> ToolState {
    let diffs = state.arr_prop("diffs").into_iter().flatten().map(|diff| super::super::types::CapturedAcpDiff {
        path: diff.str_prop("path").unwrap().to_owned(),
        old_text: diff.str_prop("oldText").map(str::to_owned),
        new_text: diff.str_prop("newText").unwrap().to_owned(),
    });
    ToolState {
        name: state.str_prop("name").unwrap_or_default().to_owned(),
        title: state.str_prop("title").map(str::to_owned),
        raw_input: state.get("rawInput").cloned(),
        status: state.str_prop("status").unwrap_or_default().to_owned(),
        last_output: state.str_prop("lastOutput").map(str::to_owned),
        location_path: state.str_prop("locationPath").map(str::to_owned),
        diffs: diffs.collect(),
        ..ToolState::default()
    }
}

#[test]
fn reads_what_the_original_reads() {
    let recorded = vectors("opencode");
    let rows = |name: &str| recorded.arr_prop(name).unwrap().iter().map(|row| row.as_array().unwrap().as_slice());
    let mut check = Check::default();

    for row in rows("config") {
        let mut options = normalize_config_options(Some(&row[0]));
        check.same(&format!("config {}", row[0]), shown(&options), &row[1]);
        after_unconfirmed_model_change(&mut options);
        check.same(&format!("config after a model change {}", row[0]), shown(&options), &row[2]);
    }
    for row in rows("configContent") {
        let content = build_opencode_config_content(mode(row[0].as_str().unwrap()), row[1].as_str(), Vec::new());
        check.same(&format!("content {} {}", row[0], row[1]), content, &row[2]);
    }
    for row in rows("launchKeys") {
        check.same("launch key", launch_key(row[0].as_str().unwrap(), row[1].as_str().unwrap(), &texts(&row[2])), &row[3]);
    }
    for row in rows("effort") {
        check.same(&format!("effort {}", row[0]), to_opencode_effort(row[0].as_str()), &row[1]);
    }
    for row in rows("minutes") {
        check.same("minutes", format_timeout_minutes(row[0].as_u64().unwrap()), &row[1]);
    }
    for row in rows("errors") {
        let text = row[1].as_str().unwrap();
        let error = match row[0].as_str().unwrap() {
            "request" => request_error(row[2].as_i64().unwrap(), text, set(&row[3]).cloned()),
            "history" => history_error(HistoryRejection::from_name(text).unwrap()),
            _ => JsError::new(text),
        };
        let actual = json!([read_acp_error_message(&error), is_missing_session_error(&error), history_rejection(&error).as_str()]);
        check.same(&format!("error {row:?}"), actual, &json!(row[4].as_array().unwrap()[..3]));
    }
    for row in rows("content") {
        check.same(&format!("text of {}", row[0]), extract_text_from_content(Some(&row[0])), &row[2]);
        let diffs = extract_diffs_from_content(Some(&row[0]), row[1].as_str());
        let diffs: Vec<Value> = diffs.iter().map(|diff| json!([diff.path, diff.old_text, diff.new_text])).collect();
        check.same(&format!("diffs of {}", row[0]), diffs, &row[3]);
    }
    for row in rows("locations") {
        check.same(&format!("location {}", row[0]), extract_location_path(Some(&row[0])), &row[1]);
    }
    for row in rows("usage") {
        check.same(&format!("usage {}", row[0]), extract_tool_usage(Some(&row[0])), &row[1]);
    }
    for row in rows("utf8") {
        let data = tb_js::hash::from_base64(row[0].as_str().unwrap());
        check.same("text or not", is_probably_utf8_text(&data), &row[1]);
    }
    for row in rows("plan") {
        check.same(&format!("plan {}", row[0]), map_plan_status(Some(&row[0])), &row[1]);
    }
    for row in rows("status") {
        check.same(&format!("status {}", row[0]), map_child_terminal_status(row[0].as_str()).map(SubagentStatus::as_str), &row[1]);
    }
    for row in rows("toolNames") {
        check.same(&format!("name {}", row[0]), is_subagent_tool_name(row[0].as_str()), &row[1]);
    }
    for row in rows("messageIds") {
        check.same(&format!("message id {}", row[0]), extract_base_message_id(Some(&row[0])), &row[1]);
    }
    for row in rows("labels") {
        check.same(&format!("label {} {}", row[0], row[1]), extract_subagent_label(Some(&row[0]), row[1].as_str()), &row[2]);
    }
    for row in rows("childMeta") {
        let found = extract_child_session_meta(Some("ses_own"), row[0].as_str().unwrap(), &row[1]);
        let found = found.map(|found| json!([found.child_session_id, found.parent_session_id, found.parent_tool_call_id, found.title, found.status]));
        check.same(&format!("child session {} {}", row[0], row[1]), found, &row[2]);
    }
    for row in rows("launches") {
        let (state, update, text) = (tool(&row[0]), &row[1], row[2].as_str().unwrap());
        let label = format!("launch {} {update} {text:?}", row[0]);
        check.same(&label, extract_child_session_id_from_parent_tool(Some("ses_own"), &state, update, text), &row[3]);
        check.same(&label, is_background_subagent_launch(state.raw_input.as_ref(), update, text), &row[4]);
    }
    for row in rows("results") {
        let state = tool(&row[0]);
        let payload = extract_tool_result_payload("t1", &state, &row[1]);
        let mut payload = json!(tb_engine_api::EngineStreamEvent::ToolResult(payload));
        for key in ["type", "toolUseId", "toolName"] {
            payload.as_object_mut().unwrap().shift_remove(key);
        }
        check.same(&format!("result {} {}", row[0], row[1]), sorted(&payload), &sorted(&row[2]));
        check.same(&format!("progress {}", row[0]), format_child_tool_progress(&state, "Scope"), &row[3]);
    }
    check.finish(5_000);
}

#[test]
fn accepts_what_the_sdk_accepts() {
    let recorded = vectors("opencode");
    let mut check = Check::default();
    let mut replay = |name: &str, schema: Schema| {
        for row in recorded.arr_prop(name).unwrap() {
            let (value, expected) = (row.get(0).unwrap(), row.get(1).unwrap());
            let actual = match schema.parse(value) {
                Ok(parsed) => json!({ "ok": parsed }),
                Err(_) if name != "permissions" => json!({ "failed": false }),
                Err(error) => json!({ "failed": acp_schema::format_issues(error.data::<Vec<Issue>>().unwrap()) }),
            };
            check.same(&format!("{name} {value}"), actual, expected);
        }
    };
    replay("notifications", acp_schema::session_notification());
    replay("permissions", acp_schema::request_permission_request());
    replay("forms", acp_schema::create_elicitation_request());
    check.finish(1_200);
}
