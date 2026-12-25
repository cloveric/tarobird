//! `src/bus/delegation-plan.ts`
use tb_js::string::trim;
use tb_js::{JsError, Res, re};

/// A command's text, with the members that `--bots=` names for this task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegationPlan {
    pub prompt: String,
    pub targets: Option<Vec<String>>,
}

/// Explicit per-task members never edit the Bot's saved workflows. The delimiter
/// keeps arbitrary task text (including newlines and command-like words) intact.
pub fn parse_delegation_plan(text: &str, allow_repeated_targets: bool) -> Res<DelegationPlan> {
    if !text.starts_with("--bots=") {
        return Ok(DelegationPlan { prompt: text.to_owned(), targets: None });
    }
    let invalid = || JsError::new("invalid_collaboration_members");
    let found = re!(r"^--bots=([^\s]+)\s+--\s+([\s\S]+)$").exec(text).ok_or_else(invalid)?;
    let targets: Vec<&str> = found.at(1).split(',').collect();
    let repeated = || targets.iter().enumerate().any(|(index, id)| targets[..index].contains(id));
    let prompt = trim(found.at(2));
    if targets.len() > 64 || !allow_repeated_targets && repeated() || targets.iter().any(|id| !re!(r"^[\w-]{1,128}$").test(id)) || prompt.is_empty() {
        return Err(invalid());
    }
    Ok(DelegationPlan { prompt: prompt.to_owned(), targets: Some(targets.into_iter().map(str::to_owned).collect()) })
}

/// `mode` is `ask`, `fan`, `chain` or `verify`.
pub fn delegation_command(mode: &str, targets: &[String], prompt: &str) -> String {
    let prompt = trim(prompt);
    if mode == "ask" {
        return format!("/ask {} {prompt}", targets.first().map_or("", String::as_str));
    }
    format!("/{mode} --bots={} -- {prompt}", targets.join(","))
}
