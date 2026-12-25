//! The part of `htmlparser2` that widget checks and OMP's forms rely on: which
//! tags, attributes and scripts a browser would see in an HTML fragment. A port
//! of its tokenizer and parser in HTML mode, so both backgrounds judge the same
//! markup alike.
use std::borrow::Cow;

use indexmap::IndexMap;

use crate::Res;

pub enum Event<'a> {
    Open(&'a str, &'a IndexMap<String, String>),
    Text(&'a str),
    Close(&'a str),
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Text,
    BeforeTagName,
    InTagName,
    InSelfClosingTag,
    BeforeClosingTagName,
    InClosingTagName,
    AfterClosingTagName,
    BeforeAttributeName,
    InAttributeName,
    AfterAttributeName,
    BeforeAttributeValue,
    InAttributeValue(u8),
    InUnquotedValue,
    BeforeDeclaration,
    DeclarationSequence,
    CdataSequence,
    /// A declaration or a bogus comment: everything up to the next `>`.
    SkipToEnd,
    BeforeComment,
    InComment,
    InCdata,
    SpecialStart,
    InSpecialTag,
    InPlainText,
}

#[derive(Clone, Copy, PartialEq)]
enum Foreign {
    None,
    Svg,
    MathMl,
}

/// Tags whose content is text up to their own end tag.
const SPECIAL: [&[u8]; 10] = [b"iframe", b"noembed", b"noframes", b"plaintext", b"script", b"style", b"title", b"textarea", b"xmp", b""];
const CDATA: &[u8] = b"CDATA[";
const DOCTYPE: &[u8] = b"doctype";

const FORM: &[&str] = &["input", "option", "optgroup", "select", "button", "datalist", "textarea"];
const HEADING: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6", "p"];
const VOID: &[&str] = &[
    "area", "base", "basefont", "br", "col", "command", "embed", "frame", "hr", "img", "input", "isindex", "keygen", "link", "meta", "param", "source",
    "track", "wbr",
];
const INTEGRATION: &[&str] = &["mi", "mo", "mn", "ms", "mtext", "annotation-xml", "foreignObject", "desc", "title"];
const SVG_NAMES: &[&str] = &[
    "altGlyph",
    "altGlyphDef",
    "altGlyphItem",
    "animateColor",
    "animateMotion",
    "animateTransform",
    "clipPath",
    "feBlend",
    "feColorMatrix",
    "feComponentTransfer",
    "feComposite",
    "feConvolveMatrix",
    "feDiffuseLighting",
    "feDisplacementMap",
    "feDistantLight",
    "feDropShadow",
    "feFlood",
    "feFuncA",
    "feFuncB",
    "feFuncG",
    "feFuncR",
    "feGaussianBlur",
    "feImage",
    "feMerge",
    "feMergeNode",
    "feMorphology",
    "feOffset",
    "fePointLight",
    "feSpecularLighting",
    "feSpotLight",
    "feTile",
    "feTurbulence",
    "foreignObject",
    "glyphRef",
    "linearGradient",
    "radialGradient",
    "textPath",
];

/// The open elements an opening tag closes when they are on top.
fn implies_close(name: &str) -> &'static [&'static str] {
    match name {
        "tr" => &["tr", "th", "td"],
        "th" => &["th"],
        "td" => &["thead", "th", "td"],
        "body" => &["head", "link", "script"],
        "a" => &["a"],
        "li" => &["li"],
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => HEADING,
        "select" | "input" | "output" | "button" | "datalist" | "textarea" => FORM,
        "option" => &["option"],
        "optgroup" => &["optgroup", "option"],
        "dd" | "dt" => &["dd", "dt"],
        "p" | "address" | "article" | "aside" | "blockquote" | "details" | "div" | "dl" | "fieldset" | "figcaption" | "figure" | "footer" | "form"
        | "header" | "hr" | "main" | "nav" | "ol" | "pre" | "section" | "table" | "ul" => &["p"],
        "rt" | "rp" => &["rt", "rp"],
        "tbody" | "tfoot" => &["thead", "tbody"],
        _ => &[],
    }
}

fn is_whitespace(c: u8) -> bool {
    matches!(c, b' ' | b'\n' | b'\t' | 0x0c | b'\r')
}

fn ends_tag_section(c: u8) -> bool {
    c == b'/' || c == b'>' || is_whitespace(c)
}

fn is_void(name: &str) -> bool {
    VOID.contains(&name)
}

