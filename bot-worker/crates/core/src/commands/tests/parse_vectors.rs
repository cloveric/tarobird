//! Replays `bot-worker/vectors/commands-parse.json`, recorded from the
//! TypeScript parsers by `commands-parse.ts`.
use tb_cards::config_card::is_core_config_command;
use tb_engine_api::Engine;
use tb_js::{Value, json, obj};

use super::super::parse::*;
use super::{same, text};
use crate::account_card::is_lark_account_command;
use crate::shared::antigravity_commands::parse_antigravity_local_command;
use crate::shared::cron_commands::is_cron_command;

const ENGINES: [Engine; 8] = [Engine::Claude, Engine::Codex, Engine::Kimi, Engine::Deepseek, Engine::Antigravity, Engine::Pi, Engine::Omp, Engine::Opencode];

fn recorded(name: &str) -> Vec<Value> {
    let all: Value = json::parse(include_str!("../../../../../vectors/commands-parse.json")).unwrap();
    all[name].as_array().unwrap().clone()
}

fn bg(command: BgCommand) -> Value {
    match command {
        BgCommand::List => json!({ "action": "list" }),
        BgCommand::Usage => json!({ "action": "usage" }),
        BgCommand::KillAll => json!({ "action": "killall" }),
        BgCommand::Kill(pid) => json!({ "action": "kill", "pid": pid_text(pid) }),
    }
}

fn new_group(command: NewGroupCommand) -> Value {
    match command {
        NewGroupCommand::MissingName => json!({ "kind": "invalid", "reason": "missing_name" }),
        NewGroupCommand::Create { mode, name } => {
            json!({ "kind": "create", "mode": if mode == NewGroupMode::Topic { "topic" } else { "group" }, "name": name })
        }
    }
}

fn goal(command: GoalCommand) -> Value {
    match command {
        GoalCommand::Status => json!({ "kind": "status" }),
        GoalCommand::Clear => json!({ "kind": "clear" }),
        GoalCommand::Pause => json!({ "kind": "pause" }),
        GoalCommand::Resume => json!({ "kind": "resume" }),
        GoalCommand::Edit { objective, token_budget } => obj! { "kind": "edit", "objective" ?: objective, "tokenBudget" ?: token_budget },
        GoalCommand::Set { objective, token_budget, explicit_unbounded } => {
            json!({ "kind": "set", "objective": objective, "tokenBudget": token_budget, "explicitUnbounded": explicit_unbounded })
        }
        GoalCommand::Invalid(problem) => {
            let reason = match problem {
                GoalProblem::InvalidBudget => "invalid_budget",
                GoalProblem::MissingObjective => "missing_objective",
                GoalProblem::InvalidControl => "invalid_control",
                GoalProblem::TooLong => "too_long",
            };
            json!({ "kind": "invalid", "reason": reason })
        }
    }
}

/// Every parser that takes the text for its command, under its recorded name.
fn read(input: &str) -> Value {
    let yes = |found: bool| found.then_some(true);
    let named = |name: &str, value: Option<String>| value.map(|value| json!({ name: value }));
    obj! {
        "help" ?: yes(is_help_command(input)),
        "status" ?: yes(is_status_command(input)),
        "usage" ?: yes(is_usage_command(input)),
        "model" ?: named("model", parse_core_model_command(input)),
        "effort" ?: named("level", parse_core_effort_command(input)),
        "fast" ?: named("action", parse_core_fast_command(input)),
        "stream" ?: named("action", parse_core_stream_command(input)),
        "timeout" ?: named("action", parse_core_timeout_command(input)),
        "steer" ?: named("action", parse_core_steer_command(input)),
        "isBg" ?: yes(is_core_bg_command(input)),
        "bg" ?: parse_core_bg_command(input).map(bg),
        "engine" ?: parse_core_engine_command(input).map(|engine| json!({ "engine": engine.clone().unwrap_or_default(), "invalid": engine.is_err() })),
        "yolo" ?: named("action", parse_core_yolo_command(input)),
        "newGroup" ?: parse_core_new_group_command(input).map(new_group),
        "control" ?: yes(is_core_goal_control_command(input)),
        "restart" ?: yes(is_restart_command(input)),
        "stop" ?: yes(is_stop_command(input)),
        "group" ?: yes(is_group_command(input)),
        "access" ?: is_core_invite_remove_command(input).then(|| extract_core_invite_remove_command_name(input)),
        "local" ?: yes(is_core_local_engine_command(input)),
        "cron" ?: yes(is_cron_command(input)),
        "automation" ?: parse_antigravity_local_command(input).map(|request| json!({ "kind": "automation", "request": request })),
        "account" ?: yes(is_lark_account_command(input)),
        "config" ?: yes(is_core_config_command(input)),
    }
}

/// The recorded pid is a number, and `pid_text` is how a reply shows it.
fn with_pid_text(mut found: Value) -> Value {
    if let Some(pid) = found["bg"]["pid"].as_f64() {
        found["bg"]["pid"] = pid_text(pid).into();
    }
    found
}

#[test]
fn texts_are_taken_for_the_same_commands() {
    same(
        "commands",
        recorded("rows").into_iter().map(|row| {
            let mut want = with_pid_text(row[1].clone());
            let want_map = want.as_object_mut().unwrap();
            want_map.shift_remove("goal");
            want_map.shift_remove("body");
            (text(&row[0]).to_owned(), json::stringify(&read(text(&row[0]))), json::stringify(&want))
        }),
    );
}

#[test]
fn goals_are_read_the_same_for_every_engine() {
    let rows = recorded("rows").into_iter().flat_map(|row| {
        let input = text(&row[0]).to_owned();
        ENGINES.map(|engine| {
            let want = row[1]["goal"]
                .as_array()
                .and_then(|goals| goals.iter().find(|goal| goal[0].as_array().unwrap().iter().any(|name| name == engine.as_str())).map(|goal| goal[1].clone()));
            let got = parse_core_goal_command(&input, engine).map(goal);
            assert_eq!(is_goal_text(&input), got.is_some(), "{input}");
            (format!("{}: {input}", engine.as_str()), json::stringify(&json!(got)), json::stringify(&json!(want)))
        })
    });
    same("goals", rows);
}

#[test]
fn the_message_without_the_mention_is_the_same() {
    let rows = recorded("rows").into_iter().map(|row| {
        let input = text(&row[0]).to_owned();
        (input.clone(), extract_core_message_body(&input), row[1]["body"].as_str().unwrap_or(&input).to_owned())
    });
    let bodies = recorded("bodies").into_iter().map(|row| (text(&row[0]).to_owned(), extract_core_message_body(text(&row[0])), text(&row[1]).to_owned()));
    same("bodies", rows.chain(bodies));
}

#[test]
fn pairing_codes_get_the_same_hint() {
    same("pairing", recorded("pairing").into_iter().map(|row| (text(&row[0]).to_owned(), format_core_access_reply(text(&row[0])), text(&row[1]).to_owned())));
}
