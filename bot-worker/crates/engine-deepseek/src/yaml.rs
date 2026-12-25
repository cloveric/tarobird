//! The part of the npm package `yaml` that reads the harness's composed
//! configuration and writes a fragment of it back.
//!
//! `parse` accepts what a YAML dump can contain: block and flow collections,
//! all scalar styles, tags, anchors and aliases. Anything it is not sure about
//! is an error, never a guess, and the caller then leaves the configuration
//! alone. Comments and blank lines, which a dump does not have, are skipped. `write` lays a tree out as `toString({
//! lineWidth: 0 })` does, keeping the style in which each scalar was written.
use tb_js::json::{number_text, stringify};
use tb_js::re;
use tb_js::string::len16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// Made by code, not read from a text.
    Unset,
    Plain,
    Single,
    Double,
    Literal,
    Folded,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
}

#[derive(Clone, Debug)]
pub struct Scalar {
    pub value: Value,
    pub style: Style,
    source: String,
}

#[derive(Clone, Debug)]
pub enum Kind {
    Scalar(Scalar),
    Map(Vec<(Node, Node)>),
    Seq(Vec<Node>),
    Alias,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub kind: Kind,
    /// `!!name` as written.
    pub tag: Option<String>,
    pub anchor: bool,
    flow: bool,
}

/// The text is not YAML, or not in the part this module reads.
#[derive(Debug, PartialEq)]
pub struct Unreadable;

type Read<T> = Result<T, Unreadable>;

impl Node {
    fn new(kind: Kind) -> Self {
        Self { kind, tag: None, anchor: false, flow: false }
    }

    pub fn text(value: &str) -> Self {
        Self::new(Kind::Scalar(Scalar { value: Value::Text(value.to_owned()), style: Style::Unset, source: String::new() }))
    }

    pub fn map(items: Vec<(Node, Node)>) -> Self {
        Self::new(Kind::Map(items))
    }

    pub fn seq(items: Vec<Node>) -> Self {
        Self::new(Kind::Seq(items))
    }

