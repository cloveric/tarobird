#![allow(dead_code, reason = "every test file uses a part of it")]
use std::path::PathBuf;

use tb_core_api::Card;
use tb_engine_api::{EngineStreamEvent, ScopedEvent};
use tb_js::json::{Map, Value, ValueExt, json, parse, stringify};
use tb_js::{hash, time};

/// Recorded results of `bot-worker/vectors/<name>.ts`. `CARDS_VECTORS` names
/// another file, for a longer comparison than the recorded one.
pub fn vectors(name: &str) -> Value {
    let file = std::env::var("CARDS_VECTORS").unwrap_or_else(|_| format!("{}/../../vectors/{name}.json", env!("CARGO_MANIFEST_DIR")));
    parse(&std::fs::read_to_string(file).expect("recorded results")).expect("JSON")
}

/// `digest` of the generator; the text itself with `CARDS_FULL=1`.
pub fn digest(text: &str) -> String {
    if std::env::var("CARDS_FULL").is_ok_and(|full| full == "1") { text.to_owned() } else { hash::sha256_hex(text)[..10].to_owned() }
}

/// Panics with the first difference instead of two whole texts.
#[track_caller]
pub fn same(actual: &str, expected: &str, context: impl std::fmt::Display) {
    if actual == expected {
        return;
    }
    let at = actual.chars().zip(expected.chars()).take_while(|(a, b)| a == b).count();
    let part = |text: &str| text.chars().skip(at.saturating_sub(160)).take(500).collect::<String>();
    panic!("{context}\n  at {at}\n  actual   …{}\n  expected …{}", part(actual), part(expected));
}

pub fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(sorted).collect(),
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().map(|(key, value)| (key.clone(), sorted(value))).collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(entries.into_iter().collect::<Map<_, _>>())
        }
        other => other.clone(),
    }
}

/// The recorded results have one fixed current time; every later moment here
/// stands for it.
pub fn at_recorded_time(value: &mut Value, started: i64, recorded: i64) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(|item| at_recorded_time(item, started, recorded)),
        Value::Object(map) => map.values_mut().for_each(|item| at_recorded_time(item, started, recorded)),
        Value::Number(number) if number.as_f64().is_some_and(|number| (started as f64..=time::now_ms() as f64).contains(&number)) => *value = json!(recorded),
        _ => {}
    }
}

/// The card as the original builds it: the body and `appRun`.
pub fn card_text(card: &Card, started: i64, recorded: i64) -> String {
    let run = card.run.as_ref().map(|run| {
        let mut map = Map::new();
        map.insert("summary".into(), json!(run.summary));
        if run.goal_turn_ended {
            map.insert("goalTurnEnded".into(), true.into());
        }
        if let Some(outcome) = &run.run_outcome {
            let mut value = json!({ "reason": outcome.reason });
            if let Some(limit) = outcome.limit_minutes {
                value["limitMinutes"] = json!(limit);
            }
            map.insert("runOutcome".into(), value);
        }
        if run.background {
            map.insert("background".into(), true.into());
        }
        map.insert("entries".into(), json!(run.entries));
        let mut run = sorted(&Value::Object(map));
        at_recorded_time(&mut run, started, recorded);
        run
    });
    format!("{}\n{}", stringify(&card.body), run.map_or("undefined".to_owned(), |run| stringify(&run)))
}

pub fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.str_prop(key).unwrap_or_else(|| panic!("{key} in {}", stringify(value).chars().take(200).collect::<String>()))
}

pub fn locale(value: &Value) -> tb_engine_api::Locale {
    tb_engine_api::Locale::from_name(text(value, "locale")).expect("locale")
}

/// An adapter says explicitly what the original leaves out: thoughts and
/// progress continue unless `delta` is false.
pub fn event(value: &Value) -> EngineStreamEvent {
    fn complete(event: &mut Value) {
        if matches!(event.str_prop("type"), Some("thinking" | "tool_progress")) && event.prop("delta").is_none() {
            event["delta"] = json!(true);
        }
    }
    let mut value = value.clone();
    complete(&mut value);
    if let Some(inner) = value.get_mut("event") {
        complete(inner);
    }
    // `Option<Value>` reads a JSON null as missing; an adapter passes it on.
    let null = |value: &Value| value.prop("toolInput").is_some_and(Value::is_null).then_some(Value::Null);
    let (outer, inner) = (null(&value), value.prop("event").and_then(null));
    let mut event = serde_json::from_value(value.clone()).unwrap_or_else(|error| panic!("{error}: {}", stringify(&value)));
    match &mut event {
        EngineStreamEvent::ToolUse(tool) | EngineStreamEvent::PermissionRequest(tool) => tool.tool_input = tool.tool_input.take().or(outer),
        EngineStreamEvent::Scoped(scoped) => {
            if let ScopedEvent::ToolUse(tool) | ScopedEvent::PermissionRequest(tool) = &mut scoped.event {
                tool.tool_input = tool.tool_input.take().or(inner);
            }
        }
        _ => {}
    }
    event
}

/// A single-threaded runtime with the real clock.
pub fn run(work: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    tokio::task::LocalSet::new().block_on(&runtime, work);
}

/// A single-threaded runtime whose clock moves only when the test says so.
pub fn paused(work: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().expect("runtime");
    tokio::task::LocalSet::new().block_on(&runtime, work);
}

/// Lets every task that can run do so, then moves the clock.
pub async fn advance(ms: u64) {
    settle().await;
    tokio::time::advance(std::time::Duration::from_millis(ms)).await;
    settle().await;
}

pub async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

/// Runs the test `name` again in a process with this environment.
pub fn in_child(name: &str, env: &[(&str, &str)], run: impl FnOnce()) {
    if std::env::var("CARDS_CHILD").is_ok() {
        return run();
    }
    let program = std::env::current_exe().expect("this test");
    let status =
        std::process::Command::new(program).args([name, "--exact", "--nocapture"]).envs(env.iter().copied()).env("CARDS_CHILD", "1").status().expect("child");
    assert!(status.success(), "{name}");
}

/// A temporary folder, removed at the end.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new() -> Self {
        let folder = std::env::temp_dir().join(format!("tb-cards-{}", hash::uuid()));
        std::fs::create_dir(&folder).expect("folder");
        Self(folder)
    }

    pub fn path(&self) -> &str {
        self.0.to_str().expect("path")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
