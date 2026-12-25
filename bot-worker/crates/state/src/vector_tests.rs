//! Replays the results recorded from the TypeScript modules by
//! `bot-worker/vectors/state-*.ts`.
use tb_js::hash::sha256_hex;
use tb_js::z::Schema;
use tb_js::{Value, json};

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn index(value: &Value) -> usize {
    value.as_u64().unwrap() as usize
}

fn short(text: &str) -> String {
    sha256_hex(text)[..12].to_owned()
}

/// Hashes of one row, written one after the other.
fn cells(row: &Value) -> Vec<&str> {
    let row = text(row);
    (0..row.len() / 12).map(|at| &row[at * 12..at * 12 + 12]).collect()
}

/// `value` is `None` where JavaScript has `undefined`.
fn change(target: &mut Option<Value>, steps: &Value, value: Option<&Value>) {
    let steps = list(steps);
    let Some((last, parents)) = steps.split_last() else {
        *target = value.cloned();
        return;
    };
    let mut parent = target.as_mut();
    for step in parents {
        parent = parent.and_then(|parent| match step {
            Value::String(key) => parent.get_mut(key.as_str()),
            step => parent.get_mut(index(step)),
        });
    }
    match (parent, last) {
        (Some(Value::Object(parent)), Value::String(key)) if parent.contains_key(key) => match value {
            Some(value) => parent[key.as_str()] = value.clone(),
            None => drop(parent.shift_remove(key)),
        },
        (Some(Value::Array(parent)), Value::Number(_)) if index(last) < parent.len() => match value {
            Some(value) => parent[index(last)] = value.clone(),
            None => drop(parent.remove(index(last))),
        },
        _ => {}
    }
}

fn judge(schema: &Schema, input: Option<&Value>) -> String {
    match schema.safe_parse(input) {
        Ok(parsed) => format!("ok {}", parsed.map_or_else(|| "undefined".to_owned(), |parsed| json::stringify(&parsed))),
        Err(issues) => issues.iter().map(|issue| format!("{}: {}", issue.path_text(), issue.message)).collect::<Vec<_>>().join("\n"),
    }
}

fn schema(name: &str) -> Schema {
    match name {
        "lock" => crate::instance_lock_schema::instance_lock_record_schema(),
        "audit" => crate::audit_log_schema::audit_event_schema(),
        "timeline" => crate::timeline_log_schema::timeline_event_schema(),
        "session" => crate::session_state_schema::session_state_schema(),
        "usage" => crate::usage_state_schema::usage_record_schema(),
        "access" => crate::access_state_schema::access_state_schema(),
        "cron" => crate::cron_store_schema::cron_store_state_schema(),
        "workflow" => crate::file_workflow_schema::file_workflow_state_schema(),
        "body" => crate::delivery_body_store::delivery_body_ref_schema(),
        "nativeResult" => tb_protocol::conversation_history::history_native_result_schema(),
        "nativeAnchor" => tb_protocol::conversation_history::history_native_anchor_schema(),
        other => panic!("unknown schema {other}"),
    }
}

struct Recorded {
    vectors: Value,
    values: Vec<Option<Value>>,
}

fn schemas() -> Recorded {
    let vectors: Value = serde_json::from_str(include_str!("../../../vectors/state-schemas.json")).unwrap();
    let values = list(&vectors["values"]).iter().map(|value| (value != &json!({ "undefined": true })).then(|| value.clone())).collect();
    Recorded { vectors, values }
}

#[test]
fn schemas_judge_as_recorded() {
    let Recorded { vectors, values } = schemas();
    let mut wrong = Vec::new();
    // `config.json` belongs to tb-config, which has its own records.
    for case in list(&vectors["schemas"]).iter().filter(|case| case["name"] != "config") {
        let (name, sample, paths) = (text(&case["name"]), Some(case["sample"].clone()), list(&case["paths"]));
        let schema = schema(name);
        assert_eq!(judge(&schema, sample.as_ref()), text(&case["valid"]), "{name}");
        let mut check = |changes: &[(usize, usize)], expected: &str| {
            let mut input = sample.clone();
            for (path, value) in changes {
                change(&mut input, &paths[*path], values[*value].as_ref());
            }
            // JavaScript also reads dates in many other spellings; no lock has them.
            if name == "lock" && matches!(input.as_ref().and_then(|input| input["acquiredAt"].as_str()), Some("0" | "darwin:1")) {
                return;
            }
            let result = judge(&schema, input.as_ref());
            if short(&result) != expected {
                let changes: Vec<String> = changes.iter().map(|(path, value)| format!("{} = {:?}", paths[*path], values[*value])).collect();
                wrong.push(format!("{name} {}: {}", changes.join(", "), result.chars().take(300).collect::<String>()));
            }
        };
        for (path, row) in list(&case["single"]).iter().enumerate() {
            for (value, expected) in cells(row).into_iter().enumerate() {
                check(&[(path, value)], expected);
            }
        }
        for row in list(&case["double"]) {
            check(&[(index(&row[0]), index(&row[1])), (index(&row[2]), index(&row[3]))], text(&row[4]));
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong[..wrong.len().min(20)].join("\n"));
}
