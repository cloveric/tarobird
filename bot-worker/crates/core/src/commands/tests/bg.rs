//! `/bg` with a scripted process group: replays the `bg` part of
//! `bot-worker/vectors/commands-process.json`.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::Locale;
use tb_engine_kit::background_processes::{InstanceGroupProcess, KillOutcome, ProcessRole};
use tb_js::promise::LocalFuture;
use tb_js::{Res, Value, json};
use tb_locale::normalize_locale;

use super::{local, same, text};
use crate::commands::bg::{ProcessGroup, answer};

struct ScriptedGroup {
    /// `{ list, outcome, orphans }`
    script: Value,
    calls: RefCell<Vec<Value>>,
}

fn process(value: &Value) -> InstanceGroupProcess {
    let number = |name: &str| value[name].as_u64().unwrap();
    InstanceGroupProcess {
        pid: number("pid") as u32,
        ppid: number("ppid") as u32,
        rss_mb: number("rssMb"),
        etime: text(&value["etime"]).to_owned(),
        command: text(&value["command"]).to_owned(),
        role: match text(&value["role"]) {
            "engine" => ProcessRole::Engine,
            "child" => ProcessRole::Child,
            _ => ProcessRole::Orphan,
        },
    }
}

impl ProcessGroup for ScriptedGroup {
    fn list(&self) -> LocalFuture<'static, Res<Option<Vec<InstanceGroupProcess>>>> {
        self.calls.borrow_mut().push(json!(["list"]));
        let list = self.script["list"].as_array().map(|list| list.iter().map(process).collect());
        Box::pin(async move { Ok(list) })
    }
    fn kill(&self, pid: u32) -> LocalFuture<'static, Res<KillOutcome>> {
        self.calls.borrow_mut().push(json!(["kill", pid]));
        let outcome = match text(&self.script["outcome"]) {
            "killed" => KillOutcome::Killed,
            "not-in-group" => KillOutcome::NotInGroup,
            "is-service" => KillOutcome::IsService,
            _ => KillOutcome::Unsupported,
        };
        Box::pin(async move { Ok(outcome) })
    }
    fn kill_orphans(&self) -> LocalFuture<'static, Res<Option<Vec<u32>>>> {
        self.calls.borrow_mut().push(json!(["orphans"]));
        let orphans = self.script["orphans"].as_array().map(|pids| pids.iter().map(|pid| pid.as_u64().unwrap() as u32).collect());
        Box::pin(async move { Ok(orphans) })
    }
}

#[test]
fn process_commands_answer_the_same() {
    let all: Value = json::parse(include_str!("../../../../../vectors/commands-process.json")).unwrap();
    local(async {
        let mut rows = Vec::new();
        for row in all["bg"].as_array().unwrap() {
            let group = Rc::new(ScriptedGroup { script: all["groups"][row["group"].as_u64().unwrap() as usize].clone(), calls: RefCell::default() });
            let locale = normalize_locale(row["locale"].as_str(), Locale::Zh);
            let got = answer(text(&row["text"]), locale, group.clone()).await.unwrap();
            let calls = group.calls.take();
            rows.push((format!("{} {}", row["text"], row["group"]), json!([got, calls]), json!([row["answer"], row["calls"]])));
        }
        same("/bg", rows);
    });
}
