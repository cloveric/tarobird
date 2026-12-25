//! Translates Codex's native search controls (`cite` marks in private-use
//! characters) into Markdown links.
use std::collections::HashSet;
use std::rc::Rc;

use tb_engine_api::{Locale, WebSource};
use tb_js::re;
use tb_js::string::{head16, len16, trim};
use url::{Position, Url};

use crate::code_ranges::{lines_with_endings, quoted_fence, skip_quote_prefix};
use tb_locale::host_t;

const MAX_SOURCES: usize = 256;
const START: char = '\u{e200}';
const MARKER: &str = "\u{e200}cite\u{e202}";
const END: char = '\u{e201}';
const SEPARATOR: char = '\u{e202}';

#[derive(Clone, Debug, PartialEq)]
pub struct KnownSource {
    pub url: String,
    pub title: Option<String>,
}

/// Sources by protocol ID. A `None` entry is an ambiguous ID and must never
/// acquire a guessed URL. Cheap to clone; adding makes a new list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CodexWebSources(Rc<Vec<(String, Option<KnownSource>)>>);

impl CodexWebSources {
    /// `Object.hasOwn(sources, id) ? sources[id] : undefined`
    pub fn get(&self, id: &str) -> Option<&KnownSource> {
        self.0.iter().find(|(key, _)| key == id).and_then(|(_, source)| source.as_ref())
    }

    pub fn entries(&self) -> &[(String, Option<KnownSource>)] {
        &self.0
    }
}

struct SafeUrl {
    href: String,
    host: String,
}

fn safe_url(value: &str) -> Option<SafeUrl> {
    if len16(value) > 8192 || value.contains(|ch: char| ch <= ' ' || matches!(ch, '\u{7f}' | '<' | '>')) {
        return None;
    }
    let url = Url::parse(value).ok()?;
    if !matches!(url.scheme(), "https" | "http") || !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty()) {
        return None;
    }
    // Brackets around an IPv6 host are syntax; escape only what follows the host.
    let mut href = format!("{}://{}", url.scheme(), &url[Position::BeforeHost..Position::AfterPort]);
    for ch in url[Position::BeforePath..].chars() {
        if matches!(ch, '[' | ']' | '`' | '{' | '}' | '\\' | '|') {
            href.push_str(&format!("%{:X}", ch as u32));
        } else {
            href.push(ch);
        }
    }
    Some(SafeUrl { href, host: url.host_str().unwrap_or("").to_owned() })
}

/// Only explicit protocol IDs are eligible; source order is not an ID mapping.
pub fn add_codex_web_sources(previous: Option<&CodexWebSources>, sources: Option<&[WebSource]>) -> Option<CodexWebSources> {
    let Some(sources) = sources.filter(|sources| !sources.is_empty()) else {
        return previous.cloned();
    };
    let mut next = previous.cloned().unwrap_or_default();
    for source in sources {
        let Some(id) = source.ref_id.as_deref().filter(|id| re!(r"^[A-Za-z0-9_-]{1,128}$", "u").test(id)) else { continue };
        let Some(url) = safe_url(&source.url).map(|url| url.href) else { continue };
        let list = Rc::make_mut(&mut next.0);
        if let Some((_, known)) = list.iter_mut().find(|(key, _)| key == id) {
            if known.as_ref().is_none_or(|known| known.url != url) {
                *known = None;
            }
        } else if list.len() < MAX_SOURCES {
            let title = source.title.as_deref().map(trim).filter(|title| !title.is_empty()).map(|title| head16(title, 120).to_owned());
            list.push((id.to_owned(), Some(KnownSource { url, title })));
        }
    }
    Some(next)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CodexWebCitationOptions<'a> {
    pub sources: Option<&'a CodexWebSources>,
    pub streaming: bool,
    /// Adapter results resolve known URLs; the presentation handles missing ones.
    pub preserve_unresolved: bool,
}

fn link(url: &SafeUrl) -> String {
    // The destination host, not a site's self-declared title. This also keeps
    // untrusted title text out of the delivery and tool directive parser.
    let mut label = String::new();
    for ch in url.host.chars() {
        if matches!(ch, '&' | '<' | '>' | ':' | '{' | '}' | '[' | ']' | '\\' | '`' | '*' | '_' | '!' | '|') {
            label.push_str(&format!("&#{};", ch as u32));
        } else {
            label.push(ch);
        }
    }
    format!("[{label}](<{}>)", url.href)
}

fn unique<T: std::hash::Hash + Eq + Copy>(items: impl Iterator<Item = T>) -> Vec<T> {
    let mut seen = HashSet::new();
    items.filter(|item| seen.insert(*item)).collect()
}