    pub fn as_scalar(&self) -> Option<&Scalar> {
        match &self.kind {
            Kind::Scalar(scalar) => Some(scalar),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match &self.as_scalar()?.value {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_map(&self) -> Option<&Vec<(Node, Node)>> {
        match &self.kind {
            Kind::Map(items) => Some(items),
            _ => None,
        }
    }

    /// The value of a key, for a map.
    pub fn get(&self, key: &str) -> Option<&Node> {
        self.as_map()?.iter().find(|(name, _)| name.as_str() == Some(key)).map(|(_, value)| value)
    }

    /// Any node of the tree, keys included, that `test` accepts.
    pub fn any(&self, test: &impl Fn(&Node) -> bool) -> bool {
        test(self)
            || match &self.kind {
                Kind::Map(items) => items.iter().any(|(key, value)| key.any(test) || value.any(test)),
                Kind::Seq(items) => items.iter().any(|item| item.any(test)),
                _ => false,
            }
    }
}

pub fn parse(source: &str) -> Result<Node, Unreadable> {
    // Windows line ends fold and end lines like plain ones.
    let source = &source.strip_prefix('\u{feff}').unwrap_or(source).replace("\r\n", "\n");
    if source.contains('\r') || source.contains('\0') {
        return Err(Unreadable);
    }
    let mut reader = Reader { source, at: 0, depth: 0 };
    reader.gap()?;
    if reader.rest().starts_with("---") && reader.line_starts() && reader.column() == 0 && reader.blank_at(3) {
        reader.at += 3;
    }
    let node = reader.node(-1, true, false)?;
    reader.gap()?;
    if reader.at < source.len() { Err(Unreadable) } else { Ok(node) }
}

struct Reader<'a> {
    source: &'a str,
    at: usize,
    depth: usize,
}

#[derive(Default)]
struct Props {
    tag: Option<String>,
    anchor: bool,
}

const FLOW_MARKS: [char; 5] = [',', '[', ']', '{', '}'];

fn is_blank(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n')
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        &self.source[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    /// Whether the text `offset` bytes on is a blank or the end.
    fn blank_at(&self, offset: usize) -> bool {
        self.source[self.at + offset..].chars().next().is_none_or(is_blank)
    }

    fn line(&self) -> &'a str {
        let rest = self.rest();
        &rest[..rest.find('\n').unwrap_or(rest.len())]
    }

    fn column(&self) -> isize {
        (self.at - self.source[..self.at].rfind('\n').map_or(0, |newline| newline + 1)) as isize
    }

    fn line_starts(&self) -> bool {
        let before = &self.source[..self.at];
        before[before.rfind('\n').map_or(0, |newline| newline + 1)..].bytes().all(|byte| byte == b' ')
    }

    /// Skips blanks, comments and line ends. Whether a line ended.
    fn gap(&mut self) -> Read<bool> {
        let mut crossed = false;
        loop {
            let before = self.at;
            let rest = self.rest();
            self.at += rest.len() - rest.trim_start_matches([' ', '\t']).len();
            let tabs = self.source[before..self.at].contains('\t');
            match self.peek() {
                Some('\n') => {
                    self.at += 1;
                    crossed = true;
                }
                Some('#') if self.at == 0 || self.source[..self.at].ends_with(is_blank) => self.at += self.line().len(),
                // Tabs cannot indent.
                Some(_) if tabs && (crossed || before == 0) => return Err(Unreadable),
                _ => return Ok(crossed),
            }
        }
    }

    fn line_ends(&self) -> Read<()> {
        let line = self.line();
        let rest = line.trim_start_matches([' ', '\t']);
        let comment = rest.starts_with('#') && (rest.len() < line.len() || self.source[..self.at].ends_with(is_blank));
        if rest.is_empty() || comment { Ok(()) } else { Err(Unreadable) }
    }

    /// The node after an indicator of a collection at column `parent`.
    /// `compact`: a block collection may start on the same line. `after_key`: a
    /// sequence may start at the column of its key.
    fn node(&mut self, parent: isize, compact: bool, after_key: bool) -> Read<Node> {
        self.depth += 1;
        if self.depth > 200 {
            return Err(Unreadable);
        }
        let node = self.node_inner(parent, compact, after_key);
        self.depth -= 1;
        node
    }

    fn node_inner(&mut self, parent: isize, compact: bool, after_key: bool) -> Read<Node> {
        let mut crossed = self.gap()?;
        let mut props = Props::default();
        let absent = |reader: &Self, crossed: bool| {
            let sequence = after_key && reader.rest().starts_with('-') && reader.blank_at(1) && reader.column() == parent;
            reader.at == reader.source.len() || (crossed && reader.column() <= parent && !sequence)
        };
        if absent(self, crossed) {
            return self.plain_scalar("", props);
        }
        let mut same_line_props = false;
        while matches!(self.peek(), Some('!' | '&')) {
            self.prop(&mut props, false)?;
            crossed = self.gap()?;
            same_line_props = !crossed;
            if absent(self, crossed) {
                return self.plain_scalar("", props);
            }
        }
        let column = self.column();
        let may_start = (crossed || compact || self.line_starts()) && !same_line_props;
        match self.peek().ok_or(Unreadable)? {
            '-' if self.blank_at(1) => {
                if !may_start || props.tag.is_some() {
                    return Err(Unreadable);
                }
                self.sequence(column).map(|node| Node { anchor: props.anchor, ..node })
            }
            '?' if self.blank_at(1) => {
                if !may_start || props.tag.is_some() {
                    return Err(Unreadable);
                }
                self.mapping(column).map(|node| Node { anchor: props.anchor, ..node })
            }
            '|' | '>' => self.block_scalar(parent.max(0) as usize, props),
            '[' | '{' => {
                let node = self.flow_collection()?;
                if props.tag.is_some() {
                    return Err(Unreadable);
                }
                self.line_ends()?;
                Ok(Node { anchor: props.anchor, ..node })
            }
            '*' => {
                let name = self.word();
                if name.len() < 2 || name.ends_with(':') || props.tag.is_some() || props.anchor {
                    return Err(Unreadable);
                }
                self.line_ends()?;
                Ok(Node::new(Kind::Alias))
            }
            _ if self.key_ahead() => {
                if !may_start || props.tag.is_some() {
                    return Err(Unreadable);
                }
                self.mapping(column).map(|node| Node { anchor: props.anchor, ..node })
            }
            quote @ ('"' | '\'') => {
                let node = self.quoted(quote, parent, props)?;
                self.line_ends()?;
                Ok(node)
            }
            _ => {
                let text = self.plain_text(parent, false)?;
                self.plain_scalar(&text, props)
            }
        }
    }

    fn word(&mut self) -> &'a str {
        let rest = self.rest();
        let word = &rest[..rest.find(|ch| is_blank(ch) || FLOW_MARKS.contains(&ch)).unwrap_or(rest.len())];
        self.at += word.len();
        word
    }

    fn prop(&mut self, props: &mut Props, flow: bool) -> Read<()> {
        let word = self.word();
        // Verbatim tags, and marks that touch the next token.
        if word.contains('<') || word.ends_with(':') || !(self.blank_at(0) || flow) {
            return Err(Unreadable);
        }
        if word.starts_with('&') {
            if props.anchor || word.len() < 2 {
                return Err(Unreadable);
            }
            props.anchor = true;
        } else {
            if props.tag.is_some() {
                return Err(Unreadable);
            }
            props.tag = Some(word.to_owned());
        }
        Ok(())
    }

    /// Whether this line starts with a key of a block mapping.
    fn key_ahead(&self) -> bool {
        let line = self.line();
        let after = match line.chars().next() {
            Some(quote @ ('"' | '\'')) => match quoted_end(line, quote) {
                Some(end) => line[end..].trim_start_matches([' ', '\t']),
                None => return false,
            },
            _ => return plain_key_end(line).is_some(),
        };
        after.strip_prefix(':').is_some_and(|rest| rest.chars().next().is_none_or(is_blank))
    }

    fn sequence(&mut self, column: isize) -> Read<Node> {
        let mut items = Vec::new();
        loop {
            self.at += 1;
            items.push(self.node(column, true, false)?);
            self.gap()?;
            if self.at == self.source.len() || self.column() < column {
                break;
            }
            if self.column() > column || !self.line_starts() {
                return Err(Unreadable);
            }
            if !(self.rest().starts_with('-') && self.blank_at(1)) {
                break;
            }
        }
        Ok(Node::seq(items))
    }

    fn mapping(&mut self, column: isize) -> Read<Node> {
        let mut items: Vec<(Node, Node)> = Vec::new();
        loop {
            let key = if self.rest().starts_with('?') && self.blank_at(1) {
                self.at += 1;
                let key = self.node(column, true, false)?;
                self.gap()?;
                if self.column() != column || !self.line_starts() {
                    return Err(Unreadable);
                }
                key
            } else {
                self.implicit_key()?
            };
            if !self.rest().starts_with(':') || !self.blank_at(1) {
                return Err(Unreadable);
            }
            self.at += 1;
            let value = self.node(column, false, true)?;
            add_pair(&mut items, key, value)?;
            self.gap()?;
            if self.at == self.source.len() || self.column() < column {
                break;
            }
            if self.column() > column || !self.line_starts() {
                return Err(Unreadable);
            }
        }
        Ok(Node::map(items))
    }

    fn implicit_key(&mut self) -> Read<Node> {
        if !self.key_ahead() {
            return Err(Unreadable);
        }
        let key = match self.peek() {
            Some(quote @ ('"' | '\'')) => self.quoted(quote, -1, Props::default())?,
            _ => {
                let line = self.line();
                let text = line[..plain_key_end(line).ok_or(Unreadable)?].trim_end_matches([' ', '\t']);
                self.at += text.len();
                self.plain_scalar(text, Props::default())?
            }
        };
        let rest = self.rest();
        self.at += rest.len() - rest.trim_start_matches([' ', '\t']).len();
        if key.as_scalar().is_some_and(|key| len16(&key.source) > 1024) {
            return Err(Unreadable);
        }
        Ok(key)
    }

    fn flow_collection(&mut self) -> Read<Node> {
        self.depth += 1;
        if self.depth > 200 {
            return Err(Unreadable);
        }
        let map = self.rest().starts_with('{');
        let close = if map { '}' } else { ']' };
        self.at += 1;
        let (mut pairs, mut items) = (Vec::new(), Vec::new());
        loop {
            self.gap()?;
            if self.peek().ok_or(Unreadable)? == close {
                break;
            }
            let item = self.flow_node()?;
            self.gap()?;
            if map {
                if self.peek() != Some(':') {
                    return Err(Unreadable);
                }
                self.at += 1;
                self.gap()?;
                let empty = matches!(self.peek(), Some(',' | '}'));
                let value = if empty { self.plain_scalar("", Props::default())? } else { self.flow_node()? };
                add_pair(&mut pairs, item, value)?;
                self.gap()?;
            } else {
                items.push(item);
            }
            match self.peek().ok_or(Unreadable)? {
                ',' => self.at += 1,
                other if other == close => break,
                _ => return Err(Unreadable),
            }
        }
        self.at += 1;
        self.depth -= 1;
        Ok(Node { flow: true, ..if map { Node::map(pairs) } else { Node::seq(items) } })
    }

    fn flow_node(&mut self) -> Read<Node> {
        let mut props = Props::default();
        while matches!(self.peek(), Some('!' | '&')) {
            self.prop(&mut props, true)?;
            self.gap()?;
        }
        match self.peek().ok_or(Unreadable)? {
            '[' | '{' => {
                let node = self.flow_collection()?;
                if props.tag.is_some() { Err(Unreadable) } else { Ok(Node { anchor: props.anchor, ..node }) }
            }
            '*' => {
                let name = self.word();
                if name.len() < 2 || name.ends_with(':') || props.tag.is_some() || props.anchor {
                    return Err(Unreadable);
                }
                Ok(Node::new(Kind::Alias))
            }
            quote @ ('"' | '\'') => self.quoted(quote, -1, props),
            ',' | ']' | '}' => {
                if props.tag.is_none() && !props.anchor {
                    return Err(Unreadable);
                }
                self.plain_scalar("", props)
            }
            _ => {
                let text = self.plain_text(-1, true)?;
                self.plain_scalar(&text, props)
            }
        }
    }

    /// A plain scalar with its folded lines, up to what ends it.
    fn plain_text(&mut self, parent: isize, flow: bool) -> Read<String> {
        let first = self.peek().ok_or(Unreadable)?;
        let next = self.rest().chars().nth(1);
        let indicator = matches!(first, ',' | '[' | ']' | '{' | '}' | '#' | '&' | '*' | '!' | '|' | '>' | '\'' | '"' | '%' | '@' | '`')
            || (matches!(first, '-' | '?' | ':') && next.is_none_or(|next| is_blank(next) || (flow && FLOW_MARKS.contains(&next))));
        if indicator {
            return Err(Unreadable);
        }
        let mut text = String::new();
        let mut empty_lines = 0;
        loop {
            let line = self.line();
            let end = plain_line_end(line, flow);
            let part = line[..end].trim_end_matches([' ', '\t']);
            if !text.is_empty() {
                if empty_lines == 0 { text.push(' ') } else { (0..empty_lines).for_each(|_| text.push('\n')) }
            }
            text.push_str(part);
            self.at += end;
            // Something other than the end of the line ended it.
            if end < line.len() {
                break;
            }
            let (mark, mut newlines) = (self.at, 0);
            loop {
                let rest = self.rest();
                self.at += rest.len() - rest.trim_start_matches([' ', '\t']).len();
                if self.peek() != Some('\n') {
                    break;
                }
                newlines += 1;
                self.at += 1;
            }
            let continues = self.at < self.source.len()
                && newlines > 0
                && self.peek() != Some('#')
                && (flow && !matches!(self.peek(), Some(',' | ']' | '}' | ':' | '[' | '{')) || !flow && self.column() > parent);
            if !continues {
                self.at = mark;
                break;
            }
            let document_marker = self.column() == 0 && (self.rest().starts_with("---") || self.rest().starts_with("..."));
            if document_marker || (!flow && plain_key_end(self.line()).is_some()) {
                return Err(Unreadable);
            }
            empty_lines = newlines - 1;
        }
        if !flow {
            self.line_ends()?;
        }
        Ok(text)
    }

    fn quoted(&mut self, quote: char, parent: isize, props: Props) -> Read<Node> {
        let rest = self.rest();
        let end = quoted_end(rest, quote).ok_or(Unreadable)?;
        let source = &rest[..end];
        for (newline, _) in source.match_indices('\n') {
            let line = &source[newline + 1..];
            let indent = line.len() - line.trim_start_matches(' ').len();
            if !line[indent..].starts_with('\n') && (indent as isize) <= parent {
                return Err(Unreadable);
            }
        }
        self.at += end;
        let inner = &source[1..end - 1];
        let (style, text) = if quote == '"' { (Style::Double, double_quoted(inner)?) } else { (Style::Single, unfold(inner).replace("''", "'")) };
        scalar(text, style, props)
    }

    fn plain_scalar(&self, text: &str, props: Props) -> Read<Node> {
        scalar(text.to_owned(), Style::Plain, props)
    }

    fn block_scalar(&mut self, parent: usize, props: Props) -> Read<Node> {
        let header = self.line();
        self.at += header.len();
        let style = if header.starts_with('>') { Style::Folded } else { Style::Literal };
        let marks = header[1..].split([' ', '\t']).next().unwrap_or_default();
        let after = header[1 + marks.len()..].trim_start_matches([' ', '\t']);
        let (mut chomp, mut explicit) = (None, 0);
        for mark in marks.chars() {
            match mark {
                '-' | '+' if chomp.is_none() => chomp = Some(mark),
                '1'..='9' if explicit == 0 => explicit = mark as usize - '0' as usize,
                _ => return Err(Unreadable),
            }
        }
        if !after.is_empty() && !after.starts_with('#') {
            return Err(Unreadable);
        }
        if self.at < self.source.len() {
            self.at += 1;
        }

        // Every line that is empty or indented more than the parent belongs to it.
        let mut lines: Vec<(usize, &str)> = Vec::new();
        let mut trim = if explicit > 0 { parent + explicit } else { 0 };
        while self.at < self.source.len() {
            let line = self.line();
            let content = line.trim_start_matches(' ');
            let indent = line.len() - content.len();
            if content.is_empty() {
                lines.push((indent, ""));
            } else {
                let least = if self.root() { parent } else { parent + 1 };
                if indent < least || (self.root() && indent < trim) {
                    break;
                }
                if trim == 0 {
                    trim = indent;
                    // Leading empty lines must not be indented more than the text.
                    if lines.iter().any(|(blank, _)| *blank > indent) {
                        return Err(Unreadable);
                    }
                } else if indent < trim {
                    return Err(Unreadable);
                }
                lines.push((indent, content));
            }
            self.at += line.len();
            if self.at == self.source.len() {
                break;
            }
            self.at += 1;
        }
        let ended = self.source[..self.at].ends_with('\n');
        scalar(block_text(&lines, trim, style, chomp, ended), style, props)
    }

    fn root(&self) -> bool {
        self.depth <= 1
    }
}

fn add_pair(items: &mut Vec<(Node, Node)>, key: Node, value: Node) -> Read<()> {
    let same = |other: &Node| match (key.as_scalar(), other.as_scalar()) {
        (Some(key), Some(other)) => key.value == other.value,
        _ => false,
    };
    if items.iter().any(|(other, _)| same(other)) {
        return Err(Unreadable);
    }
    items.push((key, value));
    Ok(())
}

/// Where a plain key on this line ends: before its colon.
fn plain_key_end(line: &str) -> Option<usize> {
    let end = plain_line_end(line, false);
    line[end..].starts_with(':').then_some(end)
}

/// Where a plain scalar stops on a line: before `: `, ` #`, or a flow mark.
fn plain_line_end(line: &str, flow: bool) -> usize {
    let mut previous = '\n';
    for (index, ch) in line.char_indices() {
        let next = line[index + ch.len_utf8()..].chars().next();
        let stops = match ch {
            ':' => next.is_none_or(|next| is_blank(next) || (flow && FLOW_MARKS.contains(&next))),
            '#' => is_blank(previous) && index > 0,
            _ => flow && FLOW_MARKS.contains(&ch),
        };
        if stops {
            return index;
        }
        previous = ch;
    }
    line.len()
}

/// The end of a quoted scalar, after its closing quote.
fn quoted_end(text: &str, quote: char) -> Option<usize> {
    let mut chars = text.char_indices().skip(1).peekable();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\\' if quote == '"' => drop(chars.next()),
            '\'' if quote == '\'' && chars.peek().is_some_and(|(_, next)| *next == '\'') => drop(chars.next()),
            _ if ch == quote => return Some(index + 1),
            _ => {}
        }
    }
    None
}

