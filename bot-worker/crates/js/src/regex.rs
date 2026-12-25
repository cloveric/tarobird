//! ECMAScript regular expressions with JavaScript's replacement rules.
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Compiled once per thread and cheap to clone.
#[derive(Clone)]
pub struct Regex(Rc<Compiled>);

struct Compiled {
    regex: regress::Regex,
    /// `i` without `u`: the capital of a character decides, unless that would
    /// turn a character beyond ASCII into an ASCII one. `regress` leaves out the
    /// exception and takes `ſ`, `ı` and the Kelvin sign for `s`, `i` and `k`.
    keeps_ascii_apart: bool,
}

/// Whether a text has a character that `regress` wrongly takes for an ASCII
/// letter. Looks at first bytes only, since nearly every text has none.
fn has_false_ascii(text: &str) -> bool {
    let bytes = text.as_bytes();
    !text.is_ascii()
        && bytes.iter().enumerate().any(|(at, byte)| match byte {
            0xc4 => bytes[at + 1] == 0xb1,
            0xc5 => bytes[at + 1] == 0xbf,
            0xe2 => bytes[at + 1..at + 3] == [0x84, 0xaa],
            _ => false,
        })
}

impl Compiled {
    /// The text to search: one in which such characters are replaced by letters
    /// without a case, of the same length so that every offset stays.
    fn subject<'t>(&self, text: &'t str) -> Cow<'t, str> {
        if self.keeps_ascii_apart && has_false_ascii(text) { text.replace(['ſ', 'ı'], "ĸ").replace('\u{212a}', "ℵ").into() } else { text.into() }
    }
}

/// Searches one text from several places.
pub struct Searcher<'r, 't> {
    regex: &'r Regex,
    text: &'t str,
    subject: Cow<'t, str>,
}

impl<'t> Searcher<'_, 't> {
    /// Continues from a byte offset, like a `g` pattern with `lastIndex`.
    pub fn exec_from(&self, start: usize) -> Option<Caps<'t>> {
        self.regex.0.regex.find_from(&self.subject, start).next().map(|found| Caps { text: self.text, found })
    }
}

/// One match. Offsets are byte offsets into the searched text.
#[derive(Clone, Debug)]
pub struct Caps<'t> {
    text: &'t str,
    found: regress::Match,
}

impl<'t> Caps<'t> {
    pub fn get(&self, group: usize) -> Option<&'t str> {
        self.found.group(group).map(|range| &self.text[range])
    }
    /// `match[group] ?? ""`
    pub fn at(&self, group: usize) -> &'t str {
        self.get(group).unwrap_or("")
    }
    pub fn name(&self, name: &str) -> Option<&'t str> {
        self.found.named_group(name).map(|range| &self.text[range])
    }
    pub fn start(&self) -> usize {
        self.found.start()
    }
    pub fn end(&self) -> usize {
        self.found.end()
    }
    pub fn range(&self, group: usize) -> Option<std::ops::Range<usize>> {
        self.found.group(group)
    }
}

impl Regex {
    /// Panics on an invalid pattern: patterns are program text, not input.
    pub fn new(pattern: &str, flags: &str) -> Self {
        thread_local!(static CACHE: RefCell<HashMap<(String, String), Regex>> = RefCell::default());
        let key = (pattern.to_owned(), flags.replace(['g', 'y', 'd'], ""));
        if let Some(found) = CACHE.with(|cache| cache.borrow().get(&key).cloned()) {
            return found;
        }
        let compiled = regress::Regex::with_flags(pattern, key.1.as_str()).unwrap_or_else(|error| panic!("invalid pattern /{pattern}/{flags}: {error}"));
        let regex = Self(Rc::new(Compiled { regex: compiled, keeps_ascii_apart: flags.contains('i') && !flags.contains(['u', 'v']) }));
        CACHE.with(|cache| cache.borrow_mut().insert(key, regex.clone()));
        regex
    }

    pub fn test(&self, text: &str) -> bool {
        self.0.regex.find(&self.0.subject(text)).is_some()
    }

