//! /thinking, /name, /session, /copy, /compact, /trust, /fork, /clone, /new and /reload
use tb_js::json::number_text;
use tb_js::string::{group_digits, to_fixed, trim};
use tb_js::{Res, number, re};
use tb_locale::{Locale, host_t};

use super::select::{ListItem, PickInput, SingleAnswer, ask, chosen, listing, pick};
use super::{PiCommandChoice, PiCommandQuestion, Reply, Run, one_line};
use crate::pi_native_types::PiNativeProjectTrust;

async fn apply_level(run: &Run, level: &str) -> Res<Reply> {
    let next = run.call(run.controls().set_thinking_level(run.session_id(), Some(level))).await?;
    Ok(Reply::new((run.t.thinking_set)(&next.thinking_level)))
}

pub(super) async fn thinking_command(run: &Run, args: &str) -> Res<Reply> {
    let t = run.t;
    let state = run.call(run.controls().get_state(run.session_id())).await?;
    let levels = &state.available_thinking_levels;
    if !args.is_empty() {
        // Pi matches the level case-insensitively and reports the available set otherwise (interactive-mode.ts:5344-5349).
        let wanted = args.to_lowercase();
        return match levels.iter().find(|level| level.to_lowercase() == wanted) {
            Some(level) => apply_level(run, level).await,
            None => Ok(Reply::new((t.thinking_unknown)(args, &levels.join(", ")))),
        };
    }
    if levels.len() <= 1 && levels.first().is_none_or(|level| level == "off") {
        return Ok(Reply::new(t.thinking_unsupported));
    }
    if run.context.ask.is_none() {
        return Ok(Reply::new((t.thinking_list)(&state.thinking_level, &levels.join(", "))));
    }
    let options = levels.iter().map(|level| PiCommandChoice::new(level, level).described((*level == state.thinking_level).then(|| t.current.to_owned())));
    let question = PiCommandQuestion {
        title: t.thinking_title.to_owned(),
        message: Some(t.thinking_message.to_owned()),
        options: options.collect(),
        ..PiCommandQuestion::default()
    };
    let picked = match ask(run, question).await? {
        SingleAnswer::Cancelled => return Ok(Reply::new(t.cancelled)),
        SingleAnswer::Value(value) => value,
        SingleAnswer::Text(text) => trim(&text).to_lowercase(),
    };
    if levels.contains(&picked) { apply_level(run, &picked).await } else { Ok(Reply::new((t.thinking_unknown)(&picked, &levels.join(", ")))) }
}

pub(super) async fn name_command(run: &Run, args: &str) -> Res<Reply> {
    let t = run.t;
    if args.is_empty() {
        let state = run.call(run.controls().get_state(run.session_id())).await?;
        let name = state.session_name.filter(|name| !name.is_empty());
        return Ok(Reply::new(name.map_or_else(|| t.name_usage.to_owned(), |name| (t.name_show)(&name))));
    }
    run.call(run.controls().set_session_name(run.session_id(), args)).await?;
    let state = run.call(run.controls().get_state(run.session_id())).await?;
    Ok(Reply::new((t.name_set)(state.session_name.as_deref().unwrap_or(args))))
}

fn format_cost(value: f64) -> String {
    if !value.is_finite() || value <= 0.0 {
        return "$0".to_owned();
    }
    if value >= 1.0 {
        return format!("${}", to_fixed(value, 2));
    }
    let digits = to_fixed(value, 4);
    let digits = digits.trim_end_matches('0');
    format!("${}", digits.strip_suffix('.').unwrap_or(digits))
}