/// Folds the lines of a quoted scalar: one line end is a space, more are one fewer.
fn unfold(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let blanks = [' ', '\t'];
    let mut out = String::new();
    let mut separator = " ";
    for (index, line) in lines.iter().enumerate() {
        let (first, last) = (index == 0, index == lines.len() - 1);
        let line = if first { line } else { line.trim_start_matches(blanks) };
        let line = if last { line } else { line.trim_end_matches(blanks) };
        if first {
            out.push_str(line);
        } else if line.is_empty() && !last {
            if separator == "\n" { out.push('\n') } else { separator = "\n" }
        } else {
            out.push_str(separator);
            out.push_str(line);
            separator = " ";
        }
    }
    out
}

fn double_quoted(text: &str) -> Read<String> {
    let chars: Vec<char> = text.chars().collect();
    let blank = |ch: Option<&char>| matches!(ch, Some(' ' | '\t'));
    let mut out = String::new();
    let mut at = 0;
    while at < chars.len() {
        match chars[at] {
            '\n' => {
                let mut newlines = 0;
                while at + 1 < chars.len() && is_blank(chars[at + 1]) {
                    newlines += usize::from(chars[at + 1] == '\n');
                    at += 1;
                }
                if newlines == 0 { out.push(' ') } else { (0..newlines).for_each(|_| out.push('\n')) }
            }
            '\\' => {
                at += 1;
                match *chars.get(at).ok_or(Unreadable)? {
                    '\n' => {
                        while blank(chars.get(at + 1)) {
                            at += 1;
                        }
                    }
                    kind @ ('x' | 'u' | 'U') => {
                        let length = match kind {
                            'x' => 2,
                            'u' => 4,
                            _ => 8,
                        };
                        let digits: String = chars.get(at + 1..at + 1 + length).ok_or(Unreadable)?.iter().collect();
                        let code = u32::from_str_radix(&digits, 16).map_err(|_| Unreadable)?;
                        out.push(char::from_u32(code).ok_or(Unreadable)?);
                        at += length;
                    }
                    escape => out.push(match escape {
                        '0' => '\0',
                        'a' => '\u{7}',
                        'b' => '\u{8}',
                        'e' => '\u{1b}',
                        'f' => '\u{c}',
                        'n' => '\n',
                        'r' => '\r',
                        't' | '\t' => '\t',
                        'v' => '\u{b}',
                        'N' => '\u{85}',
                        '_' => '\u{a0}',
                        'L' => '\u{2028}',
                        'P' => '\u{2029}',
                        ' ' | '"' | '/' | '\\' => escape,
                        _ => return Err(Unreadable),
                    }),
                }
            }
            ' ' | '\t' => {
                // Blanks before a line end do not count.
                let start = at;
                while blank(chars.get(at + 1)) {
                    at += 1;
                }
                if chars.get(at + 1) != Some(&'\n') {
                    out.extend(&chars[start..=at]);
                }
            }
            ch => out.push(ch),
        }
        at += 1;
    }
    Ok(out)
}

