//! `src/codex/claude-native-goal.ts`
//!
//! Claude Code's native `/goal` as seen over stream-json stdio.
//!
//! `/goal <condition>` registers a session-scoped Stop hook whose evaluator
//! model decides, after every turn, whether Claude may stop. Everything here is
//! verified with isolated Claude Code 2.1.323 probes (real CLI, local fake
//! provider, no real model); docs: <https://code.claude.com/docs/en/goal>.
//!
//! - The CLI reads a slash command from character 0 of the LAST text block of a
//!   user message; earlier blocks of the same message reach the model with it.
//!   Text after the command is part of the condition.
//! - `/goal` alone answers the current state and `/goal clear` (or
//!   stop/off/reset/none/cancel) removes it; both are local, with no model call.
//!   There is no `status` verb: `/goal status` sets the condition "status".
//! - The stream carries the command's own reply (`local_command_run`), every
//!   "not met" verdict (a synthetic `Stop hook feedback` user message) and the
//!   consecutive-block cap. It carries nothing when the evaluator ends the goal,
//!   whether as met or as impossible, and `active_goal` exists only under
//!   CLAUDE_CODE_REMOTE. So a finished turn can be known to have a goal still
//!   set, or none any more; never that the goal was achieved.
//! - An interrupt leaves the goal set, and resuming a session restores it.
//!
//! This module only parses and formats; it never writes to a process.
use tb_js::string::trim;
use tb_js::{Value, obj, re};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaudeGoalCommand {
    Set(String),
    Status,
    Clear,
}

impl ClaudeGoalCommand {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Set(_) => "set",
            Self::Status => "status",
            Self::Clear => "clear",
        }
    }
}

/// One native reply to a `/goal` command, read from its local stdout.
/// A rejection's `reason` is `too_long`, `hooks_restricted`, `hooks_unknown`,
/// `untrusted_workspace` or `relayed`.
#[derive(Clone, Debug, PartialEq)]
pub enum ClaudeGoalStdout {
    Set { condition: String },
    Cleared { condition: String },
    None,
    Active { condition: String, evaluations: f64, last_reason: Option<String> },
    Rejected { reason: &'static str, message: String },
    Unknown { text: String },
}

/// What a host turn can truthfully say about the native goal once it ends:
/// only what Claude itself stated on the stream or answered to one `/goal`.
/// `none` means no goal is set now; it never means the goal was achieved.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeNativeGoalReceipt {
    /// This turn's own `/goal` command; absent when an ordinary turn merely ran under a goal.
    pub command: Option<&'static str>,
    /// Claude answered that command as its native local command.
    pub acknowledged: bool,
    /// Claude refused to set the goal (its own message), e.g. hooks are restricted.
    pub rejection: Option<(&'static str, String)>,
    /// `active`, `none` or `unverified`.
    pub state: &'static str,
    /// The goal's condition, as Claude reports it.
    pub objective: Option<String>,
    /// `/goal clear` removed a goal that was set.
    pub cleared: bool,
    /// Turns the native evaluator has judged, as Claude counts them.
    pub evaluations: Option<f64>,
    pub last_reason: Option<String>,
    /// The turn ended because the evaluator kept blocking it; the goal stays set.
    pub capped: bool,
    /// `command`, `stream`, `query`.
    pub verified_by: Vec<&'static str>,
}

impl ClaudeNativeGoalReceipt {
    pub fn to_value(&self) -> Value {
        obj! {
            "command" ?: self.command,
            "acknowledged": self.acknowledged,
            "rejection" ?: self.rejection.as_ref().map(|(reason, message)| obj! { "reason": reason, "message": message }),
            "state": self.state,
            "objective" ?: self.objective.as_ref(),
            "cleared" ?: self.cleared.then_some(true),
            "evaluations" ?: self.evaluations,
            "lastReason" ?: self.last_reason.as_ref(),
            "capped" ?: self.capped.then_some(true),
            "verifiedBy": self.verified_by,
        }
    }
}

/// Evidence as Claude reports it, during the turn and once at its end. The
/// fields are those of a shared `native_goal` stream event.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeNativeGoalUpdate {
    /// accepted/rejected: Claude's reply to a new goal. active: a "not met"
    /// verdict, the block cap, or the end of a turn with the goal still set.
    /// none/unverified: only at the end of a turn.
    pub state: &'static str,
    pub objective: Option<String>,
    /// Claude's own words: the refusal, or the evaluator's reason.
    pub message: Option<String>,
    pub evaluations: Option<f64>,
    pub capped: bool,
}

impl ClaudeNativeGoalUpdate {
    pub fn to_value(&self) -> Value {
        obj! {
            "state": self.state,
            "objective" ?: self.objective.as_ref(),
            "message" ?: self.message.as_ref(),
            "evaluations" ?: self.evaluations,
            "capped" ?: self.capped.then_some(true),
        }
    }
}

pub const CLAUDE_GOAL_BLOCK_CAP_NOTIFICATION: &str = "stop-hook-block-cap";

/// Reads a turn's text as a native `/goal` command, with Claude's own argument
/// grammar. Anything else, including `/goalposts` or `/Goal`, is ordinary text.
pub fn parse_claude_goal_command(text: &str) -> Option<ClaudeGoalCommand> {
    let rest = trim(text).strip_prefix("/goal")?;
    if !rest.is_empty() && !rest.starts_with(tb_js::string::is_space) {
        return None;
    }
    let args = trim(rest);
    if args.is_empty() {
        return Some(ClaudeGoalCommand::Status);
    }
    if matches!(args.to_lowercase().as_str(), "clear" | "stop" | "off" | "reset" | "none" | "cancel") {
        return Some(ClaudeGoalCommand::Clear);
    }
    Some(ClaudeGoalCommand::Set(args.to_owned()))
}

