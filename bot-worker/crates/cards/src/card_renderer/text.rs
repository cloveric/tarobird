//! Cleaning engine text for display.
use std::borrow::Cow;

use tb_engine_api::Locale;
use tb_js::re;
use tb_js::string::{head16, len16, trim};
use tb_media::codex_file_citations::render_codex_file_citations;
use tb_media::codex_web_citations::{CodexWebCitationOptions, CodexWebSources, render_codex_web_citations};
use tb_media::shared::cron_tags::strip_cron_add_tags;
use tb_media::shared::delivery_tags::{strip_delivery_tags, strip_invalid_delivery_pseudo_tags};
use tb_media::shared::tool_tags::strip_core_tool_tags;

/// `CodexWebCitationOptions`
#[derive(Clone, Copy, Default)]
pub struct CleanOptions<'a> {
    pub sources: Option<&'a CodexWebSources>,
    pub streaming: bool,
    pub preserve_unresolved: bool,
}

/// `cleanCardText(content, locale)`
pub fn clean_card_text(content: &str, locale: Locale) -> String {
    clean_card_text_with(content, locale, CleanOptions::default())
}

/// The text as a person sees it: without delivery, tool and reminder tags, and
/// with citations as links.
pub fn clean_card_text_with(content: &str, locale: Locale, options: CleanOptions) -> String {
    let stripped = strip_invalid_delivery_pseudo_tags(&strip_cron_add_tags(&strip_core_tool_tags(&strip_delivery_tags(content))));
    // agy ends the reply of a finished native /goal with this comment. The
    // App's Markdown does not show it, but previews, notifications and a reply
    // read by another Bot are plain text.
    let stripped = if stripped.contains("GOAL_COMPLETE") { re!(r"\s*<!--\s*GOAL_COMPLETE\s*-->\s*$").replace(&stripped, "") } else { stripped };
    let text = render_codex_web_citations(
        &render_codex_file_citations(&stripped, locale, options.streaming),
        locale,
        CodexWebCitationOptions { sources: options.sources, streaming: options.streaming, preserve_unresolved: options.preserve_unresolved },
    );
    trim(&normalize_rich_markdown(&text)).to_owned()
}

/// A fenced ```` ```file:name ```` block is a "deliver this as a file"
/// directive, not card prose: `clean_card_text` doesn't strip it (it would
/// render as a raw code block), and the plain-text path delivers it correctly.
/// Cards decline such bodies so the block can't be both attached AND echoed in
/// a card.
pub fn has_core_file_block_directive(text: &str) -> bool {
    text.contains("```file:") && re!(r"```file:[^\n`]+\n[\s\S]*?```").test(text)
}

/// `s.length <= max ? s : s.slice(0, max) + "…"`, never inside a character.
pub(crate) fn truncate(text: &str, max: usize) -> String {
    let head = head16(text, max);
    if head.len() == text.len() { text.to_owned() } else { format!("{head}…") }
}

/// The home folder as `~`.
pub(crate) fn shorten_path(path: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    match path.strip_prefix(home.as_str()) {
        Some(rest) if !home.is_empty() => format!("~{rest}"),
        _ => path.to_owned(),
    }
}

const MATH_SYMBOLS: [(&str, &str); 44] = [
    ("rightarrow", "→"),
    ("Rightarrow", "⇒"),
    ("leftarrow", "←"),
    ("Leftarrow", "⇐"),
    ("leftrightarrow", "↔"),
    ("Leftrightarrow", "⇔"),
    ("to", "→"),
    ("div", "÷"),
    ("times", "×"),
    ("cdot", "·"),
    ("approx", "≈"),
    ("sim", "∼"),
    ("neq", "≠"),
    ("ne", "≠"),
    ("le", "≤"),
    ("leq", "≤"),
    ("ge", "≥"),
    ("geq", "≥"),
    ("pm", "±"),
    ("infty", "∞"),
    ("alpha", "α"),
    ("beta", "β"),
    ("gamma", "γ"),
    ("theta", "θ"),
    ("lambda", "λ"),
    ("mu", "μ"),
    ("pi", "π"),
    ("rho", "ρ"),
    ("sigma", "σ"),
    ("tau", "τ"),
    ("phi", "φ"),
    ("omega", "ω"),
    ("Gamma", "Γ"),
    ("Delta", "Δ"),
    ("Theta", "Θ"),
    ("Lambda", "Λ"),
    ("Pi", "Π"),
    ("Sigma", "Σ"),
    ("Phi", "Φ"),
    ("Omega", "Ω"),
    ("delta", "δ"),
    ("sum", "∑"),
    ("prod", "∏"),
    ("int", "∫"),
];

const MATH_LAYOUT: [&str; 15] =
    ["text", "textrm", "mathrm", "operatorname", "mathit", "mathbf", "textbf", "boldsymbol", "boxed", "overline", "underline", "frac", "sqrt", "left", "right"];

fn math_symbol(command: &str) -> Option<&'static str> {
    MATH_SYMBOLS.iter().find(|(name, _)| *name == command).map(|(_, symbol)| *symbol)
}

