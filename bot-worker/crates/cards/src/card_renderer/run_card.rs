//! The card of a run: live, finished, and its two shorter forms.
use std::collections::HashSet;

use tb_core_api::{Card, RunBundle, RunOutcome};
use tb_engine_api::Locale;
use tb_js::string::{head16, len16, trim};
use tb_js::{Value, number};
use tb_locale::host_t;

use super::CORE_CARD_ANSWER_MAX;
use super::answer::{ProcessTexts, terminal_card_answer_elements, terminal_card_answer_text};
use super::state::{CoreRunBlock, CoreRunState, CoreToolEntry, Footer, RunStatus, TextPart};
use super::text::truncate;
use super::tools::{listed, render_tool_group, steps, todo_plan_panel, tool_header};
use crate::elements::{PADDING, Panel, callback, collapsible_panel, hr, markdown, markdown_with_id, node, note, plain_text, vertical_body};
use crate::run_record::summarize_run;

const PROCESS_PANEL_MAX: usize = 3000;

pub(super) enum Group<'s> {
    Text(TextPart),
    Tools(Vec<&'s CoreToolEntry>),
}

impl Group<'_> {
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(part) => Some(part.as_str()),
            Self::Tools(_) => None,
        }
    }
}

/// The blocks as the live card shows them: consecutive tools together, texts
/// split where an accepted input arrived.
pub(super) fn stream_groups(state: &CoreRunState, locale: Locale) -> Vec<Group<'_>> {
    let (mut groups, mut tools) = (Vec::with_capacity(state.blocks.len()), Vec::new());
    for block in &state.blocks {
        match block {
            CoreRunBlock::Tool(tool) => {
                if listed(tool) {
                    tools.push(tool);
                }
            }
            CoreRunBlock::Text(text) => {
                if !tools.is_empty() {
                    groups.push(Group::Tools(std::mem::take(&mut tools)));
                }
                groups.extend(text.parts(locale, state.web_sources.as_ref(), true).into_iter().map(Group::Text));
            }
        }
    }
    if !tools.is_empty() {
        groups.push(Group::Tools(tools));
    }
    groups
}

pub(super) fn stream_text_element_id(index: usize) -> String {
    format!("md_{index}")
}

/// How many streamed text elements (md_0, md_1, …) the live card shows now: an
/// owner's steer taken at this moment belongs right after them.
pub fn stream_text_count(state: &CoreRunState, locale: Locale) -> usize {
    stream_groups(state, locale).iter().filter_map(Group::text).filter(|text| !text.is_empty()).count()
}

fn whole_minutes(minutes: Option<f64>) -> Option<f64> {
    minutes.filter(|minutes| *minutes > 0.0).map(|minutes| number::round(minutes).max(1.0))
}

fn app_run_outcome(state: &CoreRunState) -> Option<RunOutcome> {
    let (reason, limit_minutes) = match state.status {
        RunStatus::RuntimeLimit => ("runtime_limit", whole_minutes(state.runtime_limit_minutes)),
        RunStatus::IdleTimeout => ("inactivity_timeout", whole_minutes(state.idle_timeout_minutes)),
        RunStatus::Interrupted => ("cancelled", None),
        _ => return None,
    };
    Some(RunOutcome { reason: reason.to_owned(), limit_minutes })
}

fn build_app_run_bundle(state: &mut CoreRunState) -> Option<RunBundle> {
    let run_outcome = app_run_outcome(state);
    let record = state.native_run.as_mut()?;
    Some(RunBundle {
        summary: summarize_run(record, state.status),
        entries: record.entries().to_vec(),
        background: false,
        goal_turn_ended: state.status == RunStatus::Done && state.goal_turn_ended,
        run_outcome,
    })
}

fn status_label(state: &CoreRunState, locale: Locale) -> Value {
    let key = match state.status {
        RunStatus::Running => "任务处理中...",
        RunStatus::Delivering => "正在交付结果...",
        RunStatus::Partial => "部分完成",
        RunStatus::Error => "执行失败",
        RunStatus::DeliveryError => "交付未完成",
        RunStatus::Interrupted => "已中断",
        RunStatus::RuntimeLimit => "已达运行时限",
        RunStatus::IdleTimeout => "无响应已自动终止",
        RunStatus::Done if state.goal_turn_ended => "本轮已结束",
        RunStatus::Done => "已完成",
    };
    markdown(format!("**{}**", host_t!(locale, key)))
}

