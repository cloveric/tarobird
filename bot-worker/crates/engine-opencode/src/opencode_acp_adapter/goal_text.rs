//! What the adapter says itself about modes and goals, where OpenCode answers
//! a command without any text. These sentences are literals in the original.
use tb_engine_api::Locale;
use tb_js::json::number_text;
use tb_js::re;

use super::types::{GoalAction, GoalState};

pub fn mode_confirmation(plan: bool, locale: Option<Locale>) -> &'static str {
    match (plan, locale) {
        (true, Some(Locale::Zh)) => "已切换到 Plan（只读规划）模式。",
        (true, Some(Locale::Ja)) => "Plan（読み取り専用プラン）モードに切り替えました。",
        (true, _) => "Switched to Plan (read-only) mode.",
        (false, Some(Locale::Zh)) => "已切换到 Build 模式。",
        (false, Some(Locale::Ja)) => "Build モードに切り替えました。",
        (false, _) => "Switched to Build mode.",
    }
}

/// What OpenCode's refusal of a goal command means; `None` when it is another
/// error.
pub fn format_goal_refusal(detail: &str, locale: Option<Locale>) -> Option<String> {
    let texts = if re!(r"No goal is set\.").test(detail) {
        [
            "当前没有设置 OpenCode 目标，无需清除。",
            "OpenCode の目標は設定されていないため、クリアするものはありません。",
            "No OpenCode goal is set, so there is nothing to clear.",
        ]
    } else if re!(r"No active goal to pause\.").test(detail) {
        [
            "当前没有进行中的 OpenCode 目标，无法暂停。",
            "進行中の OpenCode 目標がないため、一時停止できません。",
            "No OpenCode goal is active, so there is nothing to pause.",
        ]
    } else if re!(r"No paused goal to resume\.").test(detail) {
        [
            "当前没有已暂停的 OpenCode 目标，无法恢复。",
            "一時停止中の OpenCode 目標がないため、再開できません。",
            "No OpenCode goal is paused, so there is nothing to resume.",
        ]
    } else {
        let limit = re!(r"A goal objective is limited to (\d+) characters \(got (\d+)\)").exec(detail)?;
        let (most, got) = (limit.at(1), limit.at(2));
        return Some(match locale {
            Some(Locale::Zh) => format!("OpenCode 目标最多 {most} 个字符，这次有 {got} 个，目标未设置。请缩短后重试。"),
            Some(Locale::Ja) => {
                format!("OpenCode の目標は {most} 文字までです（今回は {got} 文字）。目標は設定されていません。短くしてからもう一度お試しください。")
            }
            _ => format!("An OpenCode goal can have at most {most} characters and this one has {got}, so it was not set. Shorten it and try again."),
        });
    };
    let [zh, ja, en] = texts;
    Some(
        match locale {
            Some(Locale::Zh) => zh,
            Some(Locale::Ja) => ja,
            _ => en,
        }
        .to_owned(),
    )
}

/// The goal in OpenCode's refusal of a bare `/goal`.
pub fn told_goal(detail: &str) -> Option<GoalState> {
    let found = re!(r"Goal (active|paused|achieved): ([\s\S]+)\nUsage: \/goal").exec(detail)?;
    let (objective, reason) = match found.at(2).rsplit_once('\n') {
        Some((objective, reason)) => (objective, Some(reason).filter(|reason| !reason.is_empty()).map(str::to_owned)),
        None => (found.at(2), None),
    };
    let status = if found.at(1) == "achieved" { "complete" } else { found.at(1) };
    Some(GoalState { objective: objective.to_owned(), status: status.to_owned(), reason, ..GoalState::default() })
}