/// `ended`: the last line has a line end.
fn block_text(lines: &[(usize, &str)], trim: usize, style: Style, chomp: Option<char>, ended: bool) -> String {
    let content_end = lines.iter().rposition(|(_, content)| !content.is_empty()).map_or(0, |last| last + 1);
    if content_end == 0 {
        return if chomp == Some('+') { "\n".repeat(lines.len()) } else { String::new() };
    }
    // Trailing lines of blanks beyond the indentation are text.
    let end = (content_end..lines.len()).rev().find(|index| lines[*index].0 > trim).map_or(content_end, |index| index + 1);
    let start = lines.iter().position(|(_, content)| !content.is_empty()).unwrap_or(0);
    let mut out = "\n".repeat(start);
    let (mut separator, mut more_indented) = ("", false);
    for (indent, content) in &lines[start..end] {
        let extra = " ".repeat(indent.saturating_sub(trim));
        if style == Style::Literal {
            out.push_str(separator);
            out.push_str(&extra);
            out.push_str(content);
            separator = "\n";
        } else if *indent > trim || content.starts_with('\t') {
            // Lines indented more are not folded.
            if separator == " " {
                separator = "\n";
            } else if !more_indented && separator == "\n" {
                separator = "\n\n";
            }
            out.push_str(separator);
            out.push_str(&extra);
            out.push_str(content);
            separator = "\n";
            more_indented = true;
        } else if content.is_empty() {
            if separator == "\n" { out.push('\n') } else { separator = "\n" }
        } else {
            out.push_str(separator);
            out.push_str(content);
            separator = " ";
            more_indented = false;
        }
    }
    match chomp {
        Some('-') => {}
        Some(_) => {
            for (indent, _) in &lines[end..] {
                out.push('\n');
                out.push_str(&" ".repeat(indent.saturating_sub(trim)));
            }
            if ended || !out.ends_with('\n') {
                out.push('\n');
            }
        }
        None => out.push('\n'),
    }
    out
}

