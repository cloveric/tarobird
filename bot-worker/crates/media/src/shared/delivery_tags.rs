//! `[send-file:…]` and `[send-image:…]` in a reply. Every `index` is a byte
//! offset, so `&text[index..index + tag.len()]` is the tag.
use std::borrow::Cow;

use tb_js::re;
use tb_js::string::trim;

use crate::code_ranges::{blank_into, cut, fences, inline_code, inside, quotes};

#[derive(Clone, Debug, PartialEq)]
pub struct DeliveryTagMatch {
    pub tag: String,
    pub path: String,
    pub prefer_photo: bool,
    pub index: usize,
}

/// Blanks code and quoted lines, keeping line breaks and byte positions. A
/// blockquote shows someone else's words: quoted text is displayed, not
/// executed, exactly like code.
pub fn mask_markdown_code(text: &str) -> Cow<'_, str> {
    let fenced: Vec<(usize, usize)> = fences(text).into_iter().map(|fence| (fence.start, fence.end)).collect();
    let mut ranges: Vec<(usize, usize)> = inline_code(text).into_iter().chain(quotes(text)).filter(|range| !inside(&fenced, range.0)).collect();
    ranges.extend(fenced);
    if ranges.is_empty() {
        return Cow::Borrowed(text);
    }
    ranges.sort_by_key(|range| range.0);
    let (mut masked, mut cursor) = (String::with_capacity(text.len()), 0);
    for (start, end) in ranges {
        // Ranges can overlap: a quoted line may contain inline code.
        if start > cursor {
            masked.push_str(&text[cursor..start]);
        }
        if end > cursor {
            blank_into(&mut masked, &text[start.max(cursor)..end]);
            cursor = end;
        }
    }
    masked.push_str(&text[cursor..]);
    Cow::Owned(masked)
}

#[derive(Clone, Debug, PartialEq)]
pub struct InvalidDeliveryPseudoTagMatch {
    pub tag: String,
    pub index: usize,
}

/// The `]` that closes a tag whose text may itself contain `[…]`.
fn closing_bracket(text: &str, from: usize, one_line: bool) -> Option<usize> {
    let mut nested = 0usize;
    for (at, byte) in text.as_bytes().iter().enumerate().skip(from) {
        match byte {
            b'\n' | b'\r' if one_line => return None,
            b'[' => nested += 1,
            b']' if nested > 0 => nested -= 1,
            b']' => return Some(at + 1),
            _ => {}
        }
    }
    None
}

/// Detects model-invented `[send.batch=…]` forms without executing quoted examples.
pub fn extract_invalid_delivery_pseudo_tag_matches(text: &str) -> Vec<InvalidDeliveryPseudoTagMatch> {
    let searchable = mask_markdown_code(text);
    let pattern = re!(r"\[send\.(?:file|image|audio|video|batch)\s*=", "iu");
    let search = pattern.searcher(&searchable);
    let (mut matches, mut from) = (Vec::new(), 0);
    while let Some(found) = search.exec_from(from) {
        from = found.end();
        if let Some(end) = closing_bracket(&searchable, from, true) {
            matches.push(InvalidDeliveryPseudoTagMatch { tag: text[found.start()..end].to_owned(), index: found.start() });
            from = end;
        }
    }
    matches
}

pub fn strip_invalid_delivery_pseudo_tags(text: &str) -> String {
    let matches = extract_invalid_delivery_pseudo_tag_matches(text);
    if matches.is_empty() {
        return text.to_owned();
    }
    cut(text, matches.iter().map(|found| (found.index, found.tag.len())))
}

pub fn extract_delivery_tag_matches(text: &str) -> Vec<DeliveryTagMatch> {
    let searchable = mask_markdown_code(text);
    let (mut matches, mut from) = (Vec::new(), 0);
    while let Some(index) = searchable[from..].find("[send-").map(|found| from + found) {
        let rest = &searchable[index + "[send-".len()..];
        let Some((kind, prefer_photo)) = [("file:", false), ("image:", true)].into_iter().find(|(kind, _)| rest.starts_with(kind)) else {
            from = index + "[send-".len();
            continue;
        };
        let path_start = index + "[send-".len() + kind.len();
        from = path_start;
        let Some(end) = closing_bracket(&searchable, path_start, false) else { continue };
        from = end;
        let path = trim(&text[path_start..end - 1]);
        if !path.is_empty() {
            matches.push(DeliveryTagMatch { tag: text[index..end].to_owned(), path: path.to_owned(), prefer_photo, index });
        }
    }
    matches
}

pub fn strip_delivery_tags(text: &str) -> String {
    strip_delivery_tags_where(text, |_| true)
}

pub fn strip_delivery_tags_where(text: &str, should_strip: impl Fn(&DeliveryTagMatch) -> bool) -> String {
    let matches: Vec<_> = extract_delivery_tag_matches(text).into_iter().filter(|found| should_strip(found)).collect();
    if matches.is_empty() {
        return text.to_owned();
    }
    cut(text, matches.iter().map(|found| (found.index, found.tag.len())))
}
