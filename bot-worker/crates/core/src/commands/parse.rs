//! Which text is a command and what it asks for: the parsers of
//! `src/core/commands.ts`. The regular expressions decide it exactly as the
//! original ones do.
use tb_engine_api::Engine;
use tb_js::json::number_text;
use tb_js::string::{len16, trim};
use tb_js::{number, re};
use tb_media::message_normalizer::split_message_context;
use tb_media::shared::goal_clear_command::is_goal_clear_action;

/// The longest goal a structured goal engine accepts, in UTF-16 units.
const MAX_GOAL_LENGTH: usize = 4000;

pub fn is_core_local_engine_command(text: &str) -> bool {
    // `/ultrareview` is the Claude deep-review path. NOTE: `/code-review` is NOT
    // implemented on either channel (no handler exists), so it must not be matched
    // here — matching it swallowed the message into a handler that returns false,
    // and it then reached the engine as plain prompt text anyway. Removed from the
    // predicate and from /help; use `/ultrareview` for the deep review path.
    // Claude-local engine command path, plus Antigravity `/swarm` capability gate.
    re!(r"^\/(?:compact|context|ultrareview|swarm)(?:\s|$)", "i").test(trim(text))
}

pub fn format_core_access_reply(text: &str) -> String {
    if text.contains("lark access pair") {
        return text.to_owned();
    }
    match extract_pairing_code(text) {
        Some(code) => format!("{text}\n在本机运行：node dist/src/index.js lark access pair {code}"),
        None => text.to_owned(),
    }
}

fn extract_pairing_code(text: &str) -> Option<String> {
    if let Some(found) = re!(r"使用配对码\s+([A-Z0-9]{6,12})\s+配对").exec(text) {
        return found.get(1).map(str::to_owned);
    }
    re!(r"Pair this private chat with code\s+([A-Z0-9]{6,12})", "i").exec(text).and_then(|found| found.get(1).map(str::to_uppercase))
}

/// The message without a mention behind the command name.
pub fn extract_core_message_body(text: &str) -> String {
    normalize_core_slash_command_mention(trim(split_message_context(text).body))
}

fn normalize_core_slash_command_mention(text: &str) -> String {
    re!(r"^(\/[a-z][\w.-]*)(@[a-z0-9_][\w.-]*)?(?=\s|$)", "i").replace(text, "$1")
}

pub(super) fn is_help_command(text: &str) -> bool {
    re!(r"^\/(?:help|start)(?:\s|$)", "i").test(trim(text))
}

pub(super) fn is_status_command(text: &str) -> bool {
    re!(r"^\/status(?:\s|$)", "i").test(trim(text))
}

pub(super) fn is_usage_command(text: &str) -> bool {
    re!(r"^\/usage(?:\s|$)", "i").test(trim(text))
}

pub(super) fn is_goal_text(text: &str) -> bool {
    re!(r"^\/goal(?:\s|$)", "i").test(trim(text))
}

/// The model behind `/model`, empty when the command asks for the current one.
pub(super) fn parse_core_model_command(text: &str) -> Option<String> {
    re!(r"^\/model(?:\s+([\s\S]+))?$", "i").exec(trim(text)).map(|found| trim(found.at(1)).to_owned())
}

pub(super) fn parse_core_effort_command(text: &str) -> Option<String> {
    re!(r"^\/effort(?:\s+(\S+))?$", "i").exec(trim(text)).map(|found| found.at(1).to_lowercase())
}

/// `(match[1] ?? "").trim().toLowerCase() || "status"`
fn action_or_status(argument: &str) -> String {
    let action = trim(argument).to_lowercase();
    if action.is_empty() { "status".to_owned() } else { action }
}

pub(super) fn parse_core_fast_command(text: &str) -> Option<String> {
    re!(r"^\/fast(?:\s+(.*))?$", "i").exec(trim(text)).map(|found| action_or_status(found.at(1)))
}

pub(super) fn parse_core_stream_command(text: &str) -> Option<String> {
    re!(r"^\/stream(?:\s+(.*))?$", "i").exec(trim(text)).map(|found| action_or_status(found.at(1)))
}

pub(super) fn parse_core_timeout_command(text: &str) -> Option<String> {
    re!(r"^\/timeout(?:\s+(.*))?$", "i").exec(trim(text)).map(|found| action_or_status(found.at(1)))
}

pub(super) fn parse_core_steer_command(text: &str) -> Option<String> {
    re!(r"^\/steer(?:\s+(.*))?$", "i").exec(trim(text)).map(|found| action_or_status(found.at(1)))
}

