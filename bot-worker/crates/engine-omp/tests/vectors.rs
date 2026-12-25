//! The pure functions and the session store, against `bot-worker/vectors/omp.ts`.
mod common;
#[path = "common/compare.rs"]
mod compare;

use common::*;
use compare::*;
use tb_engine_api::Locale;
use tb_engine_kit::Env;
use tb_engine_kit::error_classification::render_engine_settings_error;
use tb_engine_omp::omp_form::parse_omp_form_request;
use tb_engine_omp::omp_rpc_adapter::{map_omp_goal_status, unwrap_omp_goal};
use tb_engine_omp::omp_rpc_client::{OmpRpcErrorDetails, omp_rpc_command_error, omp_startup_error};
use tb_engine_omp::omp_rpc_protocol::*;
use tb_engine_omp::omp_session_store::*;
use tb_js::json::ValueExt;
use tb_js::{Res, Value, json, obj};

fn attempt(result: Res<Value>) -> Value {
    match result {
        Ok(value) => obj! { "ok": value },
        Err(error) => obj! { "error": error_json(&error) },
    }
}

#[test]
fn reads_forms_like_the_original() {
    let mut check = Check::default();
    for case in list(&recorded(), "forms") {
        let fields = parse_omp_form_request(&case["request"]).into_iter().map(|field| {
            let options: Vec<Value> = field
                .options
                .iter()
                .map(|option| {
                    obj! {
                        "value": option.value.as_str(), "label": option.label.as_str(), "description" ?: option.description.as_deref(),
                        "checked" ?: option.checked.then_some(true),
                    }
                })
                .collect();
            obj! {
                "name": field.name, "kind": field.kind.as_str(), "label": field.label, "context" ?: field.context,
                "placeholder" ?: field.placeholder, "prefill" ?: field.prefill, "options": options, "required": field.required,
                "list" ?: field.list.then_some(true), "other" ?: field.other.then_some(true),
            }
        });
        check.same(&case["request"], case.prop("out"), obj! { "ok": fields.collect::<Vec<Value>>() });
    }
    check.done();
}

#[test]
fn selects_versions_and_decodes_frames_like_the_original() {
    let data = recorded();
    let mut check = Check::default();
    for case in list(&data, "versions") {
        let selected = select_omp_protocol_version(&case["ready"]).map(|selected| {
            json!({
                "targetVersion": selected.target_version,
                "needsNegotiation": selected.needs_negotiation,
                "maxFrameBytes": selected.max_frame_bytes,
                "maxReassembledFrameBytes": selected.max_reassembled_frame_bytes,
            })
        });
        check.same(&case["ready"], case.prop("out"), attempt(selected));
    }
    for case in list(&data, "decoder") {
        let mut decoder = OmpFrameDecoder::new();
        if let Some(max) = case.f64_prop("max") {
            decoder.set_max_reassembled_bytes(max);
        }
        // Which parser complains, and how, is not part of the contract.
        let out = |frames: Res<Vec<Value>>| match frames {
            Err(error) if !error.is(OMP_FRAME_ERROR) => json!({ "error": {} }),
            frames => attempt(frames.map(Value::from)),
        };
        let mut got: Vec<Value> = list(case, "wire").iter().map(|text| out(decoder.push(text.as_str().unwrap().as_bytes()))).collect();
        got.push(out(decoder.end()));
        let mut expected = case["out"].clone();
        for step in expected.as_array_mut().unwrap() {
            if step.prop("error").is_some_and(|error| error.prop("message").is_none()) {
                step["error"] = json!({});
            }
        }
        check.same(&case["wire"], Some(&expected), got.into());
    }
    for case in list(&data, "encoded") {
        check.same("encoded", case.prop("out"), encode_omp_record(&case["record"]).into());
    }
    for case in list(&data, "methods") {
        check.same(&case["method"], case.prop("out"), omp_extension_ui_needs_response(text(case, "method")).into());
    }
    check.done();
}

#[test]
fn reads_goals_like_the_original() {
    let data = recorded();
    let mut check = Check::default();
    for case in list(&data, "goalStatuses") {
        check.same(&case["status"], case.prop("out"), map_omp_goal_status(case.str_prop("status")).map(|status| status.as_str()).into());
    }
    for case in list(&data, "goals") {
        let found = unwrap_omp_goal(case.prop("goal"), case.prop("state"));
        let out = obj! { "record": found.record.cloned(), "state": found.state.cloned(), "enabled" ?: found.enabled, "reason" ?: found.reason };
        check.same(format!("{} {}", case["goal"], case["state"]), case.prop("out"), obj! { "ok": out });
    }
    check.done();
}

#[test]
fn reports_failures_like_the_original() {
    let data = recorded();
    let mut check = Check::default();
    for case in list(&data, "failures") {
        let message = text(case, "message");
        let error = match text(case, "kind") {
            "version" => omp_protocol_version_error(message, Some(99.into())),
            "frame" => omp_frame_error(message),
            "startup" => omp_startup_error(message, "spawn", None),
            _ => {
                let details = OmpRpcErrorDetails { http_status: case.f64_prop("httpStatus"), ..Default::default() };
                omp_rpc_command_error("prompt", message, case.str_prop("code"), details)
            }
        };
        let shown = |locale| Value::from(render_engine_settings_error(&error, locale));
        let out = with(error_json(&error), json!({ "en": shown(Locale::En), "zh": shown(Locale::Zh) }));
        check.same(format!("{} {} {}", case["kind"], case["code"], case["httpStatus"]), case.prop("out"), out);
    }
    check.done();
}

#[test]
fn keeps_sessions_like_the_original() {
    let data = recorded();
    let mut check = Check::default();
    for case in list(&data, "segments") {
        check.same(&case["id"], case.prop("out"), sanitize_omp_dir_segment(text(case, "id")).into());
    }
    run(async {
        let dir = TempDir::new();
        for case in list(&data, "headers") {
            let header = read_omp_session_header(&dir.write("header.jsonl", text(case, "text"))).await;
            let out = header.map(|header| {
                obj! { "id": header.id, "cwd" ?: header.cwd, "timestamp" ?: header.timestamp, "parentSession" ?: header.parent_session, "title" ?: header.title }
            });
            check.same(tb_js::string::head16(text(case, "text"), 80), case.prop("out"), out.into());
        }
        for case in list(&data, "stores") {
            let dir = TempDir::new();
            let file = dir.write("omp/state.json", text(case, "text"));
            let env: Env = [("OMP_CONFIG_DIR", dir.path("home"))].into_iter().collect();
            let store = OmpSessionStore::new(&dir.text(), env, None);
            let read = |record: Option<OmpSessionRecord>| record.map_or(Value::Null, |record| Value::Object(record.0));
            for id in ["a", "d", "e", "f", "missing"] {
                check.same(format!("{} {id}", case["text"]), case["records"].prop(id), read(store.get_record(id).await.unwrap()));
            }
            let new = vec![("cwd", Some("/w".into())), ("title", Some("汉字 😀 \u{2028}".into())), ("external", Some(false.into()))];
            store.set_record("new", new).await.unwrap();
            store.set_record("f", vec![("title", Some("changed".into()))]).await.unwrap();
            store.set_service_tier(&["f".into(), "tier".into()], Some("priority"), None).await.unwrap();
            store.set_service_tier(&["d".into()], None, None).await.unwrap();
            let written = std::fs::read_to_string(file).unwrap();
            check.same(format!("{} written", case["text"]), case.prop("written"), without_times(&written).into());
        }
    });
    check.done();
}
