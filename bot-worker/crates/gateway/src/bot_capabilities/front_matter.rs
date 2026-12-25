//! The YAML at the start of a `SKILL.md`, read by the rules of the `yaml`
//! package with `{ schema: "core", uniqueKeys: true }`: any error or warning
//! makes the whole block unusable.
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use saphyr_parser::{Event, Parser, ScalarStyle, Tag};
use tb_js::{json, re};
use tb_state::service_lifecycle_log::contain_panic;

/// More levels than this overflow the stack of the original, which is an error
/// there too.
const MAX_DEPTH: usize = 1000;
/// `toJS({ maxAliasCount: 20 })`
const MAX_ALIAS_COUNT: usize = 20;

/// The two fields a list of skills shows, when they are texts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Fields {
    pub name: Option<String>,
    pub description: Option<String>,
}

/// `None` when the original would report an error or a warning.
pub(super) fn read_fields(yaml: &str) -> Option<Fields> {
    // The parser is well tested but not free of `unwrap`; one odd file must not
    // take the whole list with it.
    let read = |yaml: &str| contain_panic(|| Tree::parse(yaml)?.fields()).flatten();
    // The original knows the halves of a character that JSON writes for one
    // outside the basic plane; this parser takes them for an error.
    read(yaml).or_else(|| surrogates_joined(yaml).and_then(|yaml| read(&yaml)))
}

fn surrogates_joined(yaml: &str) -> Option<String> {
    let halves = re!(r"\\u([dD][89abAB][0-9a-fA-F]{2})\\u([dD][c-fC-F][0-9a-fA-F]{2})|\\u[dD][89a-fA-F][0-9a-fA-F]{2}");
    halves.test(yaml).then(|| {
        halves.replace_all_with(yaml, |found| {
            let half = |group: usize| u32::from_str_radix(found.at(group), 16).unwrap_or(0);
            match found.get(1) {
                Some(_) => format!("\\U{:08X}", 0x10000 + ((half(1) - 0xD800) << 10) + (half(2) - 0xDC00)),
                None => "\\uFFFD".to_owned(),
            }
        })
    })
}

/// Tabs are no indentation. The parser only sees that further down.
fn starts_with_a_tab(yaml: &str) -> bool {
    re!(r"^(?:[ \t]*(?:#[^\n]*)?\r?\n)*[ ]*\t[ \t]*[^\s{\[#]").test(yaml)
}

#[derive(Clone, Debug, PartialEq)]
enum Scalar {
    Text(String),
    Null,
    Bool(bool),
    Number(f64),
}

impl Scalar {
    /// A plain scalar in the core schema.
    fn plain(text: &str) -> Self {
        if re!(r"^(?:~|[Nn]ull|NULL)?$").test(text) {
            return Self::Null;
        }
        if re!(r"^(?:[Tt]rue|TRUE|[Ff]alse|FALSE)$").test(text) {
            return Self::Bool(text.starts_with(['t', 'T']));
        }
        number(text).map_or_else(|| Self::Text(text.to_owned()), Self::Number)
    }

    /// With an explicit tag, unless that is one the core schema cannot resolve.
    fn tagged(tag: &str, text: &str) -> Option<Self> {
        let plain = || Self::plain(text);
        match tag {
            "!" | "tag:yaml.org,2002:str" => Some(Self::Text(text.to_owned())),
            "tag:yaml.org,2002:null" => Some(plain()).filter(|value| *value == Self::Null),
            "tag:yaml.org,2002:bool" => Some(plain()).filter(|value| matches!(value, Self::Bool(_))),
            "tag:yaml.org,2002:int" => Some(plain()).filter(|value| matches!(value, Self::Number(_)) && is_integer(text)),
            "tag:yaml.org,2002:float" => Some(plain()).filter(|value| matches!(value, Self::Number(_)) && !is_integer(text)),
            _ => None,
        }
    }