/// `summary.content`. `answer` is the cleaned final answer.
fn card_summary(state: &CoreRunState, answer: &str, locale: Locale) -> String {
    let key = match state.status {
        RunStatus::Running => "任务处理中",
        RunStatus::Delivering => "正在交付结果",
        RunStatus::Error => "执行失败",
        RunStatus::Partial => "部分完成",
        RunStatus::DeliveryError => "交付未完成",
        RunStatus::Interrupted => "已中断",
        RunStatus::RuntimeLimit => "已达运行时限",
        RunStatus::IdleTimeout => "无响应已终止",
        RunStatus::Done if state.goal_turn_ended => "本轮已结束",
        RunStatus::Done if answer.is_empty() => "已完成",
        RunStatus::Done => return head16(answer, 80).to_owned(),
    };
    host_t!(locale, key)
}

/// Goal banner: when this run is an autonomous /goal pursuit, show the
/// objective up top so the card reads as "goal mode" (parity with Codex
/// /goal), not just a normal reply. Persists across running →
/// done/interrupted.
fn push_goal_banner(state: &CoreRunState, locale: Locale, elements: &mut Vec<Value>) {
    let objective = trim(state.goal_objective.as_deref().unwrap_or(""));
    if !objective.is_empty() {
        let text = host_t!(locale, "🎯 **目标:** {0}", truncate(objective, 120));
        elements.push(markdown_with_id(text, Some("run_goal_banner".to_owned())));
    }
}

fn runtime_limit_text(locale: Locale, minutes: f64, progress: bool) -> String {
    match (minutes > 0.0, progress) {
        (true, true) => host_t!(
            locale,
            "本轮达到 {0} 分钟运行上限已自动停止（非崩溃）。以上仅是停止前的最后进展，并非最终结果，其中提到的下一步并未继续执行。原会话和已完成工作已保留；请先核对已完成步骤，再在本对话发送消息继续剩余工作，无需盲目重跑已完成操作。",
            minutes
        ),
        (true, false) => {
            host_t!(locale, "本轮达到 {0} 分钟运行上限已自动停止（非崩溃）。原会话已保留；请在本对话发送消息继续处理剩余工作。", minutes)
        }
        (false, true) => host_t!(
            locale,
            "本轮达到配置的运行上限已自动停止（非崩溃）。以上仅是停止前的最后进展，并非最终结果，其中提到的下一步并未继续执行。原会话和已完成工作已保留；请先核对已完成步骤，再在本对话发送消息继续剩余工作，无需盲目重跑已完成操作。"
        ),
        (false, false) => host_t!(locale, "本轮达到配置的运行上限已自动停止（非崩溃）。原会话已保留；请在本对话发送消息继续处理剩余工作。"),
    }
}

fn idle_timeout_text(locale: Locale, minutes: f64, progress: bool) -> String {
    if progress {
        host_t!(
            locale,
            "{0} 分钟无响应，已自动终止（以上仅是停止前的最后进展，并非最终结果；原会话和已完成工作已保留，请先核对已完成步骤，再在本对话继续剩余工作）",
            minutes
        )
    } else {
        host_t!(locale, "{0} 分钟无响应，已自动终止", minutes)
    }
}

/// How the run stopped, or its error, at most `error_max` units of it.
fn terminal_notice(state: &CoreRunState, locale: Locale, progress: bool, error_max: usize) -> Option<Value> {
    let stop = match state.status {
        RunStatus::Interrupted => format!("_⏹ {}_", host_t!(locale, "已被中断")),
        RunStatus::RuntimeLimit => format!("_⏱ {}_", runtime_limit_text(locale, state.runtime_limit_minutes.unwrap_or(0.0), progress)),
        RunStatus::IdleTimeout => format!("_⏱ {}_", idle_timeout_text(locale, state.idle_timeout_minutes.unwrap_or(0.0), progress)),
        RunStatus::Error | RunStatus::Partial | RunStatus::DeliveryError if !trim(&state.error_text).is_empty() => {
            let mut text = String::new();
            if state.status == RunStatus::Partial {
                text = format!("{}\n\n", host_t!(locale, "引擎在输出内容后失败，以上内容可能不完整。"));
            }
            text.push_str(trim(&state.error_text));
            return Some(markdown(format!("⚠️ {}", truncate(&text, error_max))));
        }
        _ => return None,
    };
    Some(notice(stop, state, "run_stop_notice"))
}

/// A note whose id tells the App which part its own run view replaces.
fn notice(text: String, state: &CoreRunState, id: &str) -> Value {
    let mut element = note(text);
    if state.native_run.is_some() {
        element = crate::elements::with(element, "element_id", id);
    }
    element
}

fn empty_notice(locale: Locale) -> Value {
    markdown(format!("_{}_", host_t!(locale, "（未返回内容）")))
}

/// The 停止 button every running card carries — shared by the full and compact
/// renders so degrading mid-run never takes away the operator's stop control.
fn stop_button(state: &CoreRunState, locale: Locale) -> Value {
    node! {
        "tag": "button",
        "text": plain_text(host_t!(locale, "停止")),
        "type": "danger",
        "behaviors": callback(node! {
            "cctb_lark": "stop",
            "conversationKey": state.conversation_key.as_str(),
            "bridgeChatType" ?: state.bridge_chat_type.map(|kind| kind.as_str()),
        }),
    }
}

