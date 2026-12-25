//! Replays `bot-worker/vectors/commands-run.json`: whole commands, recorded
//! from the TypeScript by `commands-run.ts`. Everything outside the state
//! folder is scripted on both sides.
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::rc::Rc;

use tb_core_api::ActiveRun;
use tb_engine_kit::Env;
use tb_js::Res;
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::time::{iso, now_ms};
use tb_js::{Map, Value, json, re};
use tb_locale::normalize_locale;
use tb_media::platform_policy::{GroupModeRequest, PlatformPolicy, set_platform_policy};
use tb_state::cron_timezone::resolve_default_cron_timezone;

use super::scripted::{Script, message};
use super::{TempDir, local, text};
use crate::commands::outside::scripted::{set_env, set_local_sessions, set_team};
use crate::commands::{handle_core_group_command_before_access, handle_core_simple_command};

/// The App's own help and group rules belong to the gateway; here they only say
/// what they were given.
struct Echo;

impl PlatformPolicy for Echo {
    fn help(&self, engine: &str, locale: tb_engine_api::Locale, supports_restart: Option<bool>) -> String {
        format!("help {engine} {} {}", locale.as_str(), supports_restart == Some(true))
    }
    fn group_mode(&self, request: GroupModeRequest) -> LocalFuture<'static, Res<String>> {
        let GroupModeRequest { chat_id, group, action, locale, default_mention, .. } = request;
        let text = format!("group {} {group} {action} {} {}", chat_id.unwrap(), locale.as_str(), default_mention != Some(false));
        Box::pin(async move { Ok(text) })
    }
}

/// Fills the state folder and the times of a scenario in.
fn fill(value: &Value, state: &str, now: i64) -> Value {
    let filled = json::stringify(value).replace("<state>", state);
    let filled = re!(r"\{\{now-(\d+)\}\}").replace_all_with(&filled, |found| iso(now - found.at(1).parse::<i64>().unwrap() * 1000));
    json::parse(&filled).unwrap()
}

struct Scrub<'a> {
    state: &'a str,
    /// The time zone of this computer, when the scenario names none.
    zone: String,
    given: &'a str,
}

impl Scrub<'_> {
    fn text(&self, text: &str) -> String {
        let text = text.replace(self.state, "<state>").replace(tb_js::path::basename(self.state), "<name>").replace(&self.zone, "<zone>");
        // Sessions without a time look as old as 1970.
        let text = re!(r"\d{5,} ?(?:h|小时|時間) ?\d+").replace_all(&text, "<age>");
        let text = re!(r"\d{4}-\d\d-\d\d[T ]\d\d:\d\d(?::\d\d(?:\.\d{3}Z)?)?").replace_all_with(&text, |found| {
            let time = found.at(0);
            if self.given.contains(time) || time < "2025" { time.to_owned() } else { "<time>".to_owned() }
        });
        re!(r"\b[a-f0-9]{8}\b").replace_all_with(&text, |found| if self.given.contains(found.at(0)) { found.at(0).to_owned() } else { "<id>".to_owned() })
    }

    fn value(&self, value: &Value) -> Value {
        json::parse(&self.text(&json::stringify(value))).unwrap()
    }
}

/// A line of a log without its time and duration.
fn log_line(line: &str) -> String {
    let mut event = json::parse(line).unwrap();
    event.as_object_mut().unwrap().shift_remove("timestamp");
    if let Some(metadata) = event.get_mut("metadata").and_then(Value::as_object_mut) {
        metadata.shift_remove("durationMs");
    }
    json::stringify(&event)
}

const LOGS: [(&str, &str); 2] = [("events", "timeline.log.jsonl"), ("audit", "audit.log.jsonl")];

fn read(state: &TempDir, name: &str) -> Option<String> {
    std::fs::read_to_string(state.join(name)).ok()
}

