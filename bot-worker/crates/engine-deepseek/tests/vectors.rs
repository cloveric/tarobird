//! Replays what the TypeScript modules returned (`vectors/deepseek.json`).
use std::sync::OnceLock;

use serde_json::{Value, json};
use tb_config::deepseek_models::{decode_deep_seek_model, encode_deep_seek_model, find_deep_seek_model, parse_deep_seek_model_catalog};
use tb_engine_deepseek::deepseek_assistant_stream::DeepSeekAssistantStream;
use tb_engine_deepseek::deepseek_goal_usage::deepseek_goal_usage_schema;
use tb_engine_deepseek::deepseek_harness_failure::{FailureEvidence, FailureOrigin, run_failure, run_failure_details};
use tb_engine_deepseek::deepseek_office_fonts::{create_deep_seek_office_font_patch, deep_seek_office_tool_timeout};
use tb_engine_deepseek::deepseek_parent_guard::deepseek_parent_guard_environment;
use tb_engine_kit::Env;
use tb_engine_kit::deepseek_account_quota::{normalize_balance_decimal, parse_deepseek_account_balance};
use tb_js::{JsError, obj};

fn recorded(section: &str) -> &'static [Value] {
    static RECORDED: OnceLock<Value> = OnceLock::new();
    let all = RECORDED.get_or_init(|| serde_json::from_str(include_str!("../../../vectors/deepseek.json")).unwrap());
    all[section].as_array().unwrap()
}

/// `{ value }` or `{ error }`, as the generator writes them.
fn outcome(result: Result<Value, JsError>) -> Value {
    match result {
        Ok(value) => json!({ "value": value }),
        Err(error) if error.is("ZodError") => json!({ "error": "ZodError" }),
        Err(error) => json!({ "error": error.message() }),
    }
}

fn expected(row: &Value) -> Value {
    match row.get("error") {
        Some(error) => json!({ "error": error }),
        None => json!({ "value": row["value"] }),
    }
}

#[test]
fn model_ids() {
    for row in recorded("encode") {
        let encoded = encode_deep_seek_model(row["provider"].as_str().unwrap(), row["model"].as_str().unwrap());
        assert_eq!(outcome(encoded.map(Value::from)), expected(row), "{row}");
    }
    for row in recorded("decode") {
        let decoded = decode_deep_seek_model(row["value"].as_str().unwrap());
        let shown = decoded.map_or(Value::Null, |(provider, model)| json!({ "provider": provider, "modelId": model }));
        assert_eq!(shown, row["result"], "{row}");
    }
}

#[test]
fn model_catalogs() {
    for row in recorded("catalog") {
        let value = match row["value"].get("oversized").and_then(Value::as_str) {
            None => row["value"].clone(),
            Some("groups") => json!({ "groups": vec![json!({ "id": "p", "models": [] }); 257], "failures": [], "routableProviders": ["p"] }),
            Some(_) => {
                let models: Vec<_> = (0..4097).map(|index| json!({ "id": format!("m{index}") })).collect();
                json!({ "groups": [{ "id": "p", "models": models }], "failures": [], "routableProviders": ["p"] })
            }
        };
        let catalog = parse_deep_seek_model_catalog(&value);
        let models: Vec<_> = catalog.models.iter().map(|model| model.to_value()).collect();
        let shown = obj! {
            "status": catalog.status.as_str(), "models": models,
            "failureReason" ?: catalog.failure_reason.map(|reason| reason.as_str()),
            "defaultModel" ?: catalog.default_model, "defaultEffort" ?: catalog.default_effort,
        };
        assert_eq!(shown, row["result"], "{}", row["value"]);
    }
}

#[test]
fn model_lookup() {
    let choices = recorded("choices");
    for row in recorded("find") {
        let found = find_deep_seek_model(choices, row["value"].as_str().unwrap());
        assert_eq!(found.map_or(Value::Null, |choice| choice["id"].clone()), row["id"], "{row}");
    }
}

#[test]
fn account_balances() {
    for row in recorded("balances") {
        assert_eq!(json!(normalize_balance_decimal(row["value"].as_str().unwrap())), row["result"], "{row}");
    }
    for row in recorded("quota") {
        let input = Some(&row["outcome"]).filter(|input| input.as_str() != Some("undefined"));
        let parsed = parse_deepseek_account_balance(input, 1_766_600_000_123, row["hasApiKey"].as_bool().unwrap());
        assert_eq!(outcome(parsed), expected(row), "{row}");
    }
}