fn card(state: &mut CoreRunState, answer: &str, locale: Locale, live: bool, elements: Vec<Value>) -> Card {
    let config = if live {
        // Feishu's native typewriter defaults, kept because the card's JSON
        // stays the same: 25ms × 3 chars ≈ 120 chars/s.
        let every = |value: i64| node! { "default": value, "android": value, "ios": value, "pc": value };
        node! {
            "streaming_mode": true,
            "streaming_config": node! { "print_frequency_ms": every(25), "print_step": every(3), "print_strategy": "fast" },
            "update_multi": true,
            "summary": node! { "content": card_summary(state, answer, locale) },
        }
    } else {
        node! { "streaming_mode": false, "update_multi": true, "summary": node! { "content": card_summary(state, answer, locale) } }
    };
    let body = node! { "schema": "2.0", "config": config, "body": vertical_body(PADDING, elements) };
    Card { body, run: build_app_run_bundle(state) }
}

/// Ends the journal when the status is final, as `summarize_run` does.
pub fn render_core_run_card(state: &mut CoreRunState, locale: Locale) -> Card {
    let running = state.status == RunStatus::Running;
    let mut elements = vec![status_label(state, locale)];
    push_goal_banner(state, locale, &mut elements);
    push_background_note(state, locale, &mut elements);

    let answer = if running { String::new() } else { terminal_card_answer_text(state, locale) };
    if running {
        // While the task runs, show the live process in full: thinking, every
        // text span, and tool panels interleaved as they happen.
        if !trim(&state.reasoning.content).is_empty() {
            elements.push(collapsible_panel(Panel {
                title: host_t!(locale, if state.reasoning.active { "🧠 思考中" } else { "🧠 思考完成 · 点击查看" }),
                expanded: state.reasoning.active,
                color: "grey",
                body: state.reasoning.content.clone(),
            }));
        }
        elements.extend(todo_plan_panel(state.plan.as_ref(), locale, true));
        let mut stream_text_index = 0;
        for group in stream_groups(state, locale) {
            match group {
                // A stable element_id lets the App keep the parsed text of an
                // element while another one grows.
                Group::Text(text) => {
                    if !text.as_str().is_empty() {
                        elements.push(markdown_with_id(text.as_str(), Some(stream_text_element_id(stream_text_index))));
                        stream_text_index += 1;
                    }
                }
                Group::Tools(tools) => render_tool_group(&tools, locale, &mut elements),
            }
        }
    } else {
        // Once engine output is final, condense: show the answer prominently
        // and fold the whole process (thinking + every tool call) into one
        // collapsed panel, so the card doesn't become a giant scroll of
        // intermediate steps.
        elements.extend(terminal_card_answer_elements(state, &answer, locale, false));
        elements.extend(todo_plan_panel(state.plan.as_ref(), locale, false));
        elements.extend(condensed_process_panel(state, locale, &answer));
    }

    let progress = !trim(&answer).is_empty();
    match terminal_notice(state, locale, progress, CORE_CARD_ANSWER_MAX) {
        Some(notice) => elements.push(notice),
        None if state.status == RunStatus::Done && elements.len() == 1 => elements.push(empty_notice(locale)),
        None => {}
    }
    if running {
        if let Some(footer) = state.footer {
            let key = match footer {
                Footer::Thinking => "🧠 正在思考",
                Footer::Compacting => "正在压缩上下文",
                Footer::Checkpointing => "正在整理上下文摘要",
                Footer::ToolRunning => "🧰 正在调用工具",
                Footer::Streaming => "✍️ 正在输出",
            };
            elements.push(notice(host_t!(locale, key), state, "run_legacy_footer"));
        }
        elements.push(hr());
        elements.push(stop_button(state, locale));
    }
    card(state, &answer, locale, running, elements)
}

fn push_background_note(state: &CoreRunState, locale: Locale, elements: &mut Vec<Value>) {
    let Some(record) = state.native_run.as_ref().filter(|_| state.status == RunStatus::Done) else { return };
    let named = |name: &'static str| record.entries().iter().filter(move |entry| entry.name.as_deref() == Some(name)).map(|entry| entry.call_id.as_deref());
    let mut started: HashSet<Option<&str>> = named("background_task_started").collect();
    for id in named("background_task_finished") {
        started.remove(&id);
    }
    if !started.is_empty() {
        let key = if state.group_discussion {
            "本轮回复结束时，仍有 {0} 个后台任务未收到结束回执。"
        } else {
            "本轮回复结束时，仍有 {0} 个后台任务未收到结束回执。后续回报将单独显示。"
        };
        elements.push(markdown_with_id(host_t!(locale, key, started.len()), Some("run_background_note".to_owned())));
    }
}