pub fn format_goal_status(goal: Option<&GoalState>, locale: Option<Locale>) -> String {
    let Some(goal) = goal.filter(|goal| !goal.objective.is_empty()) else {
        return match locale {
            Some(Locale::Zh) => "当前没有进行中的 OpenCode 目标。用法：`/goal <目标>`、`/goal pause`、`/goal resume`、`/goal clear`。",
            Some(Locale::Ja) => "現在進行中の OpenCode 目標はありません。使い方：`/goal <目標>`、`/goal pause`、`/goal resume`、`/goal clear`。",
            _ => "No active OpenCode goal. Usage: `/goal <objective>`, `/goal pause`, `/goal resume`, `/goal clear`.",
        }
        .to_owned();
    };
    let rounds = goal.rounds.map(|rounds| match goal.max_rounds {
        Some(max) => format!("{}/{}", number_text(rounds), number_text(max)),
        None => number_text(rounds),
    });
    let GoalState { objective, status, reason, .. } = goal;
    let mut lines = match locale {
        Some(Locale::Zh) => {
            let reason = reason.as_ref().map(|reason| format!("（{reason}）")).unwrap_or_default();
            vec![format!("目标：{objective}"), format!("状态：{status}{reason}")]
        }
        Some(Locale::Ja) => {
            let reason = reason.as_ref().map(|reason| format!("（{reason}）")).unwrap_or_default();
            vec![format!("目標：{objective}"), format!("状態：{status}{reason}")]
        }
        _ => {
            let reason = reason.as_ref().map(|reason| format!(" ({reason})")).unwrap_or_default();
            vec![format!("Goal: {objective}"), format!("Status: {status}{reason}")]
        }
    };
    if let Some(rounds) = rounds {
        lines.push(match locale {
            Some(Locale::Zh) => format!("轮次：{rounds}"),
            Some(Locale::Ja) => format!("ラウンド：{rounds}"),
            _ => format!("Rounds: {rounds}"),
        });
    }
    lines.join("\n")
}

pub fn format_goal_ack(action: GoalAction, goal: Option<&GoalState>, objective: Option<&str>, locale: Option<Locale>) -> String {
    let known = goal.map(|goal| goal.objective.as_str());
    // `(sentence without a goal, sentence that names it)`
    let (plain, naming, target) = match (action, locale) {
        (GoalAction::Clear, Some(Locale::Zh)) => ("已清除 OpenCode 目标。", "", None),
        (GoalAction::Clear, Some(Locale::Ja)) => ("OpenCode の目標をクリアしました。", "", None),
        (GoalAction::Clear, _) => ("Cleared the OpenCode goal.", "", None),
        (GoalAction::Pause, Some(Locale::Zh)) => ("已暂停 OpenCode 目标。", "已暂停 OpenCode 目标：", known),
        (GoalAction::Pause, Some(Locale::Ja)) => ("OpenCode の目標を一時停止しました。", "OpenCode の目標を一時停止しました：", known),
        (GoalAction::Pause, _) => ("Paused the OpenCode goal.", "Paused OpenCode goal: ", known),
        (GoalAction::Resume, Some(Locale::Zh)) => ("已恢复 OpenCode 目标。", "已恢复 OpenCode 目标：", known),
        (GoalAction::Resume, Some(Locale::Ja)) => ("OpenCode の目標を再開しました。", "OpenCode の目標を再開しました：", known),
        (GoalAction::Resume, _) => ("Resumed the OpenCode goal.", "Resumed OpenCode goal: ", known),
        (GoalAction::Set, locale) => {
            let target = known.filter(|text| !text.is_empty()).or(objective).filter(|text| !text.is_empty());
            match locale {
                Some(Locale::Zh) => ("已启动 OpenCode 目标。", "已启动 OpenCode 目标：", target),
                Some(Locale::Ja) => ("OpenCode の目標を開始しました。", "OpenCode の目標を開始しました：", target),
                _ => ("Started the OpenCode goal.", "Started OpenCode goal: ", target),
            }
        }
    };
    match target {
        Some(target) => format!("{naming}{target}"),
        None => plain.to_owned(),
    }
}