pub fn is_core_bg_command(text: &str) -> bool {
    re!(r"^\/bg(?:\s|$)", "i").test(trim(text))
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum BgCommand {
    List,
    /// `Number(digits)`: a number too long for a process id stays a number.
    Kill(f64),
    KillAll,
    Usage,
}

pub(super) fn parse_core_bg_command(text: &str) -> Option<BgCommand> {
    let trimmed = trim(text);
    let pattern = re!(r"^\/bg(?:\s+([\s\S]+))?$", "i");
    let found = pattern.exec(trimmed)?;
    let args = trim(found.at(1)).to_lowercase();
    if args.is_empty() || args == "list" {
        return Some(BgCommand::List);
    }
    if args == "killall" {
        return Some(BgCommand::KillAll);
    }
    let kill = re!(r"^kill\s+(\d+)$").exec(&args).map(|found| number::from_text(found.at(1)));
    Some(kill.map_or(BgCommand::Usage, BgCommand::Kill))
}

/// The engine name, or `Err(())` when there is more than one word.
pub(super) fn parse_core_engine_command(text: &str) -> Option<Result<String, ()>> {
    let trimmed = trim(text);
    let pattern = re!(r"^\/engine(?:\s+(.+))?$", "i");
    let found = pattern.exec(trimmed)?;
    let raw_args = trim(found.at(1));
    if raw_args.is_empty() {
        return Some(Ok(String::new()));
    }
    let mut parts = raw_args.split(tb_js::string::is_space).filter(|part| !part.is_empty());
    let first = parts.next().unwrap_or("").to_owned();
    Some(if parts.next().is_none() { Ok(first) } else { Err(()) })
}

pub(super) fn parse_core_yolo_command(text: &str) -> Option<String> {
    re!(r"^\/yolo(?:\s+(\S+))?$", "i").exec(trim(text)).map(|found| trim(found.at(1)).to_lowercase())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NewGroupMode {
    Group,
    Topic,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NewGroupCommand {
    Create { mode: NewGroupMode, name: String },
    MissingName,
}

pub(super) fn parse_core_new_group_command(text: &str) -> Option<NewGroupCommand> {
    let trimmed = trim(text);
    let named = |mode, name: &str| match trim(name) {
        "" => NewGroupCommand::MissingName,
        name => NewGroupCommand::Create { mode, name: name.to_owned() },
    };
    if let Some(found) = re!(r"^\/newtopic(?:\s+([\s\S]+))?$", "i").exec(trimmed) {
        return Some(named(NewGroupMode::Topic, found.at(1)));
    }
    let pattern = re!(r"^\/newgroup(?:\s+([\s\S]+))?$", "i");
    let found = pattern.exec(trimmed)?;
    let rest = trim(found.at(1));
    if let Some(topic) = re!(r"^(?:topic|--topic)(?:\s+([\s\S]+))?$", "i").exec(rest) {
        return Some(named(NewGroupMode::Topic, topic.at(1)));
    }
    Some(named(NewGroupMode::Group, rest))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GoalProblem {
    InvalidBudget,
    MissingObjective,
    InvalidControl,
    TooLong,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum GoalCommand {
    Status,
    Clear,
    Pause,
    Resume,
    /// `token_budget: Some(None)` removes the budget; `None` leaves it alone.
    Edit {
        objective: Option<String>,
        token_budget: Option<Option<u64>>,
    },
    Set {
        objective: String,
        token_budget: Option<u64>,
        explicit_unbounded: bool,
    },
    Invalid(GoalProblem),
}

fn parse_core_goal_token_budget(value: &str) -> Option<u64> {
    let normalized = re!(r"[,_]").replace_all(trim(value), "").to_lowercase();
    let pattern = re!(r"^(\d+(?:\.\d+)?)([km])?$");
    let found = pattern.exec(&normalized)?;
    let scale = match found.get(2) {
        Some("m") => 1_000_000.0,
        Some("k") => 1_000.0,
        _ => 1.0,
    };
    let budget = number::from_text(found.at(1)) * scale;
    let safe = budget.fract() == 0.0 && budget <= 9_007_199_254_740_991.0;
    (safe && budget >= 1.0).then_some(budget as u64)
}

fn parse_core_set_goal(rest: &str) -> GoalCommand {
    if re!(r"^(?:--unbounded|--no-budget)(?:$|\s+)", "i").test(rest) {
        let pattern = re!(r"^(?:--unbounded|--no-budget)(?:\s+([\s\S]+))?$", "i");
        let objective = pattern.exec(rest).map_or("", |found| trim(found.get(1).unwrap_or(""))).to_owned();
        if objective.is_empty() {
            return GoalCommand::Invalid(GoalProblem::MissingObjective);
        }
        return GoalCommand::Set { objective, token_budget: None, explicit_unbounded: true };
    }
    if re!(r"^(?:--budget|-b)(?:$|=|\s+)", "i").test(rest) {
        let pattern = re!(r"^(?:--budget|-b)(?:=|\s+)(\S+)(?:\s+([\s\S]+))?$", "i");
        let Some(found) = pattern.exec(rest) else { return GoalCommand::Invalid(GoalProblem::InvalidBudget) };
        let Some(token_budget) = parse_core_goal_token_budget(found.at(1)) else {
            return GoalCommand::Invalid(GoalProblem::InvalidBudget);
        };
        let objective = trim(found.at(2)).to_owned();
        if objective.is_empty() {
            return GoalCommand::Invalid(GoalProblem::MissingObjective);
        }
        return GoalCommand::Set { objective, token_budget: Some(token_budget), explicit_unbounded: false };
    }
    GoalCommand::Set { objective: rest.to_owned(), token_budget: None, explicit_unbounded: false }
}

/// `pause` and `resume` stand alone; with more text they are a mistake, not a goal.
fn parse_goal_control(rest: &str) -> Option<GoalCommand> {
    if let Some(found) = re!(r"^(pause|resume)$", "i").exec(rest) {
        return Some(if found.at(1).eq_ignore_ascii_case("pause") { GoalCommand::Pause } else { GoalCommand::Resume });
    }
    re!(r"^(pause|resume)\s", "i").test(rest).then_some(GoalCommand::Invalid(GoalProblem::InvalidControl))
}

fn parse_goal_edit(value: &str) -> GoalCommand {
    if value.is_empty() {
        return GoalCommand::Edit { objective: None, token_budget: None };
    }
    // Budget-only edits preserve the native objective, status and counters.
    if let Some(budget) = re!(r"^(?:--budget|-b)(?:=|\s+)(\S+)$", "i").exec(value) {
        return match parse_core_goal_token_budget(budget.at(1)) {
            None => GoalCommand::Invalid(GoalProblem::InvalidBudget),
            budget => GoalCommand::Edit { objective: None, token_budget: Some(budget) },
        };
    }
    if re!(r"^(--unbounded|--no-budget)$", "i").test(value) {
        return GoalCommand::Edit { objective: None, token_budget: Some(None) };
    }
    match parse_core_set_goal(value) {
        GoalCommand::Set { objective, .. } if len16(&objective) > MAX_GOAL_LENGTH => GoalCommand::Invalid(GoalProblem::TooLong),
        GoalCommand::Set { objective, token_budget, explicit_unbounded } => {
            GoalCommand::Edit { objective: Some(objective), token_budget: (token_budget.is_some() || explicit_unbounded).then_some(token_budget) }
        }
        invalid => invalid,
    }
}

pub(super) fn parse_core_goal_command(text: &str, engine: Engine) -> Option<GoalCommand> {
    let trimmed = trim(text);
    let pattern = re!(r"^\/goal(?:\s+([\s\S]+))?$", "i");
    let found = pattern.exec(trimmed)?;
    let rest = trim(found.at(1));
    if rest.is_empty() || re!(r"^status$", "i").test(rest) {
        return Some(GoalCommand::Status);
    }
    if is_goal_clear_action(rest, matches!(engine, Engine::Claude | Engine::Antigravity | Engine::Opencode)) {
        return Some(GoalCommand::Clear);
    }
    if matches!(engine, Engine::Opencode | Engine::Codex | Engine::Omp)
        && let Some(control) = parse_goal_control(rest)
    {
        return Some(control);
    }
    if matches!(engine, Engine::Codex | Engine::Omp)
        && let Some(edit) = re!(r"^edit(?:\s+([\s\S]+))?$", "i").exec(rest)
    {
        return Some(parse_goal_edit(trim(edit.at(1))));
    }
    let parsed = parse_core_set_goal(rest);
    if matches!(engine, Engine::Codex | Engine::Claude | Engine::Omp | Engine::Opencode)
        && matches!(&parsed, GoalCommand::Set { objective, .. } if len16(objective) > MAX_GOAL_LENGTH)
    {
        return Some(GoalCommand::Invalid(GoalProblem::TooLong));
    }
    Some(parsed)
}

/// Only existing-goal controls may bypass the ordinary chat queue. A new
/// objective (including --budget) keeps normal admission and preparation.
pub(crate) fn is_native_goal_control(text: &str) -> bool {
    is_core_goal_control_command(text) || matches!(parse_core_goal_command(text, Engine::Opencode), Some(GoalCommand::Clear))
}

pub fn is_core_goal_control_command(text: &str) -> bool {
    !matches!(parse_core_goal_command(text, Engine::Codex), None | Some(GoalCommand::Set { .. }))
}

pub fn is_restart_command(text: &str) -> bool {
    re!(r"^\/restart(?:\s|$)", "i").test(trim(text))
}

pub fn is_stop_command(text: &str) -> bool {
    re!(r"^\/stop(?:\s|$)", "i").test(trim(text))
}

pub(super) fn is_group_command(text: &str) -> bool {
    re!(r"^\/group(?:\s|$)", "i").test(trim(text))
}

pub(super) fn is_core_invite_remove_command(text: &str) -> bool {
    re!(r"^\/(?:invite|remove)(?:\s|$)", "i").test(trim(text))
}

pub(super) fn extract_core_invite_remove_command_name(text: &str) -> &'static str {
    if re!(r"^\/remove(?:\s|$)", "i").test(trim(text)) { "/remove" } else { "/invite" }
}

/// `String(number)`, for a process id in a reply.
pub(super) fn pid_text(pid: f64) -> String {
    number_text(pid)
}
