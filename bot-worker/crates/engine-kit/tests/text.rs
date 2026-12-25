//! Replays the results that bot-worker/vectors/kit-text.ts recorded from the
//! TypeScript original.
mod common;

use common::{Check, vectors};
use tb_engine_api::{Effort, Locale, errors};
use tb_engine_kit::acp_extra_workspaces::acp_extra_workspaces;
use tb_engine_kit::acp_history_replay::AcpHistoryReplay;
use tb_engine_kit::app_artifact_args::{background_artifact_paths, parse_background_artifact_call};
use tb_engine_kit::background_processes::{parse_etime_seconds, parse_instance_process_group};
use tb_engine_kit::env_parser::{parse_core_env_extras, parse_core_env_file};
use tb_engine_kit::error_classification::{self as failures, Failure, FailureCategory};
use tb_engine_kit::literal_command_output::literal_command_output;
use tb_engine_kit::model_capabilities::{is_extended_codex_effort, known_codex_model_max_effort, known_codex_model_supports_effort};
use tb_engine_kit::opencode_models::{is_valid_opencode_model_id, parse_opencode_model_id};
use tb_engine_kit::runtime_timeout_message::{RuntimeTimeoutAction, render_runtime_timeout_message};
use tb_engine_kit::secret_redaction::redact_secrets;
use tb_engine_kit::subagent_activity::codex_subagent_activity;
use tb_engine_kit::turn_instructions::{prepend_private_turn_instructions, render_private_turn_instructions, without_private_instructions};
use tb_engine_kit::turn_retry::engine_retry_reason;
use tb_js::json::ValueExt;
use tb_js::{JsError, Value, json, re};

fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn read<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap()
}

fn error_of(spec: &Value) -> JsError {
    let text = spec.str_prop("text").unwrap_or_default().to_owned();
    let cause = || error_of(&spec["cause"]);
    let props = spec.get("props").and_then(Value::as_object).cloned().unwrap_or_default();
    let class: &'static [&'static str] = match spec.str_prop("class").unwrap() {
        "Error" => &[],
        "TypeError" => &["TypeError"],
        "Named" => match props["name"].as_str().unwrap() {
            "EngineRecoveryUnconfirmedError" => &["EngineRecoveryUnconfirmedError"],
            "EngineRecoveryExhaustedError" => &["EngineRecoveryExhaustedError"],
            "EngineRecoveryBudgetError" => &["EngineRecoveryBudgetError"],
            "EngineRecoveryTimeoutError" => &["EngineRecoveryTimeoutError"],
            "PiStartupError" => &["PiStartupError"],
            "PiRpcTimeoutError" => &["PiRpcTimeoutError"],
            "PiBridgeControlError" => &["PiBridgeControlError"],
            errors::CODEX_THREAD_MISSING => &[errors::CODEX_THREAD_MISSING],
            errors::CODEX_THREAD_ARCHIVED => &[errors::CODEX_THREAD_ARCHIVED],
            other => panic!("{other}"),
        },
        "PiRpcCommandError" => &["PiRpcCommandError"],
        "OmpRpcCommandError" => &["OmpRpcCommandError"],
        "OmpStartupError" => &["OmpStartupError"],
        "OmpFrameError" => &["OmpFrameError"],
        "OmpProtocolVersionError" => &["OmpProtocolVersionError"],
        "SessionHistoryPendingError" => &["SessionHistoryPendingError"],
        "EngineConfigError" => &["EngineConfigError"],
        "FileWorkflowPreparationError" => &["FileWorkflowPreparationError"],
        "CodexModelUnavailableError" => return errors::codex_model_unavailable(text),
        "EngineHistoryBusyError" => return errors::history_busy(),
        "EngineIncompleteResponseError" => return errors::incomplete(text, errors::Incomplete::INTERRUPTED),
        "KimiPromptBusyError" => return errors::kimi_prompt_busy(None),
        "KimiPromptFailureError" => return errors::kimi_prompt_failure(props["nativeCode"].as_str().unwrap(), cause()),
        other => panic!("{other}"),
    };
    let mut error = JsError::class(class, spec.str_prop("message").unwrap_or(&text));
    if let Some(code) = spec.str_prop("code") {
        error = error.with_code(code);
    }
    for (key, value) in props.into_iter().filter(|(key, _)| key != "name") {
        error.set(&key, value);
    }
    error
}

