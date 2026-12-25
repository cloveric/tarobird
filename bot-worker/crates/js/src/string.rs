//! JavaScript string operations. Positions and lengths are UTF-16 units.
use std::cmp::Ordering;

use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

/// `text.length`
pub fn len16(text: &str) -> usize {
    if text.is_ascii() { text.len() } else { text.chars().map(char::len_utf16).sum() }
}

/// Byte offset of a UTF-16 position. A position inside a surrogate pair moves
/// to the end of that character, so text is never split into invalid halves.
pub fn byte_at16(text: &str, position: usize) -> usize {
    if text.is_ascii() {
        return position.min(text.len());
    }
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        if units >= position {
            return index;
        }
        units += ch.len_utf16();
    }
    text.len()
}

/// UTF-16 position of a byte offset.
pub fn index16(text: &str, byte: usize) -> usize {
    len16(&text[..byte])
}

fn relative(position: isize, length: usize) -> usize {
    if position < 0 { length.saturating_sub(position.unsigned_abs()) } else { (position as usize).min(length) }
}

/// `text.slice(start, end)`, including negative positions. A cut inside a
/// surrogate pair drops that character instead of leaving half of it.
pub fn slice16(text: &str, start: isize, end: Option<isize>) -> &str {
    let length = len16(text);
    let (from, to) = (relative(start, length), end.map_or(length, |end| relative(end, length)));
    if from >= to {
        return "";
    }
    let first = byte_at16(text, from);
    let mut last = byte_at16(text, to);
    if index16(text, last) > to {
        last = text[..last].char_indices().next_back().map_or(0, |(index, _)| index);
    }
    if first >= last { "" } else { &text[first..last] }
}

/// `text.slice(0, count)`
pub fn head16(text: &str, count: usize) -> &str {
    slice16(text, 0, Some(count as isize))
}

/// `text.slice(-count)`; `slice(-0)` is the whole text in JavaScript too.
pub fn tail16(text: &str, count: usize) -> &str {
    slice16(text, -(count as isize), None)
}

/// Whitespace as `String.prototype.trim` and `\s` define it.
pub fn is_space(ch: char) -> bool {
    matches!(ch, '\u{9}'..='\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

pub fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

pub fn trim_start(text: &str) -> &str {
    text.trim_start_matches(is_space)
}

pub fn trim_end(text: &str) -> &str {
    text.trim_end_matches(is_space)
}

/// A UUID of any version, in small or capital letters.
pub fn is_uuid(text: &str) -> bool {
    crate::re!("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$", "i").test(text)
}

/// `parts.filter(Boolean).join(separator)`
pub fn join_present(parts: impl IntoIterator<Item = impl AsRef<str>>, separator: &str) -> String {
    let mut joined = String::new();
    for part in parts {
        let part = part.as_ref();
        if !joined.is_empty() && !part.is_empty() {
            joined.push_str(separator);
        }
        joined.push_str(part);
    }
    joined
}

/// `encodeURIComponent`
pub fn encode_uri_component(text: &str) -> String {
    percent(text, b"-_.!~*'()")
}

/// `encodeURI`
pub fn encode_uri(text: &str) -> String {
    percent(text, b"-_.!~*'();/?:@&=+$,#")
}

fn percent(text: &str, keep: &[u8]) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || keep.contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `decodeURIComponent`; `None` where JavaScript throws `URIError`.
pub fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let digits = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(digits, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub fn nfc(text: &str) -> String {
    text.nfc().collect()
}

pub fn nfkc(text: &str) -> String {
    text.nfkc().collect()
}

pub fn nfd(text: &str) -> String {
    text.nfd().collect()
}

/// Grapheme clusters, as `Intl.Segmenter` yields them.
pub fn graphemes(text: &str) -> impl Iterator<Item = &str> {
    text.graphemes(true)
}

/// ASCII signs in the order of the collation.
const SIGNS: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";

fn sort_key(ch: char) -> (u8, String) {
    if let Some(place) = SIGNS.find(ch) {
        return (1, char::from(place as u8).into());
    }
    let base: String = ch.nfd().filter(|c| !unicode_normalization::char::is_combining_mark(*c)).flat_map(char::to_lowercase).collect();
    let class = match base.chars().next() {
        Some(c) if is_space(c) => 0,
        Some(c) if c.is_numeric() => 2,
        Some(c) if c.is_alphabetic() => 3,
        _ => 1,
    };
    (class, base)
}

/// `list.sort()` of texts: by UTF-16 units.
pub fn compare_code_units(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `a.localeCompare(b)` for the default locale: letters compare without case
/// or accents first, then lower case sorts before upper case.
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    let primary = a.chars().map(sort_key).cmp(b.chars().map(sort_key));
    let accents = |text: &str| text.to_lowercase().nfd().collect::<String>();
    primary.then_with(|| accents(a).cmp(&accents(b))).then_with(|| {
        for (x, y) in a.chars().zip(b.chars()) {
            if x != y {
                return match (x.is_lowercase(), y.is_lowercase()) {
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    _ => x.cmp(&y),
                };
            }
        }
        a.len().cmp(&b.len())
    })
}

/// `number.toLocaleString("en-US")`
pub fn group_digits(value: f64) -> String {
    let rounded = (value * 1000.0).round() / 1000.0;
    let text = crate::json::number_text(rounded.abs());
    let (whole, fraction) = text.split_once('.').map_or((text.as_str(), ""), |(whole, fraction)| (whole, fraction));
    let mut out = String::new();
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    if !fraction.is_empty() {
        out.push('.');
        out.push_str(fraction);
    }
    if rounded.is_sign_negative() { format!("-{out}") } else { out }
}

/// `number.toFixed(digits)`
pub fn to_fixed(value: f64, digits: usize) -> String {
    let value = if value == 0.0 { 0.0 } else { value };
    // Rust rounds an exact tie to even, JavaScript away from zero. The longer
    // text is the exact binary value, so it shows whether this is a tie.
    let exact = format!("{:.60}", value.abs());
    let point = exact.find('.').unwrap_or(exact.len());
    let rest = &exact[(point + 1 + digits).min(exact.len())..];
    if rest.starts_with('5') && rest[1..].bytes().all(|digit| digit == b'0') {
        let step = 10f64.powi(-(digits as i32));
        return format!("{:.digits$}", value + step.copysign(value) / 4.0);
    }
    format!("{value:.digits$}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_sort_like_the_collation() {
        let sorted = [
            "a",
            "a,b",
            "a;b",
            "a+b",
            "a~b",
            "a$b",
            "a1",
            "ab",
            "file path",
            "file_path",
            "File_path",
            "file-path",
            "file.path",
            "x:y",
            "x!y",
            "x?y",
            "x'y",
            "x\"y",
            "x(y)",
            "x[y]",
            "x{y}",
            "x@y",
            "x*y",
            "x/y",
            "x\\y",
            "x&y",
            "x#y",
            "x%y",
            "x`y",
            "x^y",
            "x<y",
            "x=y",
            "x>y",
            "x|y",
        ];
        let mut names = sorted;
        names.reverse();
        names.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(names, sorted);
    }
}