    pub fn exec<'t>(&self, text: &'t str) -> Option<Caps<'t>> {
        self.0.regex.find(&self.0.subject(text)).map(|found| Caps { text, found })
    }

    /// For several searches in one text.
    pub fn searcher<'r, 't>(&'r self, text: &'t str) -> Searcher<'r, 't> {
        Searcher { regex: self, text, subject: self.0.subject(text) }
    }

    /// `text.matchAll(regex)`
    pub fn find_iter<'r, 't: 'r>(&'r self, text: &'t str) -> impl Iterator<Item = Caps<'t>> + 'r {
        let (found, rare) = match self.0.subject(text) {
            Cow::Borrowed(subject) => (Some(self.0.regex.find_iter(subject)), Vec::new()),
            Cow::Owned(subject) => (None, self.0.regex.find_iter(&subject).collect()),
        };
        found.into_iter().flatten().chain(rare).map(move |found| Caps { text, found })
    }

    /// `text.search(regex)` as a byte offset.
    pub fn search(&self, text: &str) -> Option<usize> {
        self.exec(text).map(|caps| caps.start())
    }

    /// `text.replace(/…/g, callback)`
    pub fn replace_all_with(&self, text: &str, mut replacement: impl FnMut(&Caps) -> String) -> String {
        let (mut out, mut last) = (String::with_capacity(text.len()), 0);
        for caps in self.find_iter(text) {
            out.push_str(&text[last..caps.start()]);
            out.push_str(&replacement(&caps));
            last = caps.end();
        }
        out.push_str(&text[last..]);
        out
    }

    /// `text.replace(/…/, callback)`: the first match only.
    pub fn replace_with(&self, text: &str, replacement: impl FnOnce(&Caps) -> String) -> String {
        match self.exec(text) {
            Some(caps) => format!("{}{}{}", &text[..caps.start()], replacement(&caps), &text[caps.end()..]),
            None => text.to_owned(),
        }
    }

    /// `text.replace(/…/g, "template")` with `$1`, `$&` and `$$`.
    pub fn replace_all(&self, text: &str, template: &str) -> String {
        self.replace_all_with(text, |caps| expand(template, caps))
    }

    /// `text.replace(/…/, "template")`
    pub fn replace(&self, text: &str, template: &str) -> String {
        self.replace_with(text, |caps| expand(template, caps))
    }

    /// `text.split(regex)`, including captured separators.
    pub fn split<'t>(&self, text: &'t str) -> Vec<&'t str> {
        if text.is_empty() {
            return if self.test(text) { Vec::new() } else { vec![text] };
        }
        let (mut out, mut last) = (Vec::new(), 0);
        for caps in self.find_iter(text) {
            if caps.end() == caps.start() && (caps.start() == last || caps.start() >= text.len()) {
                continue;
            }
            out.push(&text[last..caps.start()]);
            for group in 1..caps.found.captures.len() + 1 {
                out.push(caps.at(group));
            }
            last = caps.end();
        }
        out.push(&text[last..]);
        out
    }
}