    /// Equal keys have equal texts here. `NaN` differs from itself.
    fn identity(&self) -> Option<String> {
        match self {
            Self::Text(text) => Some(format!("\"{text}")),
            Self::Null => Some("null".to_owned()),
            Self::Bool(flag) => Some(flag.to_string()),
            Self::Number(number) => (!number.is_nan()).then(|| json::number_text(*number + 0.0)),
        }
    }
}

fn is_integer(text: &str) -> bool {
    re!(r"^(?:0o[0-7]+|[-+]?[0-9]+|0x[0-9a-fA-F]+)$").test(text)
}

fn number(text: &str) -> Option<f64> {
    let digits =
        |digits: &str, radix: u32| digits.chars().filter_map(|digit| digit.to_digit(radix)).fold(0.0, |sum, digit| sum * f64::from(radix) + f64::from(digit));
    if re!(r"^0o[0-7]+$").test(text) {
        return Some(digits(&text[2..], 8));
    }
    if re!(r"^0x[0-9a-fA-F]+$").test(text) {
        return Some(digits(&text[2..], 16));
    }
    if re!(r"^(?:[-+]?\.(?:inf|Inf|INF)|\.nan|\.NaN|\.NAN)$").test(text) {
        return Some(match text.as_bytes()[0] {
            b'-' => f64::NEG_INFINITY,
            _ if text.to_ascii_lowercase().ends_with("inf") => f64::INFINITY,
            _ => f64::NAN,
        });
    }
    let decimal = re!(r"^[-+]?(?:\.[0-9]+|[0-9]+(?:\.[0-9]*)?)(?:[eE][-+]?[0-9]+)?$").test(text);
    decimal.then(|| text.parse().ok()).flatten()
}

enum Node {
    Scalar(Scalar),
    List(Vec<usize>),
    Map(Vec<(usize, usize)>),
    /// Of the anchor with this number.
    Alias(usize),
}

/// A document as a list of nodes, so that depth costs no stack.
#[derive(Default)]
struct Tree {
    nodes: Vec<Node>,
    /// The node of every anchor.
    anchors: HashMap<usize, usize>,
    has_alias: bool,
}

/// A collection that is not complete yet.
struct Open {
    node: usize,
    key: Option<usize>,
    keys: HashSet<String>,
}

fn tag_name(tag: &Tag) -> String {
    format!("{}{}", tag.handle, tag.suffix)
}

impl Tree {
    fn parse(yaml: &str) -> Option<Self> {
        if starts_with_a_tab(yaml) {
            return None;
        }
        let mut tree = Self::default();
        let mut open: Vec<Open> = Vec::new();
        let mut documents = 0;
        for event in Parser::new_from_str(yaml) {
            let (event, _) = event.ok()?;
            let collection = |tag: Option<Cow<Tag>>, own: &str| tag.is_none_or(|tag| ["!", own].contains(&tag_name(&tag).as_str()));
            let (node, anchor) = match event {
                Event::Nothing | Event::StreamStart | Event::StreamEnd | Event::DocumentEnd => continue,
                Event::DocumentStart(_) => {
                    documents += 1;
                    if documents > 1 {
                        return None;
                    }
                    continue;
                }
                Event::SequenceEnd | Event::MappingEnd => {
                    open.pop()?;
                    continue;
                }
                Event::Alias(anchor) => {
                    tree.has_alias = true;
                    (Node::Alias(anchor), 0)
                }
                // Inside a flow collection this is no block text, but no plain one either.
                Event::Scalar(text, ScalarStyle::Plain, ..) if text.starts_with(['|', '>']) => return None,
                Event::Scalar(text, style, anchor, tag) => {
                    let value = match tag {
                        Some(tag) => Scalar::tagged(&tag_name(&tag), &text)?,
                        None if style == ScalarStyle::Plain => Scalar::plain(&text),
                        None => Scalar::Text(text.into_owned()),
                    };
                    (Node::Scalar(value), anchor)
                }
                Event::SequenceStart(anchor, tag) => (collection(tag, "tag:yaml.org,2002:seq").then(|| Node::List(Vec::new()))?, anchor),
                Event::MappingStart(anchor, tag) => (collection(tag, "tag:yaml.org,2002:map").then(|| Node::Map(Vec::new()))?, anchor),
            };
            let index = tree.add(node, anchor, open.last_mut())?;
            if matches!(tree.nodes[index], Node::List(_) | Node::Map(_)) {
                open.push(Open { node: index, key: None, keys: HashSet::new() });
                if open.len() > MAX_DEPTH {
                    return None;
                }
            }
        }
        Some(tree)
    }