/// The user-message content for one command. The command is always the whole
/// last block; `context` (private turn guidance, attachments) precedes a new
/// goal so the model still receives it, and is not sent with a local command,
/// which calls no model and would only leave stale guidance in the session.
pub fn claude_goal_frame_content(command: &ClaudeGoalCommand, context: &str) -> Vec<String> {
    match command {
        ClaudeGoalCommand::Status => vec!["/goal".to_owned()],
        ClaudeGoalCommand::Clear => vec!["/goal clear".to_owned()],
        ClaudeGoalCommand::Set(condition) => {
            let context = (!trim(context).is_empty()).then(|| context.to_owned());
            context.into_iter().chain([format!("/goal {condition}")]).collect()
        }
    }
}

/// The stdout inside a `local_command_source` wrapper, when it is one.
pub fn claude_local_command_stdout(source: Option<&Value>) -> Option<&str> {
    let source = tb_js::string::trim_end(source?.as_str()?);
    source.strip_prefix("<local-command-stdout>")?.strip_suffix("</local-command-stdout>")
}

pub fn parse_claude_goal_stdout(stdout: &str) -> ClaudeGoalStdout {
    let text = trim(stdout);
    if let Some(condition) = text.strip_prefix("Goal set: ") {
        return ClaudeGoalStdout::Set { condition: condition.to_owned() };
    }
    if let Some(condition) = text.strip_prefix("Goal cleared: ") {
        return ClaudeGoalStdout::Cleared { condition: condition.to_owned() };
    }
    if text == "No goal set" || text.starts_with("No goal set. ") {
        return ClaudeGoalStdout::None;
    }
    let active = re!(r"^Goal active: ([\s\S]*?) \((not yet evaluated|(\d+) turns?)\)(?:\nLast check: ([\s\S]*))?$");
    if let Some(caps) = active.exec(text) {
        return ClaudeGoalStdout::Active {
            condition: caps.at(1).to_owned(),
            evaluations: caps.get(3).and_then(|count| count.parse().ok()).unwrap_or(0.0),
            last_reason: caps.get(4).map(trim).filter(|reason| !reason.is_empty()).map(str::to_owned),
        };
    }
    let rejection = |reason| ClaudeGoalStdout::Rejected { reason, message: text.to_owned() };
    if re!(r"^Goal condition is limited to \d+ characters").test(text) {
        return rejection("too_long");
    }
    if text.starts_with("/goal is only available in trusted workspaces") {
        return rejection("untrusted_workspace");
    }
    if text.starts_with("/goal can't run yet") {
        return rejection("hooks_unknown");
    }
    if text.starts_with("/goal can't run while hooks are restricted") {
        return rejection("hooks_restricted");
    }
    if text.starts_with("This message was relayed from") && text.contains("/goal") {
        return rejection("relayed");
    }
    ClaudeGoalStdout::Unknown { text: text.to_owned() }
}

/// A blocking Stop hook's feedback as Claude hands it to the model, as
/// `(condition, reason)`. The label is the hook itself: for the goal evaluator,
/// the condition. With a known condition only that exact goal matches, never
/// another Stop hook.
pub fn parse_claude_goal_feedback(text: &str, condition: Option<&str>) -> Option<(String, String)> {
    let rest = text.strip_prefix("Stop hook feedback:\n[")?;
    let (condition, reason) = match condition {
        Some(condition) => (condition, rest.strip_prefix(condition)?.strip_prefix("]: ")?),
        None => rest.split_once("]: ")?,
    };
    Some((condition.to_owned(), trim(reason).to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_goal_command_with_claudes_own_grammar() {
        assert_eq!(parse_claude_goal_command("/goal"), Some(ClaudeGoalCommand::Status));
        assert_eq!(parse_claude_goal_command("  /goal \n"), Some(ClaudeGoalCommand::Status));
        for alias in ["clear", "stop", "off", "reset", "none", "CANCEL"] {
            assert_eq!(parse_claude_goal_command(&format!("/goal {alias}")), Some(ClaudeGoalCommand::Clear), "{alias}");
        }
        assert_eq!(parse_claude_goal_command("/goal\nall tests pass\nand lint"), Some(ClaudeGoalCommand::Set("all tests pass\nand lint".into())));
        assert_eq!(parse_claude_goal_command("/goal status"), Some(ClaudeGoalCommand::Set("status".into())));
        for text in ["/goalposts", "/Goal x", "please /goal x", "goal"] {
            assert_eq!(parse_claude_goal_command(text), None, "{text}");
        }
    }

    #[test]
    fn the_command_is_the_whole_last_block() {
        let set = ClaudeGoalCommand::Set("done".into());
        assert_eq!(claude_goal_frame_content(&set, "guidance"), ["guidance", "/goal done"]);
        assert_eq!(claude_goal_frame_content(&set, " \n"), ["/goal done"]);
        assert_eq!(claude_goal_frame_content(&ClaudeGoalCommand::Status, "guidance"), ["/goal"]);
        assert_eq!(claude_goal_frame_content(&ClaudeGoalCommand::Clear, "guidance"), ["/goal clear"]);
    }
}
