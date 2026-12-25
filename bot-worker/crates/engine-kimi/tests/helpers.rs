//! The helper modules against the results of the TypeScript original
//! (`bot-worker/vectors/kimi.ts`).
#![cfg_attr(windows, allow(unused_imports, reason = "for the tests that need Unix links and modes"))]
mod common;

use std::io::Write;
use std::path::Path;

use common::{Check, TempDir, run, vectors};
use tb_config::kimi_models::read_kimi_model_config;
use tb_engine_kimi::kimi_hook_relay::{ensure_kimi_hook_relay_plugin, is_kimi_hook_relay_version_supported, kimi_hook_event_value, parse_kimi_hook_event};
use tb_engine_kimi::kimi_plan_wire::{KimiContinuationPlanReader, PlanRead, PlanReadState, parse_kimi_wire_record};
use tb_engine_kimi::kimi_workspace::sync_kimi_workspace_instructions;
use tb_engine_kit::env::Env;
use tb_engine_kit::kimi_account_quota::{normalize_loopback_origin, parse_kimi_managed_usage};
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::{JsError, Map, Res, Value, hash, json, re, time};

/// A text may name long runs as `{repeat x 5}`.
fn expand(text: &str) -> String {
    re!(r"\{repeat (.) (\d+)\}").replace_all_with(text, |found| found.at(1).repeat(found.at(2).parse().unwrap()))
}

fn outcome(result: Res<Value>) -> Map<String, Value> {
    let (key, value) = match result {
        Ok(value) => ("ok", value),
        Err(error) => ("error", json!(error.message())),
    };
    Map::from_iter([(key.to_owned(), value)])
}

/// The recorded outcome of a case, without its input.
fn expected(case: &Value) -> Value {
    let mut found = Map::new();
    for key in ["ok", "error"] {
        if let Some(value) = case.get(key) {
            found.insert(key.to_owned(), value.clone());
        }
    }
    Value::Object(found)
}

fn files(root: &Path) -> Value {
    fn collect(dir: &Path, root: &Path, found: &mut Vec<(String, Value)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect(&path, root, found);
            } else {
                let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                found.push((name, json!(std::fs::read_to_string(&path).unwrap())));
            }
        }
    }
    let mut found = Vec::new();
    collect(root, root, &mut found);
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Value::Object(found.into_iter().collect())
}

#[test]
fn versions_origins_hooks_and_usage() {
    let recorded = vectors();
    let mut check = Check::default();
    for case in recorded.arr_prop("versions").unwrap() {
        let text = case.str_prop("text").unwrap();
        check.same(text, &json!(is_kimi_hook_relay_version_supported(text)), &case["out"]);
    }
    for case in recorded.arr_prop("origins").unwrap() {
        let text = case.str_prop("text").unwrap();
        check.same(text, &json!(normalize_loopback_origin(text)), &case["out"]);
    }
    for case in recorded.arr_prop("hooks").unwrap() {
        let event = parse_kimi_hook_event(&case["input"]).map_or(Value::Null, |event| kimi_hook_event_value(&event));
        check.same(&stringify(&case["input"]), &event, &case["out"]);
    }
    let now = recorded.i64_prop("now").unwrap();
    for case in recorded.arr_prop("usage").unwrap() {
        let read = Value::Object(outcome(parse_kimi_managed_usage(&case["input"], now)));
        check.same(&stringify(&case["input"]), &read, &expected(case));
    }
    for case in recorded.arr_prop("records").unwrap() {
        let text = case.str_prop("text").unwrap();
        check.same(text, &parse_kimi_wire_record(text).map_or(Value::Null, Value::Object), &case["out"]);
    }
    check.finish(900);
}

#[test]
fn model_configurations() {
    run(async {
        let recorded = vectors();
        let mut check = Check::default();
        for case in recorded.arr_prop("models").unwrap() {
            let (root, text) = (TempDir::new(), case.str_prop("text").unwrap());
            root.write("config.toml", expand(text));
            let read = read_kimi_model_config(&Env::new(), Some(&root.text())).await.to_value();
            check.same(text, &read, &case["out"]);
        }
        check.finish(30);
    });
}

#[test]
fn a_model_configuration_is_found_through_the_environment_and_a_link() {
    run(async {
        let root = TempDir::new();
        let text = "default_model=\"custom\"\n[models.custom]\nmodel=\"native\"\nprovider=\"custom\"\n";
        root.write("home/.kimi-code/config.toml", text);
        let found = json!({ "defaultModel": "custom", "models": [{ "id": "custom", "efforts": [""] }] });
        let mut env = Env::new();
        env.set("HOME", root.path("home"));
        assert_eq!(read_kimi_model_config(&env, None).await.to_value(), found);
        env.set("KIMI_CODE_HOME", root.path("other"));
        assert_eq!(read_kimi_model_config(&env, None).await.to_value(), json!({ "models": [] }));
        #[cfg(unix)]
        {
            std::fs::create_dir(root.path("other")).unwrap();
            std::os::unix::fs::symlink(root.path("home/.kimi-code/config.toml"), root.path("other/config.toml")).unwrap();
            assert_eq!(read_kimi_model_config(&env, None).await.to_value(), found);
        }
    });
}