pub fn parse<'a>(html: &'a str, sink: &'a mut dyn FnMut(Event) -> Res<()>) -> Res<()> {
    let mut tree = Tree { sink, tag: String::new(), attribute: String::new(), attributes: None, stack: vec![], foreign: vec![Foreign::None] };
    let end = Tokenizer { html, bytes: html.as_bytes(), state: State::Text, start: 0, at: 0, special: b"", matched: 0 }.run(&mut tree)?;
    if let Some(rest) = end {
        tree.text(&rest)?;
    }
    while let Some(name) = tree.stack.pop() {
        (tree.sink)(Event::Close(&name))?;
    }
    Ok(())
}

struct Tokenizer<'a> {
    html: &'a str,
    bytes: &'a [u8],
    state: State,
    start: usize,
    at: usize,
    /// Name of the text-only tag being opened or read; empty for others.
    special: &'static [u8],
    matched: usize,
}

impl<'a> Tokenizer<'a> {
    fn slice(&self, end: usize) -> &'a str {
        self.html.get(self.start..end).unwrap_or("")
    }

    /// Moves to the next `wanted` after the current byte.
    fn skip_to(&mut self, wanted: u8) -> bool {
        match self.bytes[self.at + 1..].iter().position(|byte| *byte == wanted) {
            Some(offset) => {
                self.at += 1 + offset;
                true
            }
            None => {
                self.at = self.bytes.len() - 1;
                false
            }
        }
    }

    fn enter_text(&mut self) {
        self.state = State::Text;
        self.start = self.at + 1;
    }

    fn enter_tag_body(&mut self) {
        self.state = match self.special {
            b"" => State::Text,
            b"plaintext" => State::InPlainText,
            _ => State::InSpecialTag,
        };
        if self.state == State::InPlainText {
            self.special = b"";
        }
        self.matched = 0;
        self.start = self.at + 1;
    }

    /// Titles and text areas decode entities; scripts and styles do not.
    fn special_text(&self, text: &'a str) -> Cow<'a, str> {
        if matches!(self.special, b"title" | b"textarea") { htmlize::unescape(text) } else { text.into() }
    }

    /// Returns the text left over at the end of the input.
    fn run(mut self, tree: &mut Tree) -> Res<Option<Cow<'a, str>>> {
        while self.at < self.bytes.len() {
            let c = self.bytes[self.at];
            self.step(c, tree)?;
            self.at += 1;
        }
        if self.start >= self.bytes.len() {
            return Ok(None);
        }
        let rest = self.slice(self.bytes.len());
        Ok(match self.state {
            State::Text | State::BeforeTagName | State::BeforeClosingTagName => Some(htmlize::unescape(rest)),
            State::InPlainText => Some(rest.into()),
            State::InSpecialTag => Some(self.special_text(rest)),
            _ => None,
        })
    }

    fn step(&mut self, c: u8, tree: &mut Tree) -> Res<()> {
        match self.state {
            State::Text => {
                if c == b'<' || self.skip_to(b'<') {
                    if self.at > self.start {
                        tree.text(&htmlize::unescape(self.slice(self.at)))?;
                    }
                    self.state = State::BeforeTagName;
                    self.start = self.at;
                }
            }
            State::InPlainText => self.at = self.bytes.len() - 1,
            State::BeforeTagName => match c {
                b'!' => {
                    self.state = State::BeforeDeclaration;
                    self.start = self.at + 1;
                }
                b'?' => {
                    self.state = State::SkipToEnd;
                    self.start = self.at;
                }
                b'/' => self.state = State::BeforeClosingTagName,
                _ if c.is_ascii_alphabetic() => {
                    self.start = self.at;
                    self.state = State::InTagName;
                    if tree.foreign.last() == Some(&Foreign::None) {
                        self.state = State::SpecialStart;
                    }
                }
                _ => {
                    self.state = State::Text;
                    self.step(c, tree)?;
                }
            },
            State::SpecialStart => {
                if ends_tag_section(c) {
                    let name = &self.bytes[self.start..self.at];
                    self.special = SPECIAL.into_iter().find(|special| special.eq_ignore_ascii_case(name)).unwrap_or(b"");
                    self.state = State::InTagName;
                    self.step(c, tree)?;
                }
            }
            State::InTagName => {
                if ends_tag_section(c) {
                    tree.open_name(self.slice(self.at))?;
                    self.state = State::BeforeAttributeName;
                    self.step(c, tree)?;
                }
            }
            State::BeforeClosingTagName => match c {
                b'>' => self.enter_text(),
                _ => {
                    self.state = if c.is_ascii_alphabetic() { State::InClosingTagName } else { State::SkipToEnd };
                    self.start = self.at;
                }
            },
            State::InClosingTagName => {
                if ends_tag_section(c) {
                    tree.close(self.slice(self.at))?;
                    self.state = State::AfterClosingTagName;
                    self.step(c, tree)?;
                }
            }
            State::AfterClosingTagName | State::SkipToEnd => {
                if c == b'>' || self.skip_to(b'>') {
                    self.enter_text();
                }
            }
            State::BeforeAttributeName => match c {
                b'>' => {
                    tree.end_open_tag()?;
                    self.enter_tag_body();
                }
                b'/' => self.state = State::InSelfClosingTag,
                _ if is_whitespace(c) => {}
                _ => {
                    self.state = State::InAttributeName;
                    self.start = self.at;
                }
            },
            State::InSelfClosingTag => match c {
                b'>' => {
                    tree.self_closing()?;
                    self.enter_tag_body();
                }
                _ if is_whitespace(c) => {}
                _ => {
                    self.state = State::BeforeAttributeName;
                    self.step(c, tree)?;
                }
            },
            State::InAttributeName => {
                if c == b'=' || ends_tag_section(c) {
                    tree.attribute = self.slice(self.at).to_lowercase();
                    self.state = State::AfterAttributeName;
                    self.step(c, tree)?;
                }
            }
            State::AfterAttributeName => match c {
                b'=' => self.state = State::BeforeAttributeValue,
                b'/' | b'>' => {
                    tree.attribute_value("");
                    self.state = State::BeforeAttributeName;
                    self.step(c, tree)?;
                }
                _ if is_whitespace(c) => {}
                _ => {
                    tree.attribute_value("");
                    self.state = State::InAttributeName;
                    self.start = self.at;
                }
            },
            State::BeforeAttributeValue => match c {
                b'"' | b'\'' => {
                    self.state = State::InAttributeValue(c);
                    self.start = self.at + 1;
                }
                _ if is_whitespace(c) => {}
                _ => {
                    self.start = self.at;
                    self.state = State::InUnquotedValue;
                    self.step(c, tree)?;
                }
            },
            State::InAttributeValue(quote) => {
                if c == quote || self.skip_to(quote) {
                    tree.attribute_value(self.slice(self.at));
                    self.state = State::BeforeAttributeName;
                }
            }
            State::InUnquotedValue => {
                if c == b'>' || is_whitespace(c) {
                    tree.attribute_value(self.slice(self.at));
                    self.state = State::BeforeAttributeName;
                    self.step(c, tree)?;
                }
            }
            State::BeforeDeclaration => {
                self.matched = 0;
                match c {
                    b'[' => self.state = State::CdataSequence,
                    b'd' | b'D' => {
                        self.state = State::DeclarationSequence;
                        self.matched = 1;
                    }
                    b'>' => self.enter_text(),
                    b'-' => self.state = State::BeforeComment,
                    _ => self.state = State::SkipToEnd,
                }
            }
            State::DeclarationSequence => {
                if self.matched == DOCTYPE.len() {
                    self.state = State::SkipToEnd;
                    self.step(c, tree)?;
                } else if c | 0x20 == DOCTYPE[self.matched] {
                    self.matched += 1;
                } else if c == b'>' {
                    self.enter_text();
                } else {
                    self.state = State::SkipToEnd;
                }
            }
            State::CdataSequence => {
                if c != CDATA[self.matched] {
                    self.state = State::SkipToEnd;
                    self.step(c, tree)?;
                } else {
                    self.matched += 1;
                    if self.matched == CDATA.len() {
                        self.state = State::InCdata;
                        self.start = self.at + 1;
                    }
                }
            }
            State::InCdata => {
                if c == b'>' && self.at >= self.start + 2 && &self.bytes[self.at - 2..self.at] == b"]]" {
                    if tree.is_foreign() {
                        tree.text(self.slice(self.at - 2))?;
                    }
                    self.enter_text();
                }
            }
            State::BeforeComment => match c {
                b'-' => {
                    self.state = State::InComment;
                    self.start = self.at + 1;
                }
                b'>' => self.enter_text(),
                _ => self.state = State::SkipToEnd,
            },
            State::InComment => {
                let text = &self.bytes[self.start..self.at];
                // `<!-->` and `<!--->` are empty comments.
                if c == b'>' && (matches!(text, b"" | b"-") || text.ends_with(b"--") || text.ends_with(b"--!")) {
                    self.enter_text();
                }
            }
            State::InSpecialTag => {
                if self.matched == self.special.len() + 2 {
                    if ends_tag_section(c) {
                        let end = self.at - self.matched;
                        if self.start < end {
                            tree.text(&self.special_text(self.slice(end)))?;
                        }
                        self.special = b"";
                        self.start = end + 2;
                        self.state = State::InClosingTagName;
                        return self.step(c, tree);
                    }
                    self.matched = 0;
                }
                let expected = match self.matched {
                    0 => b'<',
                    1 => b'/',
                    n => self.special[n - 2],
                };
                // The original folds every byte to lower case here, so `<` also
                // matches 0x1c and `/` 0x0f, which no document contains.
                if c == expected || self.matched > 1 && c | 0x20 == expected {
                    self.matched += 1;
                } else if self.matched == 0 {
                    self.matched = usize::from(self.skip_to(b'<'));
                } else {
                    self.matched = usize::from(c == b'<');
                }
            }
        }
        Ok(())
    }
}