fn is_null(text: &str) -> bool {
    matches!(text, "" | "~" | "null" | "Null" | "NULL")
}

fn boolean(text: &str) -> Option<bool> {
    match text {
        "true" | "True" | "TRUE" => Some(true),
        "false" | "False" | "FALSE" => Some(false),
        _ => None,
    }
}

fn number(text: &str) -> Option<f64> {
    let radix = |digits: &str, radix| digits.chars().try_fold(0.0, |sum: f64, digit| Some(sum * f64::from(radix) + f64::from(digit.to_digit(radix)?)));
    if let Some(digits) = text.strip_prefix("0o").filter(|digits| !digits.is_empty()) {
        return radix(digits, 8);
    }
    if let Some(digits) = text.strip_prefix("0x").filter(|digits| !digits.is_empty()) {
        return radix(digits, 16);
    }
    match text.trim_start_matches(['+', '-']) {
        ".inf" | ".Inf" | ".INF" if text.len() <= 5 => return Some(if text.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY }),
        ".nan" | ".NaN" | ".NAN" if text.len() == 4 => return Some(f64::NAN),
        _ => {}
    }
    re!(r"^[-+]?(?:\.[0-9]+|[0-9]+(?:\.[0-9]*)?)(?:[eE][-+]?[0-9]+)?$").test(text).then(|| text.parse().ok()).flatten()
}