fn expand(template: &str, caps: &Caps) -> String {
    if !template.contains('$') {
        return template.to_owned();
    }
    let bytes = template.as_bytes();
    let (mut out, mut i) = (String::new(), 0);
    while i < template.len() {
        if bytes[i] == b'$' {
            match bytes.get(i + 1) {
                Some(b'$') => {
                    out.push('$');
                    i += 2;
                    continue;
                }
                Some(b'&') => {
                    out.push_str(caps.at(0));
                    i += 2;
                    continue;
                }
                Some(digit @ b'1'..=b'9') => {
                    let mut group = (digit - b'0') as usize;
                    let mut used = 2;
                    if let Some(second @ b'0'..=b'9') = bytes.get(i + 2) {
                        let wide = group * 10 + (second - b'0') as usize;
                        if wide <= caps.found.captures.len() {
                            group = wide;
                            used = 3;
                        }
                    }
                    if group <= caps.found.captures.len() {
                        out.push_str(caps.at(group));
                        i += used;
                        continue;
                    }
                }
                _ => {}
            }
        }
        let ch = template[i..].chars().next().expect("within text");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// `/pattern/flags`, compiled once per thread at this place in the code.
#[macro_export]
macro_rules! re {
    ($pattern:expr) => { $crate::re!($pattern, "") };
    ($pattern:expr, $flags:expr) => {{
        thread_local!(static PATTERN: $crate::Regex = $crate::Regex::new($pattern, $flags));
        PATTERN.with(|pattern| pattern.clone())
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Canonicalize` of the standard for a pattern without the flag `u`.
    fn canonical(ch: char) -> char {
        let mut upper = ch.to_uppercase();
        match (upper.next(), upper.next()) {
            (Some(upper), None) if ch.is_ascii() || !upper.is_ascii() => upper,
            _ => ch,
        }
    }

    #[test]
    fn no_character_beyond_ascii_is_taken_for_an_ascii_letter() {
        let ascii: Vec<(Regex, char)> = ('!'..='~')
            .map(|ch| (Regex::new(&format!("[{}]", if ch.is_ascii_alphanumeric() { ch.to_string() } else { format!("\\{ch}") }), "i"), ch))
            .collect();
        let word = |ch: char| ch.is_ascii_alphanumeric() || ch == '_';
        type Expected = fn(char) -> bool;
        let classes: [(&str, Expected); 6] = [
            ("[a-z]", |ch| ch.is_ascii_alphabetic()),
            ("[^a-z]", |ch| !ch.is_ascii_alphabetic()),
            ("s|i|k", |ch| matches!(ch, 's' | 'S' | 'i' | 'I' | 'k' | 'K')),
            ("[^sik]", |ch| !matches!(ch, 's' | 'S' | 'i' | 'I' | 'k' | 'K')),
            (r"\w", |ch| ch.is_ascii_alphanumeric() || ch == '_'),
            (r"\W", |ch| !(ch.is_ascii_alphanumeric() || ch == '_')),
        ];
        let classes = classes.map(|(pattern, expected)| (Regex::new(&format!("^(?:{pattern})$"), "i"), expected));
        let end_of_word = Regex::new(r"^a\b", "i");
        // Beyond these no character has a case.
        for ch in '\u{0}'..'\u{20000}' {
            let text = ch.to_string();
            if ch.is_ascii() || canonical(ch) != ch || ch.is_lowercase() || ch.is_uppercase() {
                for (regex, letter) in &ascii {
                    assert_eq!(regex.test(&text), canonical(ch) == canonical(*letter), "/{letter}/i on {ch:?}");
                }
            }
            for (at, (regex, expected)) in classes.iter().enumerate() {
                assert_eq!(regex.test(&text), expected(ch), "class {at} on {ch:?}");
            }
            assert_eq!(end_of_word.test(&format!("a{ch}")), !word(ch), "{ch:?}");
        }
    }

    #[test]
    fn matches_name_the_text_as_it_was() {
        let text = "Straſſe 5\u{212a} İı pass K";
        let regex = Regex::new("(s+)|k", "gi");
        assert_eq!(regex.find_iter(text).map(|caps| (caps.start(), caps.at(0))).collect::<Vec<_>>(), [(0, "S"), (22, "ss"), (25, "K")]);
        assert_eq!(regex.replace_all(text, "<$&>"), "<S>traſſe 5\u{212a} İı pa<ss> <K>");
        assert_eq!(regex.searcher(text).exec_from(1).unwrap().at(1), "ss");
        assert_eq!(regex.search("5\u{212a}k"), Some(4));
        // With `u` the simple case folding of Unicode counts.
        assert!(Regex::new("^straSSe$", "iu").test("Straſſe") && Regex::new("^k$", "iu").test("\u{212a}"));
        assert!(!Regex::new("^straSSe$", "i").test("Straſſe") && Regex::new("^stra\\S+e$", "i").test("Straſſe"));
    }
}