#[test]
fn classifies_and_words_failures_like_the_original() {
    let recorded = vectors("kit-text");
    let texts = list(&recorded["texts"]);
    let text = |index: &Value| index.as_i64().and_then(|index| texts.get(usize::try_from(index).ok()?)).cloned().unwrap_or(Value::Null);
    let mut check = Check::default();
    for row in list(&recorded["failures"]) {
        let [spec, message, locale, category, retry, provider, mismatch, rendered] = list(row) else { panic!() };
        // The constructor's own message, where the class has one.
        let mut spec = spec.clone();
        if let (Some(message), Some(spec)) = (message.as_str(), spec.as_object_mut()) {
            spec.insert("message".to_owned(), json!(message));
        }
        let error = spec.get("class").map(|_| error_of(&spec));
        let value = spec.get("value").or_else(|| spec.get("text")).cloned().unwrap_or(json!(""));
        let failure: Failure = error.as_ref().map_or_else(|| (&value).into(), Into::into);
        let locale: Locale = read(locale);
        let label = tb_js::json::stringify(&spec);

        if let Some(error) = &error {
            check.same(&format!("{label} message"), json!(error.message()), message);
        }
        let actual = failures::classify_failure(failure);
        check.same(&label, json!(actual.as_str()), category);
        let actual = FailureCategory::from_name(category.as_str().unwrap()).unwrap();
        // Any value but a string or an error reads "[object Object]" there.
        if !matches!(failure, Failure::Value(_)) {
            check.same(&format!("{label} retry"), json!(engine_retry_reason(failure).map(|reason| reason.as_str())), retry);
        }
        check.same(&format!("{label} provider"), json!(failures::pi_provider_failure_category(failure).map(FailureCategory::as_str)), provider);
        let found = failures::extract_model_effort_mismatch(failure);
        check.same(
            &format!("{label} mismatch"),
            found.map_or(Value::Null, |found| json!({ "model": found.model, "effort": found.effort, "available": found.available })),
            mismatch,
        );
        let words = [
            failures::render_generation_failure(failure, actual, locale),
            failures::render_deepseek_office_timeout(failure, locale),
            Some(failures::render_engine_settings_error(failure, locale)),
            failures::render_pi_provider_failure(failure, actual, locale),
            Some(failures::render_engine_busy_error(locale, Some(failure))),
            failures::extract_quota_reset_hint(failure),
        ];
        for (index, words) in words.into_iter().enumerate() {
            check.same(&format!("{label} text {index}"), json!(words), &text(&rendered[index]));
        }
    }
    for row in list(&recorded["semantics"]) {
        let semantics = failures::get_bus_error_semantics(FailureCategory::from_name(row[0].as_str().unwrap()).unwrap());
        check.same("semantics", json!({ "code": semantics.code, "retryable": semantics.retryable }), &row[1]);
    }
    check.finish(30_000);
}

#[test]
fn redacts_secrets_like_the_original() {
    let recorded = vectors("kit-text");
    let mut check = Check::default();
    for row in list(&recorded["redactions"]) {
        let text = row[0].as_str().unwrap();
        check.same(text, json!(redact_secrets(text)), &row[1]);
    }
    check.finish(1500);
}

#[test]
fn words_runtime_limits_like_the_original() {
    let recorded = vectors("kit-text");
    let mut check = Check::default();
    for row in list(&recorded["timeouts"]) {
        let [engine, enabled, action, locale, text] = list(row) else { panic!() };
        let action = match action.as_str().unwrap() {
            "status" => RuntimeTimeoutAction::Status,
            "on" => RuntimeTimeoutAction::On,
            _ => RuntimeTimeoutAction::Off,
        };
        let words = render_runtime_timeout_message(read(engine), enabled.as_bool().unwrap(), action, read(locale));
        check.same(&format!("{engine} {enabled} {action:?}"), json!(words), &recorded["texts"][text.as_u64().unwrap() as usize]);
    }
    check.finish(180);
}