fn scalar(text: String, style: Style, props: Props) -> Read<Node> {
    let value = match props.tag.as_deref() {
        // Loader expressions are never evaluated here.
        Some("!!js" | "!!str" | "!") => Value::Text(text.clone()),
        Some(tag) => match (tag, number(&text)) {
            ("!!null", _) if is_null(&text) => Value::Null,
            ("!!bool", _) => Value::Bool(boolean(&text).ok_or(Unreadable)?),
            ("!!int", Some(number)) if !text.contains('.') && (text.starts_with("0x") || !text.contains(['e', 'E'])) => Value::Number(number),
            ("!!float", Some(number)) if text.contains(['.', 'e', 'E']) && !text.starts_with("0x") => Value::Number(number),
            _ => return Err(Unreadable),
        },
        None if style != Style::Plain => Value::Text(text.clone()),
        None if is_null(&text) => Value::Null,
        None => match (boolean(&text), number(&text)) {
            (Some(value), _) => Value::Bool(value),
            (_, Some(number)) => Value::Number(number),
            _ => Value::Text(text.clone()),
        },
    };
    let kind = Kind::Scalar(Scalar { value, style, source: text });
    Ok(Node { kind, tag: props.tag, anchor: props.anchor, flow: false })
}

#[derive(Clone)]
struct Layout {
    indent: String,
    in_flow: bool,
    implicit_key: bool,
}

/// A document holding `node`, which has no anchors or aliases.
pub fn write(node: &Node) -> String {
    format!("{}\n", write_node(node, &Layout { indent: String::new(), in_flow: false, implicit_key: false }))
}

fn write_node(node: &Node, layout: &Layout) -> String {
    let text = match &node.kind {
        Kind::Scalar(scalar) => write_scalar(scalar, layout),
        Kind::Alias => String::new(),
        Kind::Map(items) => {
            let inner = Layout { implicit_key: false, ..layout.clone() };
            write_collection(items, ("{", "}"), "", node.flow, layout, &|(key, value), indent, in_flow| {
                write_pair(key, value, &Layout { indent, in_flow, ..inner.clone() })
            })
        }
        Kind::Seq(items) => write_collection(items, ("[", "]"), "- ", node.flow, layout, &|item, indent, in_flow| {
            write_node(item, &Layout { indent, in_flow, implicit_key: false })
        }),
    };
    match &node.tag {
        Some(tag) => format!("{tag} {text}"),
        None => text,
    }
}