/// A single collapsed panel summarizing a finished turn's process — thinking,
/// intermediate narration, and tool calls in order. The final answer is shown
/// above the panel, so the matching text block is skipped here (no
/// duplication); any earlier narration is preserved (foldable) rather than
/// dropped.
fn condensed_process_panel(state: &CoreRunState, locale: Locale, answer: &str) -> Option<Value> {
    let mut parts = Vec::new();
    let reasoning = trim(&state.reasoning.content);
    if !reasoning.is_empty() {
        parts.push(format!("🧠 {}", truncate(reasoning, 600)));
    }
    let texts = ProcessTexts::new(state, answer, locale);
    let mut tool_count = 0;
    for (index, block) in state.blocks.iter().enumerate() {
        match block {
            CoreRunBlock::Tool(tool) if listed(tool) => {
                tool_count += 1;
                parts.push(format!("- {}", tool_header(tool)));
            }
            CoreRunBlock::Tool(_) => {}
            CoreRunBlock::Text(text) => parts.extend(texts.visible(state, index, text, answer, locale)),
        }
    }
    if parts.is_empty() {
        return None;
    }
    let title = host_t!(locale, "过程");
    let title = if tool_count > 0 { format!("{title} · {}", steps(locale, tool_count)) } else { title };
    let body = match state.native_run.as_ref() {
        Some(record) if joined_len(&parts) > PROCESS_PANEL_MAX => recent_process(&parts, record.truncated, locale),
        _ => parts.join("\n\n"),
    };
    Some(collapsible_panel(Panel { title, expanded: false, color: "grey", body: truncate(&body, PROCESS_PANEL_MAX) }))
}

fn joined_len(parts: &[String]) -> usize {
    parts.iter().map(|part| len16(part) + 2).sum::<usize>() - 2
}

/// Native details retain the complete bounded journal. Quoted/older cards must
/// not imply that a silent prefix truncation is the whole process.
fn recent_process(parts: &[String], truncated: bool, locale: Locale) -> String {
    let notice = |shown: usize| {
        let key = if truncated {
            "最近的过程摘要（{0}/{1} 项）；其余已保留记录请在原消息的“运行过程”中查看。本次过程记录已达采集上限。"
        } else {
            "最近的过程摘要（{0}/{1} 项）；其余已保留记录请在原消息的“运行过程”中查看。"
        };
        host_t!(locale, key, shown, parts.len())
    };
    let budget = PROCESS_PANEL_MAX - len16(&notice(parts.len())) - 2;
    let (mut shown, mut length) = (0, 0);
    for part in parts.iter().rev() {
        let size = len16(part) + if shown > 0 { 2 } else { 0 };
        if length + size > budget {
            break;
        }
        shown += 1;
        length += size;
    }
    let recent = match (shown, parts.last()) {
        (0, Some(last)) => truncate(last, budget - 1),
        _ => parts[parts.len() - shown..].join("\n\n"),
    };
    format!("{}\n\n{recent}", notice(shown.max(1)))
}

/// A shorter card: status + final answer (+ terminal marker), with no
/// tool/reasoning history.
pub fn render_core_run_card_compact(state: &mut CoreRunState, locale: Locale) -> Card {
    let running = state.status == RunStatus::Running;
    let mut elements = vec![status_label(state, locale)];
    push_goal_banner(state, locale, &mut elements);
    let answer = terminal_card_answer_text(state, locale);
    elements.extend(terminal_card_answer_elements(state, &answer, locale, true));
    let progress = !running && !trim(&answer).is_empty();
    match terminal_notice(state, locale, progress, 600) {
        Some(notice) => elements.push(notice),
        None if state.status == RunStatus::Done && answer.is_empty() => elements.push(empty_notice(locale)),
        None => {}
    }
    if running {
        // Same Stop element the full card carries: degrading a long turn must
        // not take away the operator's only in-card way to stop it.
        elements.push(hr());
        elements.push(stop_button(state, locale));
    }
    card(state, &answer, locale, false, elements)
}

/// The smallest possible terminal card: just the status (+ a note that the full
/// reply was sent as a separate message). finalize uses it as the last card
/// resort so the card can ALWAYS leave the "running" state, even when the full
/// and compact renders are both rejected.
pub fn render_core_run_card_minimal(state: &mut CoreRunState, locale: Locale) -> Card {
    let mut elements = vec![status_label(state, locale)];
    elements.push(terminal_notice(state, locale, false, 400).unwrap_or_else(|| {
        let key = if state.status == RunStatus::Delivering { "_完整回复正在下方交付。_" } else { "_完整回复见下方消息。_" };
        note(host_t!(locale, key))
    }));
    let answer = if state.status == RunStatus::Done { terminal_card_answer_text(state, locale) } else { String::new() };
    card(state, &answer, locale, false, elements)
}