#[test]
fn small_functions_match_the_original() {
    let recorded = vectors("kit-text");
    let mut check = Check::default();
    for row in list(&recorded["literalOutputs"]) {
        let text = row[0].as_str().unwrap();
        let carries = |text: &str| text.contains("[keep]") || re!(r"^\[send:").test(text) || text.contains("````` ");
        check.same(text, json!(literal_command_output(text, Some(&carries), || "fallback".to_owned())), &row[1]);
        check.same(text, json!(literal_command_output(text, None, || "fallback".to_owned())), &row[2]);
    }
    for row in list(&recorded["activities"]) {
        let event = codex_subagent_activity(&row[0]).map(|event| serde_json::to_value(event).unwrap());
        check.same("activity", json!(event), &row[1]);
    }
    for row in list(&recorded["modelIds"]) {
        let id = row[0].as_str().unwrap();
        check.same(id, json!(is_valid_opencode_model_id(id)), &row[1]);
        let parsed = parse_opencode_model_id(id).map(|(provider, model)| json!({ "provider": provider, "modelId": model }));
        check.same(id, json!(parsed), &row[2]);
    }
    for row in list(&recorded["capabilities"]) {
        let model = row[0].as_str();
        check.same("max effort", json!(known_codex_model_max_effort(model)), &row[1]);
        for (effort, expected) in ["off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"].iter().zip(list(&row[2])) {
            let effort: Effort = read(&json!(effort));
            let actual = json!([known_codex_model_supports_effort(model, effort), is_extended_codex_effort(Some(effort))]);
            check.same(&format!("{model:?} {effort:?}"), actual, expected);
        }
    }
    for row in list(&recorded["instructions"]) {
        let block = render_private_turn_instructions(row[0].as_str());
        check.same("instructions", json!(block), &row[1]);
        let expected = block.map_or("text".to_owned(), |block| format!("{block}\n\ntext"));
        assert_eq!(prepend_private_turn_instructions("text", row[0].as_str()), expected);
        assert_eq!(without_private_instructions(&expected), "text");
        assert_eq!(without_private_instructions(&format!("<private_bridge_instructions>\nrule\n</private_bridge_instructions>\n\n{expected}")), "text");
    }
    for row in list(&recorded["workspaceCases"]) {
        let extras: Option<Vec<String>> = read(&row[1]);
        match acp_extra_workspaces(&row[0], &extras.unwrap_or_default()) {
            Ok(fields) => check.same("workspaces", Value::Object(fields), &row[2]),
            Err(error) => check.same("workspaces", json!([error.name(), error.message()]), &row[3]),
        }
    }
    for row in list(&recorded["replays"]) {
        let mut replay = AcpHistoryReplay::new("s", || JsError::new("overflow"));
        list(&row[0]).iter().for_each(|update| replay.add(update));
        check.same("replay", json!(replay.digest().unwrap()), &row[1]);
    }
    check.finish(200);
}

#[test]
fn env_files_are_read_like_the_original() {
    let recorded = vectors("kit-text");
    let mut check = Check::default();
    for row in list(&recorded["envs"]) {
        let content = row[0].as_str().unwrap();
        check.same(content, json!(parse_core_env_file(content).iter().collect::<Vec<_>>()), &row[1]);
        let mut dropped = Vec::new();
        check.same(content, json!(parse_core_env_extras(content, Some(&mut dropped)).iter().collect::<Vec<_>>()), &row[2]);
        check.same(content, json!(dropped), &row[3]);
    }
    check.finish(700);
}

/// `{ repeat, count, first }` stands for a long string.
fn expand(value: &Value) -> Value {
    match value {
        Value::Object(object) if object.contains_key("repeat") => {
            let count = object["count"].as_u64().unwrap() as usize;
            let (repeat, first) = (object["repeat"].as_str().unwrap(), object["first"].as_str().unwrap());
            json!(format!("{first}{}", repeat.repeat(count - 1)))
        }
        Value::Object(object) => object.iter().map(|(key, value)| (key.clone(), expand(value))).collect(),
        Value::Array(items) => items.iter().map(expand).collect(),
        value => value.clone(),
    }
}

#[test]
fn artifact_calls_are_checked_like_the_original() {
    let recorded = vectors("kit-text");
    let mut check = Check::default();
    for (index, row) in list(&recorded["artifacts"]).iter().enumerate() {
        let [name, args, valid, lengths] = list(row) else { panic!() };
        let args = expand(args);
        let call = parse_background_artifact_call(name.as_str().unwrap(), &args, "call");
        check.same(&format!("artifact {index}"), json!(call.is_some()), valid);
        let paths = call.map(|call| background_artifact_paths(&[call]).iter().map(|path| path.encode_utf16().count()).collect::<Vec<_>>());
        check.same(&format!("artifact paths {index}"), json!(paths), lengths);
    }
    check.finish(40);
}

#[test]
fn process_lists_are_read_like_the_original() {
    let recorded = vectors("kit-text");
    let mut check = Check::default();
    for row in list(&recorded["etimes"]) {
        check.same("etime", json!(parse_etime_seconds(row[0].as_str().unwrap())), &row[1]);
    }
    for row in list(&recorded["groups"]) {
        let found = parse_instance_process_group(row[0].as_str().unwrap(), row[1].as_u64().unwrap() as u32);
        let found: Vec<Value> = found
            .into_iter()
            .map(|row| json!({ "pid": row.pid, "ppid": row.ppid, "rssMb": row.rss_mb, "etime": row.etime, "command": row.command, "role": row.role.as_str() }))
            .collect();
        check.same(row[0].as_str().unwrap(), json!(found), &row[2]);
    }
    check.finish(150);
}