struct Tree<'a> {
    sink: &'a mut dyn FnMut(Event) -> Res<()>,
    tag: String,
    attribute: String,
    attributes: Option<IndexMap<String, String>>,
    stack: Vec<String>,
    foreign: Vec<Foreign>,
}

impl Tree<'_> {
    fn is_foreign(&self) -> bool {
        self.foreign.last().is_some_and(|context| *context != Foreign::None)
    }

    fn text(&mut self, text: &str) -> Res<()> {
        (self.sink)(Event::Text(text))
    }

    fn name(&self, raw: &str) -> String {
        let name = raw.to_lowercase();
        let adjusted = || SVG_NAMES.iter().find(|known| known.eq_ignore_ascii_case(&name)).map(|known| known.to_string());
        if self.foreign.last() == Some(&Foreign::Svg) {
            return adjusted().unwrap_or(name);
        }
        if self.foreign.len() > 1
            && let Some(adjusted) = adjusted()
            && self.stack.contains(&adjusted)
        {
            return adjusted;
        }
        if !self.is_foreign() && name == "image" { "img".into() } else { name }
    }

    fn open_name(&mut self, raw: &str) -> Res<()> {
        let name = self.name(raw);
        self.open(name)
    }

    fn open(&mut self, name: String) -> Res<()> {
        if name == "form" && self.stack.contains(&name) {
            self.tag.clear();
            return Ok(());
        }
        let closes = implies_close(&name);
        while self.stack.last().is_some_and(|top| closes.contains(&top.as_str())) {
            self.pop()?;
        }
        if !is_void(&name) {
            match name.as_str() {
                "svg" => self.foreign.push(Foreign::Svg),
                "math" => self.foreign.push(Foreign::MathMl),
                other if INTEGRATION.contains(&other) => self.foreign.push(Foreign::None),
                _ => {}
            }
            self.stack.push(name.clone());
        }
        self.tag = name;
        self.attributes = Some(IndexMap::new());
        Ok(())
    }

    fn attribute_value(&mut self, raw: &str) {
        let name = std::mem::take(&mut self.attribute);
        if let Some(attributes) = &mut self.attributes {
            attributes.entry(name).or_insert_with(|| htmlize::unescape_attribute(raw).into_owned());
        }
    }

    fn end_open_tag(&mut self) -> Res<()> {
        let tag = std::mem::take(&mut self.tag);
        if let Some(attributes) = self.attributes.take() {
            (self.sink)(Event::Open(&tag, &attributes))?;
        }
        if is_void(&tag) {
            (self.sink)(Event::Close(&tag))?;
        }
        Ok(())
    }

    fn self_closing(&mut self) -> Res<()> {
        // Only SVG and MathML honour the slash.
        if !self.is_foreign() {
            return self.end_open_tag();
        }
        self.close_current()
    }

    fn close_current(&mut self) -> Res<()> {
        let tag = self.tag.clone();
        self.end_open_tag()?;
        if self.stack.last() == Some(&tag) {
            self.pop()?;
        }
        Ok(())
    }

    fn close(&mut self, raw: &str) -> Res<()> {
        let name = self.name(raw);
        if is_void(&name) {
            if name == "br" {
                (self.sink)(Event::Open("br", &IndexMap::new()))?;
                (self.sink)(Event::Close("br"))?;
            }
        } else if let Some(position) = self.stack.iter().rposition(|open| *open == name) {
            while self.stack.len() > position {
                self.pop()?;
            }
        } else if name == "p" {
            self.open(name)?;
            self.close_current()?;
        }
        Ok(())
    }

    fn pop(&mut self) -> Res<()> {
        let Some(name) = self.stack.pop() else { return Ok(()) };
        if matches!(name.as_str(), "math" | "svg") || INTEGRATION.contains(&name.as_str()) {
            self.foreign.pop();
        }
        (self.sink)(Event::Close(&name))
    }
}