fn can_normalize_math(body: &str, require_command: bool) -> bool {
    // A paired-dollar match can span currency around a Windows path. Treating
    // path components as TeX commands corrupts both the path and dollar values.
    if re!(r"[A-Za-z]:\\").test(body) {
        return false;
    }
    let mut any = false;
    for command in re!(r"\\([A-Za-z]+)(?![A-Za-z])").find_iter(body) {
        any = true;
        if math_symbol(command.at(1)).is_none() && !MATH_LAYOUT.contains(&command.at(1)) {
            return false;
        }
    }
    // Preserve escaped prose citations such as `\[1\]`; bracketed arithmetic
    // without TeX commands still has an operator and remains readable.
    any || !require_command && body.contains(['=', '<', '>', '+', '*', '/', '^', '_', '×', '÷', '≈', '≤', '≥', '→', '←', '±', '∞', '√'])
}

fn normalize_math_body(body: &str) -> String {
    let mut output = body.to_owned();
    // Unwrap the subset agents commonly use for units and emphasis. Iterate so
    // nested forms such as `\mathbf{15.4 \text{万元/吨}}` become valid Markdown.
    for _ in 0..8 {
        let mut next = re!(r"\\(?:text|textrm|mathrm|operatorname|mathit)\s*\{([^{}]*)\}").replace_all(&output, "$1");
        next = re!(r"\\(?:mathbf|textbf|boldsymbol)\s*\{([^{}]*)\}").replace_all(&next, "**$1**");
        next = re!(r"\\(?:boxed|overline|underline)\s*\{([^{}]*)\}").replace_all(&next, "$1");
        next = re!(r"\\frac\s*\{([^{}]*)\}\s*\{([^{}]*)\}").replace_all(&next, "($1)/($2)");
        next = re!(r"\\sqrt\s*\{([^{}]*)\}").replace_all(&next, "√($1)");
        if next == output {
            break;
        }
        output = next;
    }
    output = re!(r"\\(?:left|right)\b").replace_all(&output, "");
    // Longest name first, so that `\leftarrow` is not read as `\le`. A command
    // that goes on in letters is another one and stays.
    output = re!(r"\\([A-Za-z]+)").replace_all_with(&output, |found| math_symbol(found.at(1)).unwrap_or(found.at(0)).to_owned());
    output = re!(r"\\[,;:!]\s*").replace_all(&output, " ");
    output = re!(r"\\([%#$&_{}])").replace_all(&output, "$1");
    output = re!(r"([_^])\{([^{}]+)\}").replace_all_with(&output, |found| {
        let (marker, value) = (found.at(1), found.at(2));
        if len16(value) == 1 { format!("{marker}{value}") } else { format!("{marker}({value})") }
    });
    output = output.replace(['{', '}'], "").replace('~', " ");
    trim(&re!(r"\s+").replace_all(&output, " ")).to_owned()
}

fn normalize_unsupported_math(text: &str) -> String {
    let render = |found: &tb_js::regex::Caps| {
        if can_normalize_math(found.at(1), false) { normalize_math_body(found.at(1)) } else { found.at(0).to_owned() }
    };
    let text = re!(r"\$\$([^$\n]+)\$\$").replace_all_with(text, render);
    // Paired dollar signs are also used for currency. Only treat the inline
    // form as math when it contains an actual TeX command. If the closing
    // delimiter is immediately followed by a digit, both dollar signs are
    // currency prefixes around a TeX arrow (for example "$5 \\to $10").
    let text = re!(r"\$([^$\n]*\\[A-Za-z]+[^$\n]*)\$").replace_all_with(&text, |found| {
        let body = found.at(1);
        if !can_normalize_math(body, true) {
            return found.at(0).to_owned();
        }
        let digit_follows = text.as_bytes().get(found.end()).is_some_and(u8::is_ascii_digit);
        if digit_follows && re!(r"^\s*\d").test(body) { format!("${} $", normalize_math_body(body)) } else { normalize_math_body(body) }
    });
    let text = re!(r"\\\(([^\n]+?)\\\)").replace_all_with(&text, render);
    re!(r"\\\[([^\n]+?)\\\]").replace_all_with(&text, render)
}

fn normalize_prose<'t>(text: &'t str, rich: bool) -> Cow<'t, str> {
    let mut text = if rich || !text.contains(['$', '\\']) { Cow::Borrowed(text) } else { Cow::Owned(normalize_unsupported_math(text)) };
    // CommonMark cannot open emphasis when ** is followed by punctuation and
    // preceded by ordinary text. Put the emphasis inside the quote instead.
    if text.contains("**“") {
        text = re!(r"\*\*“([^*\n]+)”\*\*").replace_all(&text, "“**$1**”").into();
    }
    if text.contains("**‘") {
        text = re!(r"\*\*‘([^*\n]+)’\*\*").replace_all(&text, "‘**$1**’").into();
    }
    if text.contains("**\"") {
        text = re!(r#"\*\*"([^*\n"]+)"\*\*"#).replace_all(&text, "\"**$1**\"").into();
    }
    text
}