pub(super) async fn session_command(run: &Run) -> Res<Reply> {
    let t = run.t;
    let loaded = async {
        let state = run.start(|controls, id| Box::pin(async move { controls.get_state(&id).await }));
        let stats = run.start(|controls, id| Box::pin(async move { controls.get_stats(&id).await }));
        futures_util::try_join!(state, stats)
    };
    let (state, stats) = run.call(loaded).await?;
    let selected = state.model.as_ref().map(|model| format!("{}/{}", model.provider, model.model_id));
    let tokens = &stats.tokens;
    let running = match (state.is_compacting, state.is_streaming) {
        (true, _) => t.state_compacting,
        (_, true) => t.state_running,
        _ => t.state_idle,
    };
    let mut lines = vec![
        (t.session_title)(&state.session_id, state.session_name.as_deref()),
        selected.as_ref().map_or_else(|| t.session_no_model.to_owned(), |model| (t.session_model)(model, &state.thinking_level)),
        (t.session_state)(running),
        (t.session_messages)(stats.total_messages, stats.user_messages, stats.assistant_messages, stats.tool_calls),
        (t.session_tokens)(tokens.input, tokens.output, tokens.cache_read, tokens.cache_write, tokens.total),
        (t.session_cost)(&format_cost(stats.cost_usd)),
    ];
    // As in Pi's terminal UI: a single line that only repeats the selected model's total adds nothing.
    let breakdown = stats.cost_by_model.as_deref().unwrap_or_default();
    if breakdown.len() > 1 || breakdown.first().is_some_and(|only| Some(&only.key) != selected.as_ref()) {
        for item in breakdown {
            let key = if item.key == "Tools/summaries" { t.session_cost_other.to_owned() } else { one_line(&item.key, 120) };
            lines.push((t.session_cost_by_model)(&key, &format_cost(item.cost_usd), &group_digits(item.tokens)));
        }
    }
    if let Some(context) = &stats.context {
        lines.push(match context.percent {
            None => (t.session_context_pending)(context.context_window),
            Some(percent) => (t.session_context)(&format!("{}%", number_text(number::round(percent * 10.0) / 10.0)), context.context_window),
        });
    }
    Ok(Reply::new(lines.join("\n")))
}

pub(super) async fn copy_command(run: &Run) -> Res<Reply> {
    let text = run.call(run.controls().get_last_assistant_text(run.session_id())).await?;
    Ok(Reply::new(text.filter(|text| !trim(text).is_empty()).unwrap_or_else(|| run.t.copy_none.to_owned())))
}

/// Whether `/compact` of Pi or OMP failed only because there was nothing to do.
pub fn is_pi_compaction_noop(message: &str) -> bool {
    matches!(message, "Nothing to compact (session too small)" | "Nothing to compact (session too small or already rolled over)" | "Already compacted")
}

pub fn pi_compaction_noop_text(message: &str, locale: impl Into<Option<Locale>>) -> String {
    let locale = locale.into();
    if message == "Already compacted" {
        host_t!(locale, "当前会话已经压缩，没有新的内容可压缩。")
    } else {
        host_t!(locale, "当前会话没有足够的内容可压缩。")
    }
}

pub(super) async fn compact_command(run: &Run, args: &str) -> Res<Reply> {
    let result = match run.call(run.controls().compact(run.session_id(), (!args.is_empty()).then_some(args))).await {
        Err(error) if is_pi_compaction_noop(error.message()) => return Ok(Reply::new(pi_compaction_noop_text(error.message(), run.context.locale))),
        result => result?,
    };
    Ok(Reply::new((run.t.compact_done)(result.tokens_before, result.estimated_tokens_after)))
}

// ---------------------------------------------------------------------------
// /trust
// ---------------------------------------------------------------------------

fn trust_status(run: &Run, trust: &PiNativeProjectTrust) -> String {
    let t = run.t;
    let recorded = match trust.decision.as_deref() {
        Some("yes") => t.trust_recorded_yes,
        Some("no") => t.trust_recorded_no,
        _ => t.trust_recorded_none,
    };
    let loaded = match trust.loaded {
        Some(true) => t.trust_loaded,
        Some(false) => t.trust_not_loaded,
        None => "",
    };
    run.sentences(&[recorded, loaded])
}