    /// `None` when the node repeats a key of its map.
    fn add(&mut self, node: Node, anchor: usize, parent: Option<&mut Open>) -> Option<usize> {
        let index = self.nodes.len();
        if anchor > 0 {
            self.anchors.insert(anchor, index);
        }
        if let Some(parent) = parent {
            match (&mut self.nodes[parent.node], parent.key.take()) {
                (Node::List(items), _) => items.push(index),
                (Node::Map(pairs), Some(key)) => pairs.push((key, index)),
                _ => {
                    if let Node::Scalar(key) = &node
                        && let Some(identity) = key.identity()
                        && !parent.keys.insert(identity)
                    {
                        return None;
                    }
                    parent.key = Some(index);
                }
            }
        }
        self.nodes.push(node);
        Some(index)
    }

    /// The text a node stands for.
    fn text(&self, node: usize) -> Option<&str> {
        match self.nodes.get(node)? {
            Node::Scalar(Scalar::Text(text)) => Some(text),
            Node::Alias(anchor) => self.anchors.get(anchor).and_then(|node| self.text(*node)),
            _ => None,
        }
    }

    fn fields(&self) -> Option<Fields> {
        if self.has_alias {
            Aliases { tree: self, anchored: self.anchors.values().copied().collect(), used: HashMap::new() }.resolve(0)?;
        }
        let mut fields = Fields::default();
        let Some(Node::Map(pairs)) = self.nodes.first() else { return Some(fields) };
        for (key, value) in pairs {
            let field = match self.text(*key) {
                Some("name") => &mut fields.name,
                Some("description") => &mut fields.description,
                _ => continue,
            };
            *field = self.text(*value).map(str::to_owned);
        }
        Some(fields)
    }
}

/// `doc.toJS()` as far as it counts aliases: too many of them are refused as a
/// "resource exhaustion attack".
struct Aliases<'a> {
    tree: &'a Tree,
    anchored: HashSet<usize>,
    /// By anchored node: how often it was used, and how many aliases it contains
    /// itself.
    used: HashMap<usize, (usize, usize)>,
}

impl Aliases<'_> {
    fn resolve(&mut self, node: usize) -> Option<()> {
        if self.anchored.contains(&node) {
            self.used.insert(node, (1, 0));
        }
        match &self.tree.nodes[node] {
            Node::Scalar(_) => {}
            Node::List(items) => items.iter().try_for_each(|item| self.resolve(*item))?,
            Node::Map(pairs) => pairs.iter().try_for_each(|(key, value)| self.resolve(*key).and_then(|()| self.resolve(*value)))?,
            Node::Alias(anchor) => {
                let source = *self.tree.anchors.get(anchor)?;
                let (count, mut inner) = *self.used.get(&source)?;
                if inner == 0 {
                    inner = self.count(source);
                }
                self.used.insert(source, (count + 1, inner));
                if (count + 1) * inner > MAX_ALIAS_COUNT {
                    return None;
                }
            }
        }
        Some(())
    }

    /// `getAliasCount`
    fn count(&self, node: usize) -> usize {
        match &self.tree.nodes[node] {
            Node::Scalar(_) => 1,
            Node::List(items) => items.iter().map(|item| self.count(*item)).max().unwrap_or(0),
            Node::Map(pairs) => pairs.iter().map(|(key, value)| self.count(*key).max(self.count(*value))).max().unwrap_or(0),
            Node::Alias(anchor) => self.tree.anchors.get(anchor).and_then(|source| self.used.get(source)).map_or(0, |(count, inner)| count * inner),
        }
    }
}

#[cfg(test)]
#[path = "front_matter_tests.rs"]
mod tests;
