//! What of the run's text a card shows.
use tb_engine_api::Locale;
use tb_js::Value;
use tb_js::string::{head16, join_present, trim};

use tb_cards::card_renderer::{CoreRunBlock, CoreRunState, TextBlock, clean_card_text};

pub(super) fn visible_progress_segments(state: &CoreRunState, locale: Locale) -> Vec<String> {
    let texts = state.blocks.iter().filter_map(CoreRunBlock::text).map(|block| clean_card_text(block.content(), locale));
    texts.map(|text| trim(&text).to_owned()).filter(|text| !text.is_empty()).collect()
}

/// Whether `visible_progress_segments` finds anything. Asked for every live
/// card, so finished blocks come first: they keep their cleaned text.
pub(super) fn has_visible_progress(state: &CoreRunState, locale: Locale) -> bool {
    let shows = |block: &TextBlock| {
        if state.web_sources.is_none() {
            !trim(&block.cleaned(locale, None, false)).is_empty()
        } else {
            !trim(&clean_card_text(block.content(), locale)).is_empty()
        }
    };
    let texts = || state.blocks.iter().filter_map(CoreRunBlock::text);
    texts().any(|block| !block.streaming && shows(block)) || texts().any(|block| block.streaming && shows(block))
}

pub(super) fn collect_card_text(node: &Value) -> String {
    match node {
        Value::Array(items) => join_filled(items.iter().map(collect_card_text)),
        Value::Object(fields) => {
            let own = ["content", "text"].into_iter().filter_map(|key| fields.get(key)?.as_str()).map(str::to_owned);
            let nested = ["elements", "columns"].into_iter().filter_map(|key| fields.get(key)).filter(|value| value.is_array()).map(collect_card_text);
            join_filled(own.chain(nested))
        }
        _ => String::new(),
    }
}

fn join_filled(parts: impl Iterator<Item = String>) -> String {
    join_present(parts, "\n")
}

/// The assistant texts that a card shows. `has_progress`: whether the run had
/// any when the card was rendered; asked only if it matters.
pub(super) fn rendered_progress_segments(body: &Value, error_text: &str, has_progress: impl FnOnce() -> bool) -> Vec<String> {
    const SKIPPED_IDS: [&str; 4] = ["run_goal_banner", "run_background_note", "run_stop_notice", "run_legacy_footer"];
    let Some(elements) = body["body"]["elements"].as_array() else { return Vec::new() };
    let error_needle = head16(trim(error_text), 80);
    let shown = |element: &Value| {
        // Footers (`正在输出`), stop notices, and delivery notes all render as notes
        // (`text_size: "notation"`), never actual assistant progress prose.
        if element["tag"] != "markdown" || element["text_size"] == "notation" {
            return None;
        }
        if element["element_id"].as_str().is_some_and(|id| SKIPPED_IDS.contains(&id)) {
            return None;
        }
        let content = trim(element["content"].as_str()?);
        if !error_needle.is_empty() && content.starts_with("⚠️ ") && content.contains(error_needle) {
            return None;
        }
        let content = trim(strip_rolling_preview_banner(content));
        (!content.is_empty()).then(|| content.to_owned())
    };
    let rendered: Vec<String> = elements.iter().skip(1).filter_map(shown).collect();
    if rendered.is_empty() || !has_progress() { Vec::new() } else { rendered }
}

/// `content.replace(/^_…[^_\n]*…_\n\n/, "")`
fn strip_rolling_preview_banner(content: &str) -> &str {
    let banner = content.strip_prefix("_…").and_then(|rest| rest.split_once('_'));
    let after = banner.filter(|(label, _)| label.ends_with('…') && !label.contains('\n')).and_then(|(_, after)| after.strip_prefix("\n\n"));
    after.unwrap_or(content)
}

pub(super) fn unpublished_progress_delta(full: &str, published: &str) -> String {
    match full.strip_prefix(published) {
        Some(rest) if !published.is_empty() => trim(rest).to_owned(),
        _ => full.to_owned(),
    }
}