async fn replay(scenario: &Value, shared: &[Value]) -> Vec<(String, String, String)> {
    let mut given = scenario.clone();
    given.as_object_mut().unwrap().shift_remove("steps");
    let given = json::stringify(&given);
    let (state, now) = (TempDir::new(), now_ms());
    let filled = |name: &str| fill(&scenario[name], state.path(), now);
    let zone = if given.contains(r#""timezone""#) { "<zone>".to_owned() } else { resolve_default_cron_timezone() };
    let scrub = Scrub { state: state.path(), zone, given: &given };

    std::fs::create_dir(state.join("ws")).unwrap();
    std::fs::create_dir(state.join("codex-home")).unwrap();
    let files = filled("files");
    let mut written = BTreeMap::new();
    for (name, content) in files.as_object().into_iter().flatten() {
        let content = content.as_str().map_or_else(|| json::stringify_pretty(content), str::to_owned);
        std::fs::write(state.join(name), &content).unwrap();
        written.insert(name.clone(), content);
    }

    let script = Script::new(filled("script"));
    script.connect_settings();
    set_local_sessions(script.local_sessions());
    let mut env = Env::new();
    env.set("CODEX_HOME", state.join("codex-home"));
    for (name, value) in scenario["env"].as_object().into_iter().flatten() {
        env.set(name.as_str(), text(value));
    }
    set_env(env);
    set_platform_policy(Rc::new(Echo));
    let team = script.clone();
    set_team(Rc::new(move |kind, text| {
        let mine = text.starts_with(match kind {
            "board" => "/board",
            "mini" => "/mini",
            _ => "/ask",
        });
        if mine {
            team.note(kind, [text.into()]);
        }
        mine
    }));

    let mut input = script.input(state.path());
    let more = filled("input");
    input.instance_name = more.str_prop("instanceName").map(str::to_owned);
    input.require_mention_in_group = more["requireMentionInGroup"].as_bool();
    input.workspace_override = more.str_prop("workspaceOverride").map(str::to_owned);
    input.conversation_resume = more.get("conversationResume").map(|resume| (!resume.is_null()).then(|| resume.clone()));
    if scenario["scheduler"].truthy() {
        input.runtime.scheduler.replace(Some(script.scheduler()));
    }
    let fields = filled("message");
    if scenario["running"].truthy() {
        input.runtime.active_runs.set(message(&fields, "").conversation_key, Rc::new(ActiveRun::default()));
    }

    let mut seen: HashMap<&str, usize> = HashMap::new();
    let mut rows = Vec::new();
    for (step, wanted) in scenario["texts"].as_array().unwrap().iter().zip(scenario["steps"].as_array().unwrap()) {
        let command = text(step);
        script.calls.borrow_mut().clear();
        script.sends.borrow_mut().clear();
        let mut normalized = message(&fields, command);
        let handled = if scenario["before"].truthy() {
            let locale = normalize_locale(files["config.json"].str_prop("locale"), tb_engine_api::Locale::Zh);
            handle_core_group_command_before_access(&input, &normalized, command, locale).await
        } else {
            handle_core_simple_command(&input, &mut normalized, command).await
        };
        tb_js::time::sleep(0).await;

        let mut got = Map::new();
        match handled {
            Ok(handled) => got.insert("handled".into(), handled.into()),
            // V8 words the position in a broken file in its own way.
            Err(error) if wanted.str_prop("error").is_some_and(|text| text.contains("in JSON at position")) && error.message().contains(" at line ") => {
                got.insert("error".into(), wanted["error"].clone())
            }
            Err(error) => got.insert("error".into(), scrub.text(error.message()).into()),
        };
        let sends = script.sends.borrow().clone();
        if !sends.is_empty() {
            got.insert("sends".into(), scrub.value(&sends.into()));
        }
        let calls = script.calls.borrow().clone();
        if !calls.is_empty() {
            got.insert("calls".into(), scrub.value(&calls.into()));
        }
        if normalized.text != command {
            got.insert("text".into(), normalized.text.into());
        }
        if let Some(objective) = normalized.goal_objective {
            got.insert("objective".into(), objective.into());
        }
        for (kind, name) in LOGS {
            let log = read(&state, name).unwrap_or_default();
            let lines: Vec<&str> = log.lines().filter(|line| !line.is_empty()).collect();
            let known = seen.insert(name, lines.len()).unwrap_or(0);
            let fresh: Vec<Value> = lines[known..].iter().map(|line| scrub.text(&log_line(line)).into()).collect();
            if !fresh.is_empty() {
                got.insert(kind.into(), fresh.into());
            }
        }
        let changed = changed_files(&state, &mut written, &scrub);
        if !changed.is_empty() {
            got.insert("files".into(), changed.into());
        }

        let got = unordered_jobs(got.into());
        let got = got.as_object().unwrap();
        let wanted = unordered_jobs(unfold(wanted, shared));
        let names: std::collections::BTreeSet<&String> = got.keys().chain(wanted.as_object().unwrap().keys()).collect();
        for name in names {
            let show = |value: Option<&Value>| value.map(json::stringify).unwrap_or_default();
            // The text of a file and of a log line counts; a card is compared by what it holds.
            if got.get(name) != wanted.get(name) {
                rows.push((format!("{name} of {command:?} in {given}"), show(got.get(name)), show(wanted.get(name))));
            }
        }
    }
    rows
}

/// Files that are new, different or gone, with their text.
fn changed_files(state: &TempDir, written: &mut BTreeMap<String, String>, scrub: &Scrub) -> Map<String, Value> {
    let mut names: Vec<String> = written.keys().cloned().collect();
    for entry in std::fs::read_dir(state.path()).unwrap().map(Result::unwrap).filter(|entry| entry.file_type().unwrap().is_file()) {
        let name = entry.file_name().into_string().unwrap();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.sort();
    let mut changed = Map::new();
    for name in names.into_iter().filter(|name| !name.contains('/') && LOGS.iter().all(|(_, log)| log != name)) {
        let content = Path::new(&state.join(&name)).exists().then(|| read(state, &name).unwrap());
        if content.as_ref() == written.get(&name) {
            continue;
        }
        changed.insert(re!(r"\d{13}").replace(&name, "<ms>"), content.as_deref().map_or(Value::Null, |content| scrub.text(content).into()));
        match content {
            Some(content) => written.insert(name, content),
            None => written.remove(&name),
        };
    }
    changed
}

/// Puts the shared cards and log lines back into a recorded step.
fn unfold(step: &Value, shared: &[Value]) -> Value {
    let at = |place: &Value| {
        // `tb-cards` leaves an unknown folder out of the button of a session; whoever reads the button only takes a text.
        json::parse(&json::stringify(&shared[place.as_u64().unwrap() as usize]).replace(r#","workspacePath":null"#, "")).unwrap()
    };
    let mut step = step.clone();
    for send in step.get_mut("sends").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(card) = send[1].get_mut("card") {
            *card = at(card);
        }
    }
    for (kind, _) in LOGS {
        for line in step.get_mut(kind).and_then(Value::as_array_mut).into_iter().flatten() {
            *line = json::stringify(&at(line)).into();
        }
    }
    step
}

/// A default time zone comes last in a stored job of the TypeScript, and in its
/// usual place in one of Rust.
fn unordered_jobs(mut step: Value) -> Value {
    if let Some(jobs) = step.pointer_mut("/files/cron-jobs.json").filter(|jobs| jobs.is_string()) {
        *jobs = json::parse(text(jobs)).unwrap();
    }
    step
}

/// Every fourth scenario: the test threads share the work.
fn replay_part(part: usize) {
    let all: Value = json::parse(include_str!("../../../../../vectors/commands-run.json")).unwrap();
    let (scenarios, shared) = (all["scenarios"].as_array().unwrap(), all["shared"].as_array().unwrap());
    assert!(scenarios.len() > 3000);
    let (mut steps, mut wrong) = (0, Vec::new());
    local(async {
        for scenario in scenarios.iter().skip(part).step_by(4) {
            steps += scenario["steps"].as_array().unwrap().len();
            wrong.extend(replay(scenario, shared).await);
        }
    });
    assert!(wrong.is_empty(), "{} differences in {steps} commands (where, Rust, TypeScript): {:#?}", wrong.len(), &wrong[..wrong.len().min(12)]);
}

#[test]
fn commands_do_the_same_1() {
    replay_part(0);
}

#[test]
fn commands_do_the_same_2() {
    replay_part(1);
}

#[test]
fn commands_do_the_same_3() {
    replay_part(2);
}

#[test]
fn commands_do_the_same_4() {
    replay_part(3);
}