/// Translates citations in prose, preserving fenced and inline Markdown code.
pub fn render_codex_web_citations(text: &str, locale: Locale, options: CodexWebCitationOptions) -> String {
    if !text.contains(START) {
        return text.to_owned();
    }
    let unavailable = host_t(locale, "（来源链接未提供）", &[]);
    let (mut output, mut prose) = (String::with_capacity(text.len()), String::new());
    let mut fence: Option<(u8, usize)> = None;
    for line in lines_with_endings(text) {
        let ending = line.trim_end_matches(['\r', '\n']).len();
        let found = quoted_fence(&line[..ending], |ch| ch == ' ');
        if let Some((marker, length)) = fence {
            output.push_str(line);
            if found.is_some_and(|(run, info)| run.as_bytes()[0] == marker && run.len() >= length && trim(info).is_empty()) {
                fence = None;
            }
        } else if let Some((run, _)) = found {
            render_prose(&mut output, &std::mem::take(&mut prose), &unavailable, options);
            output.push_str(line);
            fence = Some((run.as_bytes()[0], run.len()));
        } else if ending < line.len() && skip_quote_prefix(&line[..ending], |ch| ch == ' ').0.bytes().all(|byte| byte == b' ' || byte == b'\t') {
            // An inline span cannot pair delimiters across separate paragraphs.
            render_prose(&mut output, &std::mem::take(&mut prose), &unavailable, options);
            output.push_str(line);
        } else {
            prose.push_str(line);
        }
    }
    render_prose(&mut output, &prose, &unavailable, options);
    output
}

fn render_prose(out: &mut String, prose: &str, unavailable: &str, options: CodexWebCitationOptions) {
    let bytes = prose.as_bytes();
    let mut cursor = 0;
    while let Some(next) = prose[cursor..].find(['`', START]).map(|found| cursor + found) {
        out.push_str(&prose[cursor..next]);
        cursor = next;
        if bytes[cursor] == b'`' {
            let slashes = bytes[..cursor].iter().rev().take_while(|byte| **byte == b'\\').count();
            if slashes % 2 == 1 {
                out.push('`');
                cursor += 1;
                continue;
            }
            let length = bytes[cursor..].iter().take_while(|byte| **byte == b'`').count();
            let run = &prose[cursor..cursor + length];
            let mut end = cursor + length;
            let close = loop {
                let Some(found) = prose[end..].find(run).map(|found| end + found) else { break None };
                if bytes[found - 1] != b'`' && bytes.get(found + length) != Some(&b'`') {
                    break Some(found);
                }
                end = found + length;
            };
            let stop = close.map_or(cursor + length, |close| close + length);
            out.push_str(&prose[cursor..stop]);
            cursor = stop;
            continue;
        }
        let tail = &prose[cursor..];
        let Some(rest) = tail.strip_prefix(MARKER) else {
            if MARKER.starts_with(tail) && !options.preserve_unresolved {
                if !options.streaming {
                    out.push_str(if tail.len() == START.len_utf8() { tail } else { unavailable });
                }
                return;
            }
            out.push(START);
            cursor += START.len_utf8();
            continue;
        };
        let payload = &rest[..rest.find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | SEPARATOR))).unwrap_or(rest.len())];
        let complete = rest[payload.len()..].starts_with(END);
        let length = MARKER.len() + payload.len() + if complete { END.len_utf8() } else { 0 };
        if !complete {
            if options.preserve_unresolved {
                out.push_str(&tail[..length]);
            } else if !options.streaming {
                out.push_str(unavailable);
            }
        } else {
            let refs = unique(payload.split(SEPARATOR));
            let rendered: Vec<Option<String>> = refs
                .iter()
                .map(|id| options.sources.and_then(|sources| sources.get(id)).and_then(|source| safe_url(&source.url)).map(|url| link(&url)))
                .collect();
            // A partially resolvable marker keeps valid links and one honest
            // note about the missing ones.
            let missing = if options.preserve_unresolved {
                let unresolved: Vec<&str> = refs.iter().zip(&rendered).filter(|(_, link)| link.is_none()).map(|(id, _)| *id).collect();
                format!("{MARKER}{}{END}", unresolved.join("\u{e202}"))
            } else {
                unavailable.to_owned()
            };
            out.push_str(&unique(rendered.iter().map(|link| link.as_deref().unwrap_or(&missing))).join(" "));
        }
        cursor += length;
    }
    out.push_str(&prose[cursor..]);
}