fn write_collection<T>(
    items: &[T],
    (open, close): (&str, &str),
    prefix: &str,
    flow: bool,
    layout: &Layout,
    write_item: &dyn Fn(&T, String, bool) -> String,
) -> String {
    let indent = &layout.indent;
    if items.is_empty() {
        return format!("{open}{close}");
    }
    let item_indent = if prefix.is_empty() { indent.clone() } else { format!("{indent}  ") };
    if !flow && !layout.in_flow {
        let lines: Vec<_> = items.iter().map(|item| format!("{prefix}{}", write_item(item, item_indent.clone(), false))).collect();
        return lines.join(&format!("\n{indent}"));
    }
    let lines: Vec<_> = items.iter().map(|item| write_item(item, format!("{item_indent}  "), true)).collect();
    if lines.iter().any(|line| line.contains('\n')) {
        format!("{open}\n{indent}  {}\n{indent}{close}", lines.join(&format!(",\n{indent}  ")))
    } else {
        format!("{open} {} {close}", lines.join(", "))
    }
}

fn write_pair(key: &Node, value: &Node, layout: &Layout) -> String {
    let indent = &layout.indent;
    let mut explicit = match key.as_scalar() {
        Some(scalar) => matches!(scalar.style, Style::Literal | Style::Folded),
        None => true,
    };
    let inner = Layout { indent: format!("{indent}  "), in_flow: layout.in_flow, implicit_key: !explicit };
    let mut out = write_node(key, &inner);
    explicit |= !layout.in_flow && len16(&out) > 1024;
    out = if explicit { format!("? {out}\n{indent}:") } else { format!("{out}:") };
    let text = write_node(value, &Layout { implicit_key: false, ..inner.clone() });
    let items = match &value.kind {
        Kind::Map(items) => Some(items.len()),
        Kind::Seq(items) => Some(items.len()),
        _ => None,
    };
    match items {
        Some(count) if !explicit => {
            let flow = layout.in_flow || value.flow || count == 0;
            out.push_str(&if text.contains('\n') || !flow { format!("\n{}", inner.indent) } else { " ".to_owned() });
        }
        _ if text.is_empty() || text.starts_with('\n') => {}
        _ => out.push(' '),
    }
    out + &text
}

fn write_scalar(scalar: &Scalar, layout: &Layout) -> String {
    match &scalar.value {
        Value::Text(text) => write_text(text, scalar.style, layout),
        Value::Null if is_null(&scalar.source) => scalar.source.clone(),
        Value::Null => "null".to_owned(),
        Value::Bool(value) if boolean(&scalar.source) == Some(*value) => scalar.source.clone(),
        Value::Bool(value) => value.to_string(),
        Value::Number(number) => write_number(*number, &scalar.source),
    }
}

fn write_number(value: f64, source: &str) -> String {
    if !value.is_finite() {
        return if value.is_nan() {
            ".nan"
        } else if value < 0.0 {
            "-.inf"
        } else {
            ".inf"
        }
        .to_owned();
    }
    if source.starts_with("0o") {
        return format!("0o{:o}", value as u128);
    }
    if source.starts_with("0x") {
        return format!("0x{:x}", value as u128);
    }
    if source.contains(['e', 'E']) {
        let text = format!("{value:e}");
        return if text.contains("e-") { text } else { text.replace('e', "e+") };
    }
    let mut text = if value == 0.0 && value.is_sign_negative() { "-0".to_owned() } else { number_text(value) };
    // Final zeros of a decimal stay.
    let fraction = source.split_once('.').map(|(_, fraction)| fraction).filter(|fraction| fraction.ends_with('0'));
    if let Some(fraction) = fraction.filter(|_| !text.contains('e')) {
        let shown = text.split_once('.').map_or(0, |(_, shown)| shown.len());
        if shown == 0 {
            text.push('.');
        }
        (shown..fraction.len()).for_each(|_| text.push('0'));
    }
    text
}

/// As YAML 1.1 readers would take such a line for the start of a document.
fn has_document_marker(text: &str) -> bool {
    text.split('\n').any(|line| line.starts_with('%') || line.starts_with("---") || line.starts_with("..."))
}

fn write_text(text: &str, style: Style, layout: &Layout) -> String {
    let control = text.chars().any(|ch| matches!(ch, '\0'..='\u{8}' | '\u{b}'..='\u{1f}' | '\u{7f}'..='\u{9f}'));
    match style {
        Style::Double => double_text(text, layout),
        _ if control => double_text(text, layout),
        Style::Single => single_text(text, layout),
        Style::Literal | Style::Folded if layout.implicit_key || layout.in_flow => quoted_text(text, layout),
        Style::Literal | Style::Folded => block_layout(text, style, layout),
        Style::Plain | Style::Unset => plain_layout(text, style, layout),
    }
}

fn plain_layout(text: &str, style: Style, layout: &Layout) -> String {
    let lines = text.contains('\n');
    if (layout.implicit_key && lines) || (layout.in_flow && text.contains(['[', ']', '{', '}', ','])) {
        return quoted_text(text, layout);
    }
    if re!(r#"^[\n\t ,[\]{}#&*!|>'"%@`]|^[?-]$|^[?-][ \t]|[\n:][ \t]|[ \t]\n|[\n\t ]#|[\n\t :]$"#).test(text) {
        return if layout.implicit_key || layout.in_flow || !lines { quoted_text(text, layout) } else { block_layout(text, style, layout) };
    }
    if !layout.implicit_key && !layout.in_flow && style != Style::Plain && lines {
        return block_layout(text, style, layout);
    }
    if has_document_marker(text) {
        if layout.indent.is_empty() {
            return block_layout(text, style, layout);
        }
        if layout.implicit_key && layout.indent == "  " {
            return quoted_text(text, layout);
        }
    }
    let shown = re!(r"\n+", "g").replace_all_with(text, |found| format!("{}\n{}", found.at(0), layout.indent));
    // What would be read as another type needs quotes.
    if is_null(&shown) || boolean(&shown).is_some() || number(&shown).is_some() { quoted_text(text, layout) } else { shown }
}