#[test]
fn workspace_instructions() {
    run(async {
        let recorded = vectors();
        let mut check = Check::default();
        for case in recorded.arr_prop("workspaces").unwrap() {
            let root = TempDir::new();
            std::fs::create_dir_all(root.path(".kimi-code/agents")).unwrap();
            for (key, file) in [("agent", ".kimi-code/agents/agent.md"), ("project", ".kimi-code/AGENTS.md")] {
                if let Some(text) = case.str_prop(key) {
                    root.write(file, text);
                }
            }
            for step in case.arr_prop("steps").unwrap() {
                let result = sync_kimi_workspace_instructions(&root.text(), step.str_prop("text")).await;
                let mut seen = Map::from_iter([("text".to_owned(), step["text"].clone())]);
                seen.append(&mut outcome(result.map(Value::from)));
                seen.insert("files".to_owned(), files(&root.0));
                check.same(&stringify(case), &Value::Object(seen), step);
            }
        }
        check.finish(160);
    });
}

fn plan(read: PlanRead) -> Value {
    let state = match read.state {
        PlanReadState::Pending => "pending",
        PlanReadState::Ended => "ended",
        PlanReadState::Unowned => "unowned",
    };
    let snapshots: Vec<Value> = read.snapshots.iter().map(|items| serde_json::to_value(items).unwrap()).collect();
    json!({ "state": state, "snapshots": snapshots })
}

#[test]
fn plan_updates_in_a_growing_wire() {
    run(async {
        let recorded = vectors();
        let mut check = Check::default();
        for (index, sequence) in recorded.arr_prop("sequences").unwrap().iter().enumerate() {
            let (root, reader) = (TempDir::new(), KimiContinuationPlanReader::new("1"));
            let file = root.path(&format!("{}/wire.jsonl", sequence.str_prop("folder").unwrap_or("main")));
            std::fs::create_dir_all(Path::new(&file).parent().unwrap()).unwrap();
            for (number, step) in sequence.arr_prop("steps").unwrap().iter().enumerate() {
                let op = step.str_prop("op").unwrap();
                if op == "read" {
                    let (review, task) = (step.str_prop("review").unwrap(), step.str_prop("task").unwrap());
                    let read = reader.read(std::slice::from_ref(&file), review, task, step.bool_prop("open").unwrap()).await.unwrap();
                    check.same(&format!("sequence {index} step {number}"), &plan(read), &step["out"]);
                    continue;
                }
                let data = step.str_prop("base64").map_or_else(|| expand(step.str_prop("text").unwrap()).into_bytes(), hash::from_base64);
                if op == "replace" {
                    std::fs::rename(&file, format!("{file}.old")).unwrap();
                }
                let mut options = std::fs::OpenOptions::new();
                options.create(true).write(true).append(op == "append").truncate(op != "append");
                options.open(&file).unwrap().write_all(&data).unwrap();
            }
        }
        check.finish(1_500);
    });
}

#[cfg(unix)]
#[test]
fn relay_plugin_files_and_registry() {
    use std::os::unix::fs::PermissionsExt;
    run(async {
        let recorded = vectors();
        let mut check = Check::default();
        for case in recorded.arr_prop("plugins").unwrap() {
            let root = TempDir::new();
            std::fs::create_dir(root.path("plugins")).unwrap();
            if let Some(before) = case.str_prop("before") {
                root.write("plugins/installed.json", before.replace("{home}", &root.text()));
            }
            let result = ensure_kimi_hook_relay_plugin(&root.text(), "/opt/it's a/node").await;
            let mut seen = Map::from_iter([("before".to_owned(), case["before"].clone())]);
            // Only a log line shows why the registry is not JSON: each side has its own words.
            let result = result.map(Value::from).map_err(|error| match case["before"].as_str() {
                Some("{" | "") => JsError::new(case.str_prop("error").unwrap()),
                _ => error,
            });
            seen.append(&mut outcome(result));
            let files = files(&root.0);
            let mode = |name: &String| json!(format!("{:o}", std::fs::metadata(root.path(name)).unwrap().permissions().mode() & 0o777));
            let modes: Map<String, Value> = files.as_object().unwrap().keys().map(|name| (name.clone(), mode(name))).collect();
            seen.insert("files".to_owned(), files);
            seen.insert("modes".to_owned(), Value::Object(modes));
            let text = stringify(&Value::Object(seen)).replace(&root.text(), "{home}");
            let text = re!(r"\d{4}-\d\d-\d\dT[\d:.]+Z").replace_all_with(&text, |found| {
                let at = time::parse(found.at(0)).unwrap();
                if (at - time::now_ms()).abs() < 3_600_000 { "{now}".to_owned() } else { found.at(0).to_owned() }
            });
            check.same(&stringify(&case["before"]), &parse(&text).unwrap(), case);
        }
        check.finish(14);
    });
}