fn normalize_outside_inline_code<'t>(line: &'t str, rich: bool) -> Cow<'t, str> {
    if !line.contains('`') {
        return normalize_prose(line, rich);
    }
    let run = |from: usize| line.as_bytes()[from..].iter().take_while(|byte| **byte == b'`').count();
    let (mut output, mut cursor) = (String::with_capacity(line.len()), 0);
    while cursor < line.len() {
        let Some(open) = line[cursor..].find('`').map(|found| cursor + found) else {
            output.push_str(&normalize_prose(&line[cursor..], rich));
            break;
        };
        output.push_str(&normalize_prose(&line[cursor..open], rich));
        let length = run(open);
        let mut from = open + length;
        // The end is a run of exactly as many marks. As in the original, a
        // longer run is skipped by one mark more than its opening has.
        let close = loop {
            let Some(found) = line.get(from..).and_then(|rest| rest.find(&line[open..open + length])).map(|found| from + found) else {
                break None;
            };
            if line.as_bytes().get(found + length) != Some(&b'`') {
                break Some(found);
            }
            from = found + length + 1;
        };
        let Some(close) = close else {
            output.push_str(&line[open..]);
            break;
        };
        cursor = close + length;
        output.push_str(&line[open..cursor]);
    }
    output.into()
}

#[derive(PartialEq)]
struct Fence {
    marker: u8,
    length: usize,
    quote_depth: usize,
}

fn fence_line(line: &str) -> Option<(Fence, &str)> {
    if !line.contains("```") && !line.contains("~~~") {
        return None;
    }
    let found = re!(r"^[ \t]{0,3}((?:>[ \t]?)*)(`{3,}|~{3,})(.*)$").exec(line)?;
    let run = found.at(2);
    let fence = Fence { marker: run.as_bytes()[0], length: run.len(), quote_depth: found.at(1).matches('>').count() };
    Some((fence, found.at(3)))
}

/// Calls `visit(line, outside)` for every line; `outside` is false for the
/// lines of a code block, fences included.
fn each_line(text: &str, mut visit: impl FnMut(&str, bool)) {
    let mut fence: Option<Fence> = None;
    for line in text.split('\n') {
        let found = fence_line(line);
        let outside = match (&fence, found) {
            (Some(open), found) => {
                if found.is_some_and(|(line, rest)| {
                    line.marker == open.marker && line.length >= open.length && line.quote_depth == open.quote_depth && trim(rest).is_empty()
                }) {
                    fence = None;
                }
                false
            }
            (None, Some((line, _))) => {
                fence = Some(line);
                false
            }
            (None, None) => true,
        };
        visit(line, outside);
    }
}

/// `normalizeCoreMarkdown(text, true)`, for cards. The App supports real
/// headings and math; the downgrade below must not erase their semantics
/// before the shared Markdown reader sees them.
pub fn normalize_rich_markdown(text: &str) -> String {
    // Only `**` before a quotation mark is ever changed.
    if !["**“", "**‘", "**\""].iter().any(|mark| text.contains(mark)) {
        return text.to_owned();
    }
    let mut output = String::with_capacity(text.len());
    each_line(text, |line, outside| {
        output.push_str(if outside { normalize_outside_inline_code(line, true) } else { line.into() }.as_ref());
        output.push('\n');
    });
    output.pop();
    output
}

/// `normalizeCoreMarkdown(text)`: Markdown for messages, without headings and
/// TeX.
pub fn normalize_core_markdown(text: &str) -> String {
    let mut output: Vec<Cow<str>> = Vec::new();
    // `each_line` cannot lend its lines, so they are copied where kept.
    each_line(text, |line, outside| {
        if !outside {
            output.push(line.to_owned().into());
            return;
        }
        let mut line = normalize_outside_inline_code(line, false).into_owned();
        if line.contains('#') {
            line = re!(r"^[ \t]{0,3}((?:>[ \t]?)*)#{1,6}[ \t]+(.+?)(?:[ \t]+#+)?[ \t]*$").replace_with(&line, |found| {
                let (quote, title) = (found.at(1), trim(found.at(2)));
                // Don't wrap in ** when the title already contains a ** span
                // (fully bold, or an inner bold like `…的**逐笔成交明细**`) — an
                // outer ** would create unbalanced/nested markers. Drop the
                // heading marker and keep the text.
                if title.contains("**") { format!("{quote}{title}") } else { format!("{quote}**{title}**") }
            });
        }
        // A line of '=' characters turns the preceding line into a Setext H1
        // in Feishu. Escape the first marker while preserving divider-like
        // output.
        if line.contains("===") {
            line = re!(r"^([ \t]{0,3}(?:>[ \t]?)*)(={3,})[ \t]*$").replace(&line, "$1\\$2");
        }
        if line.is_empty() && output.last().is_some_and(|last| last.is_empty()) {
            return;
        }
        output.push(line.into());
    });
    output.join("\n")
}