#[test]
fn assistant_streams() {
    for script in recorded("stream") {
        let mut stream = DeepSeekAssistantStream::default();
        for step in script.as_array().unwrap() {
            let result = if step["op"] == "replace" { stream.replace(&step["input"]) } else { stream.accept(&step["input"]) };
            let shown = result.map(|prefix| {
                prefix.map_or(Value::Null, |prefix| {
                    json!({
                        "attemptId": &*prefix.attempt_id, "startedAfterSeq": prefix.started_after_seq, "turn": prefix.turn, "step": prefix.step,
                        "text": &*prefix.text.text(), "reasoning": &*prefix.reasoning.text(),
                    })
                })
            });
            assert_eq!(outcome(shown), expected(step), "{step}");
        }
    }
}

#[test]
fn run_failures() {
    let origins = [FailureOrigin::TurnEnd, FailureOrigin::ReplyStream, FailureOrigin::AgentError, FailureOrigin::ResultDelivery, FailureOrigin::PromptRpc];
    for row in recorded("failures") {
        let origin = *origins.iter().find(|origin| origin.as_str() == row["origin"]).unwrap();
        let given = |key: &str| Some(&row[key]).filter(|value| !value.is_null());
        let evidence = FailureEvidence { code: given("code"), http_status: given("httpStatus"), cause: None };
        let failure = run_failure(row["message"].as_str().unwrap(), origin, row["status"].as_str().unwrap(), evidence);
        let details = run_failure_details(&failure).unwrap();
        let shown = json!({ "message": failure.message(), "status": details.status, "code": failure.code(), "httpStatus": details.http_status });
        assert_eq!(shown, row["result"], "{row}");
    }
}

#[test]
fn goal_usage_views() {
    for row in recorded("usages") {
        assert_eq!(deepseek_goal_usage_schema().accepts(&row["value"]), row["ok"], "{row}");
    }
}

#[test]
fn guard_environments() {
    for row in recorded("guard") {
        let mut env = Env::default();
        for (key, value) in row["env"].as_object().unwrap() {
            env.set(key, value.as_str().unwrap());
        }
        let guarded = deepseek_parent_guard_environment(&env);
        let shown: Vec<_> = guarded.iter().map(|(key, value)| json!([key, if key == "TAROCUB_DSH_PARENT_PID" { "pid" } else { value }])).collect();
        assert_eq!(json!(shown), row["result"], "{row}");
        assert_eq!(guarded.get("TAROCUB_DSH_PARENT_PID"), Some(std::process::id().to_string().as_str()));
    }
}

/// What a dump of the harness never contains and the port handles differently:
/// comments and blank lines are not kept, and rare notations are an error.
fn beyond_a_dump(source: &str) -> bool {
    ["%YAML", "\n...", "{a, b", "[a: b", "[? a", "- ? x", "!!binary", "!!timestamp", "!!set", "!!omap", "!<"].iter().any(|notation| source.contains(notation))
}

fn without_comments(outcome: &Value) -> String {
    let text = outcome["value"].as_str().unwrap_or_default();
    let lines = text.lines().map(|line| line.split_once(" #").map_or(line, |(line, _)| line).trim_end());
    lines.filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n")
}

#[test]
fn office_configurations() {
    let roots =
        ["/System/Library/Fonts", "/Library/Fonts", "/Users/example/Library/Fonts", "/System/Library/AssetsV2/com_apple_MobileAsset_Font7"].map(str::to_owned);
    let (mut exact, mut wrong) = (0, Vec::new());
    for row in recorded("office") {
        let source = row["source"].as_str().unwrap();
        let patch = outcome(create_deep_seek_office_font_patch(source, &roots).map(Value::from));
        let timeout = outcome(deep_seek_office_tool_timeout(source).map(|timeout| json!(timeout)));
        if patch == expected(&row["patch"]) && timeout == expected(&row["timeout"]) {
            exact += 1;
            continue;
        }
        let layout = ["# ", "\n    \n", "\n      \n", "\n\n"].iter().any(|mark| source.contains(mark));
        let same = timeout == expected(&row["timeout"]) && without_comments(&patch) == without_comments(&row["patch"]);
        if !(layout && same || beyond_a_dump(source) && patch["error"] == "Invalid DeepSeek config inspection") {
            wrong.push(format!("{source}\n  expected {} {}\n  got      {patch} {timeout}\n", row["patch"], row["timeout"]));
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
    assert!(exact >= 1090, "{exact} exact");
}