fn quoted_text(text: &str, layout: &Layout) -> String {
    if text.contains('"') && !text.contains('\'') { single_text(text, layout) } else { double_text(text, layout) }
}

fn quoted_indent(text: &str, layout: &Layout) -> String {
    if layout.indent.is_empty() && has_document_marker(text) { "  ".to_owned() } else { layout.indent.clone() }
}

fn single_text(text: &str, layout: &Layout) -> String {
    if (layout.implicit_key && text.contains('\n')) || re!(r"[ \t]\n|\n[ \t]").test(text) {
        return double_text(text, layout);
    }
    let indent = quoted_indent(text, layout);
    format!("'{}'", re!(r"\n+", "g").replace_all_with(&text.replace('\'', "''"), |found| format!("{}\n{indent}", found.at(0))))
}

fn double_text(text: &str, layout: &Layout) -> String {
    let json = stringify(text);
    let (chars, short) = (json.chars().collect::<Vec<_>>(), len16(&json) < 40);
    let indent = quoted_indent(text, layout);
    let is = |at: usize, ch: char| chars.get(at) == Some(&ch);
    let mut out = String::new();
    let mut at = 0;
    while at < chars.len() {
        // A blank before a line end needs an escape to survive folding.
        if chars[at] == ' ' && is(at + 1, '\\') && is(at + 2, 'n') {
            out.push_str("\\ ");
            at += 1;
        }
        if chars[at] != '\\' {
            out.push(chars[at]);
            at += 1;
            continue;
        }
        match chars[at + 1] {
            'u' => {
                let code: String = chars[at + 2..at + 6].iter().collect();
                match code.as_str() {
                    "0000" => out.push_str("\\0"),
                    "0007" => out.push_str("\\a"),
                    "000b" => out.push_str("\\v"),
                    "001b" => out.push_str("\\e"),
                    code if code.starts_with("00") => out.push_str(&format!("\\x{}", &code[2..])),
                    code => out.push_str(&format!("\\u{code}")),
                }
                at += 6;
            }
            'n' if !(layout.implicit_key || is(at + 2, '"') || short) => {
                // Folding takes away the first line end.
                out.push_str("\n\n");
                while is(at + 2, '\\') && is(at + 3, 'n') && !is(at + 4, '"') {
                    out.push('\n');
                    at += 2;
                }
                out.push_str(&indent);
                if is(at + 2, ' ') {
                    out.push('\\');
                }
                at += 2;
            }
            escaped => {
                out.push('\\');
                out.push(escaped);
                at += 2;
            }
        }
    }
    out
}

fn block_layout(text: &str, style: Style, layout: &Layout) -> String {
    if re!(r"\n[\t ]+$").test(text) {
        return quoted_text(text, layout);
    }
    let indent = quoted_indent(text, layout);
    let literal = style != Style::Folded;
    let mark = if literal { '|' } else { '>' };
    if text.is_empty() {
        return format!("{mark}\n");
    }
    let body = text.trim_end_matches(['\n', '\t', ' ']);
    let end = &text[body.len()..];
    let chomp = match end.find('\n') {
        None => "-",
        Some(first) if body.is_empty() || first != end.len() - 1 => "+",
        Some(_) => "",
    };
    let end = re!(r"(^|(?<!\n))\n+(?!\n|$)", "g").replace_all_with(end.strip_suffix('\n').unwrap_or(end), |found| format!("{}{indent}", found.at(0)));
    // An indentation mark when the text itself starts with blanks.
    let lead = body.len() - body.trim_start_matches([' ', '\n']).len();
    let starts_with_space = body[..lead].contains(' ');
    let start = &body[..body[..lead].rfind('\n').map_or(lead, |newline| newline + 1)];
    let body = &body[start.len()..];
    let indented = |text: &str| re!(r"\n+", "g").replace_all_with(text, |found| format!("{}{indent}", found.at(0)));
    let start = indented(start);
    let size = match (starts_with_space, indent.is_empty()) {
        (false, _) => "",
        (true, true) => "1",
        (true, false) => "2",
    };
    let body = if literal {
        body.to_owned()
    } else {
        let spread = re!(r"\n+", "g").replace_all_with(body, |found| format!("\n{}", found.at(0)));
        // Lines indented more are not folded.
        re!(r"(?:^|\n)([\t ].*)(?:([\n\t ]*)\n(?![\n\t ]))?", "g").replace_all_with(&spread, |found| format!("{}{}", found.at(1), found.at(2)))
    };
    format!("{mark}{size}{chomp}\n{indent}{start}{}{end}", indented(&body))
}