/// The terminal's `/trust` saves a decision to Pi's own trust.json and takes
/// effect after a restart (interactive-mode.ts:5509-5532). Here the answer is
/// kept for this Bot and workspace only; Pi's trust list is left alone.
pub(super) async fn trust_command(run: &Run, args: &str) -> Res<Reply> {
    let t = run.t;
    let trust = run.call(run.controls().get_project_trust(run.session_id())).await?;
    if !trust.has_project_files {
        return Ok(Reply::new(t.trust_no_files));
    }
    let decision = if args.is_empty() {
        let status = trust_status(run, &trust);
        if run.context.ask.is_none() {
            return Ok(Reply::new([t.trust_notice, &status, t.trust_hint].join("\n")));
        }
        let option =
            |label: &str, value: &str| PiCommandChoice::new(label, value).described((trust.decision.as_deref() == Some(value)).then(|| t.current.to_owned()));
        let question = PiCommandQuestion {
            title: t.trust_title.to_owned(),
            message: Some(run.sentences(&[t.trust_notice, &status])),
            options: vec![option(t.trust_yes, "yes"), option(t.trust_no, "no")],
            ..PiCommandQuestion::default()
        };
        match ask(run, question).await? {
            SingleAnswer::Value(value) if value == "yes" || value == "no" => value,
            SingleAnswer::Value(_) => return Ok(Reply::new(t.invalid_choice)),
            _ => return Ok(Reply::new(t.cancelled)),
        }
    } else {
        let word = args.to_lowercase();
        if word != "yes" && word != "no" {
            return Ok(Reply::new(t.trust_usage));
        }
        word
    };
    let yes = decision == "yes";
    if trust.decision.as_deref() == Some(&decision) && trust.loaded == Some(yes) {
        return Ok(Reply::new(if yes { t.trust_already_yes } else { t.trust_already_no }));
    }
    let next = run.call(run.controls().set_project_trust(run.session_id(), &decision)).await?;
    Ok(Reply::new(if yes { (t.trust_set_yes)(next.loaded) } else { t.trust_set_no.to_owned() }))
}

// ---------------------------------------------------------------------------
// /fork, /clone, /new, /reload
// ---------------------------------------------------------------------------

/// "3" is a position in the newest-first list; anything else is an entry id.
pub(super) fn select_by_argument<'a, T>(ordered: &'a [T], id: impl Fn(&T) -> &str, token: &str) -> Option<&'a T> {
    if re!(r"^\d{1,4}$").test(token)
        && let Some(entry) = token.parse::<usize>().ok().and_then(|position| ordered.get(position.checked_sub(1)?))
    {
        return Some(entry);
    }
    ordered.iter().find(|entry| id(entry) == token)
}

pub(super) async fn fork_command(run: &Run, args: &str) -> Res<Reply> {
    let t = run.t;
    let mut points = run.call(run.controls().list_fork_points(run.session_id())).await?;
    points.reverse();
    if points.is_empty() {
        return Ok(Reply::new(t.fork_none));
    }
    let label = |(id, text): &(String, String)| {
        let line = one_line(text, 80);
        if line.is_empty() { id.clone() } else { line }
    };
    let (id, text) = if !args.is_empty() {
        let token = args.split(tb_js::string::is_space).next().unwrap_or_default();
        match select_by_argument(&points, |(id, _)| id, token) {
            Some(point) => point.clone(),
            None => return Ok(Reply::new(t.rejected_not_found)),
        }
    } else if run.context.ask.is_none() {
        let lines = points.iter().enumerate().map(|(index, point)| format!("{}. {}", index + 1, label(point)));
        return Ok(Reply::new([t.fork_list_header, &listing(run, lines), t.fork_list_hint].join("\n")));
    } else {
        let items = points
            .iter()
            .map(|point| ListItem { choice: PiCommandChoice::new(label(point), &point.0), search: point.1.to_lowercase(), item: point.clone() })
            .collect();
        let picked = pick(run, PickInput { title: t.fork_title, message: t.fork_message, placeholder: t.fork_placeholder, items }).await?;
        match chosen(run, picked) {
            Ok(point) => point,
            Err(reply) => return Ok(reply),
        }
    };
    let result = run.call(run.controls().fork(run.session_id(), &id)).await?;
    if result.cancelled {
        return Ok(Reply::new(t.fork_cancelled));
    }
    Ok(Reply::replaced((t.fork_done)(if result.text.is_empty() { &text } else { &result.text }), result.session_id))
}

pub(super) async fn clone_command(run: &Run) -> Res<Reply> {
    let result = run.call(run.controls().clone_session(run.session_id())).await?;
    Ok(if result.cancelled { Reply::new(run.t.clone_cancelled) } else { Reply::replaced(run.t.clone_done, result.session_id) })
}

pub(super) async fn new_command(run: &Run) -> Res<Reply> {
    let result = run.call(run.controls().new_session(run.session_id())).await?;
    Ok(if result.cancelled { Reply::new(run.t.new_cancelled) } else { Reply::replaced(run.t.new_done, result.session_id) })
}

pub(super) async fn reload_command(run: &Run) -> Res<Reply> {
    run.call(run.controls().reload(run.session_id())).await?;
    Ok(Reply::new(run.t.reload_done))
}
