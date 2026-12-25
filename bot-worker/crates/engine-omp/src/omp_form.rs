//! `src/codex/omp-form.ts`: the fields of a form that omp asks to show.
use std::collections::{HashMap, HashSet};
use std::ptr;

use indexmap::IndexMap;
use tb_engine_pi::pi_question_identity::PiQuestionSelection;
use tb_js::html::{Event, parse};
use tb_js::json::ValueExt;
use tb_js::string::{trim, trim_end};
use tb_js::{Value, number, re};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OmpParsedFormOption {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
    /// Picked before the user answers.
    pub checked: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OmpFieldKind {
    Radio,
    Checkbox,
    Select,
    #[default]
    Text,
    Textarea,
    Number,
    /// One yes/no question of a `<booldeck>`, answered with true or false.
    Card,
}

impl OmpFieldKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Radio => "radio",
            Self::Checkbox => "checkbox",
            Self::Select => "select",
            Self::Text => "text",
            Self::Textarea => "textarea",
            Self::Number => "number",
            Self::Card => "card",
        }
    }

    /// Answered with words, not with options.
    pub fn is_free_text(self) -> bool {
        matches!(self, Self::Text | Self::Textarea | Self::Number)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OmpParsedFormField {
    pub name: String,
    pub kind: OmpFieldKind,
    /// The question.
    pub label: String,
    /// The text of the form around the field, as Markdown.
    pub context: Option<String>,
    pub placeholder: Option<String>,
    pub prefill: Option<String>,
    pub options: Vec<OmpParsedFormOption>,
    pub required: bool,
    /// omp takes a list of values; without it exactly one value or none.
    pub list: bool,
    /// omp takes an answer that is none of the options.
    pub other: bool,
}

struct Tag {
    name: String,
    attributes: IndexMap<String, String>,
    children: Vec<Node>,
}

enum Node {
    Tag(Tag),
    Text(String),
}

impl Tag {
    fn new(name: String, attributes: IndexMap<String, String>) -> Self {
        Self { name, attributes, children: Vec::new() }
    }

    fn get(&self, key: &str) -> &str {
        self.attributes.get(key).map_or("", String::as_str)
    }

    fn has(&self, key: &str) -> bool {
        self.attributes.contains_key(key)
    }

    /// The tags directly below.
    fn tags(&self) -> impl Iterator<Item = &Tag> {
        self.children.iter().filter_map(|child| match child {
            Node::Tag(tag) => Some(tag),
            Node::Text(_) => None,
        })
    }

    /// Every tag below that is one of `names`, in the order of the page.
    fn all(&self, names: &[&str]) -> Vec<&Tag> {
        let mut found = Vec::new();
        for tag in self.tags() {
            if names.contains(&&*tag.name) {
                found.push(tag);
            }
            found.extend(tag.all(names));
        }
        found
    }
}

/// Content that is no text of the form.
const SKIPPED: &[&str] = &["button", "head", "iframe", "link", "meta", "noscript", "script", "style", "svg", "template", "title"];
/// Tags that end the line of text before and after them.
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "card",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "legend",
    "li",
    "main",
    "nav",
    "p",
    "section",
    "summary",
];
const CONTROLS: &[&str] = &["input", "select", "textarea"];
/// Inputs that ask nothing.
const SILENT: &[&str] = &["button", "file", "hidden", "image", "reset", "submit"];

fn some(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

fn one_line(raw: &str) -> String {
    trim(&re!(r"\s+", "g").replace_all(raw, " ")).to_owned()
}

/// `a || b || …`
fn first<const N: usize>(texts: [&str; N]) -> String {
    texts.into_iter().find(|text| !text.is_empty()).unwrap_or_default().to_owned()
}

fn read_tags(html: &str) -> Tag {
    let mut open = vec![Tag::new(String::new(), IndexMap::new())];
    fn close(open: &mut Vec<Tag>) {
        if open.len() > 1
            && let (Some(tag), Some(parent)) = (open.pop(), open.last_mut())
        {
            parent.children.push(Node::Tag(tag));
        }
    }
    // The sink never fails.
    let _ = parse(html, &mut |event| {
        match event {
            Event::Open(name, attributes) => open.push(Tag::new(name.to_lowercase(), attributes.clone())),
            Event::Text(text) => {
                if let Some(tag) = open.last_mut() {
                    tag.children.push(Node::Text(text.to_owned()));
                }
            }
            Event::Close(_) => close(&mut open),
        }
        Ok(())
    });
    while open.len() > 1 {
        close(&mut open);
    }
    open.remove(0)
}

/// All text in `tag`; with `labels` only what names a control: no scripts, no
/// controls, pictures by their text.
fn text_in(tag: &Tag, labels: bool) -> String {
    let mut text = String::new();
    for child in &tag.children {
        match child {
            Node::Text(words) => text.push_str(words),
            Node::Tag(tag) => match &*tag.name {
                name if labels && (SKIPPED.contains(&name) || CONTROLS.contains(&name)) => {}
                "img" if labels => text.push_str(tag.get("alt")),
                "br" => text.push('\n'),
                name if BLOCKS.contains(&name) => {
                    text.push(' ');
                    text.push_str(&text_in(tag, labels));
                    text.push(' ');
                }
                _ => text.push_str(&text_in(tag, labels)),
            },
        }
    }
    text
}

fn label_of(tag: &Tag) -> String {
    one_line(&text_in(tag, true))
}

fn fenced(tag: &Tag) -> String {
    let text = text_in(tag, false);
    let text = trim_end(text.strip_prefix('\n').unwrap_or(&text));
    let classes: Vec<&str> = [tag].into_iter().chain(tag.all(&["code"])).map(|tag| tag.get("class")).collect();
    let mermaid = re!(r"(?:^|\s)(?:language-)?mermaid(?:\s|$)", "i").test(&classes.join(" "));
    let longest = re!(r"`+", "g").find_iter(text).map(|run| run.at(0).len() + 1).max().unwrap_or_default();
    let fence = "`".repeat(longest.max(3));
    format!("{fence}{}\n{text}\n{fence}", if mermaid { "mermaid" } else { "" })
}

enum Block {
    Section(String),
    Text(String),
    Other(String),
    /// `end`: the text blocks before this index stand between the field's own options.
    Field {
        field: OmpParsedFormField,
        end: usize,
    },
}

struct Group {
    /// Its field among the blocks.
    at: usize,
    options: usize,
    own_other: bool,
}

/// Reads a form the way omp itself does (its `tools/html-form`): the same
/// fields, the same questions.
#[derive(Default)]
struct FormReader<'a> {
    blocks: Vec<Block>,
    line: String,
    in_fieldset: bool,
    in_card: bool,
    labels: HashMap<&'a str, &'a Tag>,
    groups: IndexMap<(bool, String), Group>,
}

impl<'a> FormReader<'a> {
    fn new(root: &'a Tag) -> Self {
        let ids: HashSet<&str> = root.all(CONTROLS).into_iter().map(|control| control.get("id")).collect();
        let mut labels = HashMap::new();
        for label in root.all(&["label"]) {
            let id = label.get("for");
            if !id.is_empty() && ids.contains(id) {
                labels.entry(id).or_insert(label);
            }
        }
        Self { labels, ..Self::default() }
    }

    fn read(mut self, root: &'a Tag) -> Vec<OmpParsedFormField> {
        self.walk_all(root);
        self.flush();
        for group in self.groups.values().filter(|group| group.options > 1) {
            if let Some(Block::Field { field, .. }) = self.blocks.get_mut(group.at) {
                field.list = field.kind == OmpFieldKind::Checkbox;
                field.other = !group.own_other;
            }
        }
        let mut fields = self.ask();
        fields.retain(|field| field.kind.is_free_text() || !field.options.is_empty());
        fields
    }

    /// Gives every field its question and the text that belongs to it.
    fn ask(self) -> Vec<OmpParsedFormField> {
        let mut fields: Vec<(OmpParsedFormField, Vec<String>)> = Vec::new();
        // `title` is the legend that no field above it has taken for its question.
        let (mut section, mut title, mut before, mut end) = (String::new(), String::new(), String::new(), 0);
        let mut pending: Vec<String> = Vec::new();
        for (index, block) in self.blocks.into_iter().enumerate() {
            let text = match block {
                Block::Field { mut field, end: own_end } => {
                    // A lone checkbox asks for itself: several of them below one title would all read alike.
                    let lone = if let [option] = &*field.options { &*option.label } else { "" };
                    let name = one_line(&re!(r"[_-]+", "g").replace_all(&field.name, " "));
                    field.label = first([&field.label, if lone.is_empty() { &title } else { "" }, &one_line(&before), lone, &section, &name, &field.name]);
                    let own = std::mem::take(&mut pending).into_iter().filter(|text| one_line(text) != field.label).collect();
                    fields.push((field, own));
                    title.clear();
                    before.clear();
                    end = own_end;
                    continue;
                }
                Block::Section(legend) => {
                    section.clone_from(&legend);
                    title.clone_from(&legend);
                    before.clear();
                    legend
                }
                Block::Text(text) => {
                    before.clone_from(&text);
                    text.replace('\n', "  \n")
                }
                Block::Other(text) => {
                    before.clear();
                    text
                }
            };
            match fields.last_mut().filter(|_| index < end) {
                _ if text.is_empty() => {}
                Some((_, own)) => own.push(text),
                None => pending.push(text),
            }
        }
        if let Some((_, own)) = fields.last_mut() {
            own.append(&mut pending);
        }
        let with_context = |(mut field, own): (OmpParsedFormField, Vec<String>)| {
            field.context = some(&own.join("\n\n"));
            field
        };
        fields.into_iter().map(with_context).collect()
    }

    fn flush(&mut self) {
        let line = std::mem::take(&mut self.line);
        let text = re!(r" *\n *", "g").replace_all(&line, "\n");
        let text = re!(r" +", "g").replace_all(&text, " ");
        if let Some(text) = some(trim(&text)) {
            self.blocks.push(Block::Text(text));
        }
    }

    fn add(&mut self, kind: fn(String) -> Block, text: String) {
        self.flush();
        if !text.is_empty() {
            self.blocks.push(kind(text));
        }
    }

    fn section(&mut self, title: String) {
        self.flush();
        self.blocks.push(Block::Section(title));
    }

    fn walk_all(&mut self, tag: &'a Tag) {
        for child in &tag.children {
            self.walk(child);
        }
    }

    fn walk(&mut self, node: &'a Node) {
        let tag = match node {
            Node::Text(text) => return self.line.push_str(&re!(r"\s+", "g").replace_all(text, " ")),
            Node::Tag(tag) => tag,
        };
        match &*tag.name {
            name if SKIPPED.contains(&name) => {}
            "br" => self.line.push('\n'),
            "img" => self.add(Block::Text, one_line(tag.get("alt"))),
            "pre" => self.add(Block::Other, fenced(tag)),
            "input" | "select" | "textarea" => self.control(tag, ""),
            "label" => self.label(tag),
            "fieldset" => self.fieldset(tag),
            "ul" | "ol" => self.list(tag),
            "table" => self.table(tag),
            "booldeck" if self.in_card => {}
            "booldeck" => self.deck(tag),
            "card" if self.in_card => {}
            name if BLOCKS.contains(&name) => {
                self.flush();
                self.walk_all(tag);
                self.flush();
            }
            _ => self.walk_all(tag),
        }
    }

    fn label(&mut self, label: &'a Tag) {
        let controls = label.all(CONTROLS);
        if !controls.is_empty() {
            let text = label_of(label);
            for control in controls {
                self.control(control, &text);
            }
        } else if !self.labels.get(label.get("for")).is_some_and(|named| ptr::eq(*named, label)) {
            self.walk_all(label);
        }
    }

    fn fieldset(&mut self, fieldset: &'a Tag) {
        let legend = fieldset.tags().find(|tag| tag.name == "legend");
        let outer = !self.in_fieldset && !self.in_card;
        let title = legend.map(label_of).unwrap_or_default();
        if outer {
            self.section(title);
            self.in_fieldset = true;
        } else {
            self.add(Block::Text, title);
        }
        for child in &fieldset.children {
            if !matches!((child, legend), (Node::Tag(tag), Some(legend)) if ptr::eq(tag, legend)) {
                self.walk(child);
            }
        }
        self.flush();
        if outer {
            self.in_fieldset = false;
            self.section(String::new());
        }
    }

    fn list(&mut self, list: &'a Tag) {
        self.flush();
        if !list.all(CONTROLS).is_empty() {
            return self.walk_all(list);
        }
        let items = list.tags().filter(|tag| tag.name == "li").map(label_of).filter(|item| !item.is_empty()).enumerate();
        let lines: Vec<String> = items.map(|(index, item)| if list.name == "ol" { format!("{}. {item}", index + 1) } else { format!("- {item}") }).collect();
        self.add(Block::Other, lines.join("\n"));
    }

    fn table(&mut self, table: &'a Tag) {
        self.flush();
        let cells = |row: &'a Tag| row.tags().filter(|cell| cell.name == "td" || cell.name == "th").collect::<Vec<_>>();
        let rows: Vec<(Vec<&Tag>, Vec<String>)> =
            table.all(&["tr"]).into_iter().map(cells).map(|row| (row.clone(), row.into_iter().map(label_of).collect())).collect();
        let is_header = |cells: &[&Tag]| !cells.is_empty() && cells.iter().all(|cell| cell.name == "th" && cell.all(CONTROLS).is_empty());
        if table.all(CONTROLS).is_empty() {
            let mut filled = rows.iter().filter(|(cells, _)| !cells.is_empty());
            let Some((header, _)) = filled.clone().next() else { return };
            let mut lines: Vec<String> = Vec::new();
            if !is_header(header) {
                lines.push(format!("|{}", "  |".repeat(header.len())));
            }
            let line =
                |(_, texts): &(Vec<&Tag>, Vec<String>)| format!("| {} |", texts.iter().map(|text| text.replace('|', "\\|")).collect::<Vec<_>>().join(" | "));
            lines.extend(filled.by_ref().map(line));
            lines.insert(1, format!("|{}", " --- |".repeat(header.len())));
            return self.add(Block::Other, lines.join("\n"));
        }
        // The text of a row names its only control; several controls in a row are named by their columns.
        let mut header: &[String] = &[];
        for (cells, texts) in &rows {
            if is_header(cells) {
                header = texts;
                continue;
            }
            let plain = cells.iter().zip(texts).filter(|(cell, text)| cell.all(CONTROLS).is_empty() && !text.is_empty()).map(|(_, text)| &**text);
            let row = plain.collect::<Vec<_>>().join(" · ");
            let controls: Vec<(usize, &'a Tag)> =
                cells.iter().enumerate().flat_map(|(column, cell)| cell.all(CONTROLS).into_iter().map(move |control| (column, control))).collect();
            let single = controls.len() == 1;
            if !single {
                self.add(Block::Text, row.clone());
            }
            for (column, control) in controls {
                let named = first([&texts[column], &self.detached_label(control)]);
                let text = match &*row {
                    "" => named,
                    row if single && named.is_empty() => row.to_owned(),
                    row if single && named != row => format!("{named} · {row}"),
                    _ => named,
                };
                let label = first([&text, header.get(column).map_or("", String::as_str)]);
                self.control(control, &label);
            }
        }
    }

    fn deck(&mut self, deck: &'a Tag) {
        self.flush();
        let side = |card: &Tag, name: &str, word: &str| first([&one_line(card.get(name)), &one_line(deck.get(name)), word]);
        self.in_card = true;
        for card in deck.all(&["card"]).into_iter().filter(|card| !card.get("name").is_empty()) {
            let start = self.blocks.len();
            self.walk_all(card);
            self.flush();
            let title = (start..self.blocks.len()).find(|index| matches!(self.blocks[*index], Block::Text(_))).map(|index| self.blocks.remove(index));
            let question = if let Some(Block::Text(text)) = title { one_line(&text) } else { String::new() };
            let option = |value: &str, label| OmpParsedFormOption { value: value.to_owned(), label, ..OmpParsedFormOption::default() };
            let field = OmpParsedFormField {
                name: card.get("name").to_owned(),
                kind: OmpFieldKind::Card,
                label: first([&question, card.get("name")]),
                options: vec![option("true", side(card, "yes", "Yes")), option("false", side(card, "no", "No"))],
                ..OmpParsedFormField::default()
            };
            self.blocks.push(Block::Field { field, end: 0 });
        }
        self.in_card = false;
    }

    fn detached_label(&self, control: &Tag) -> String {
        match self.labels.get(control.get("id")) {
            Some(label) => label_of(label),
            None => one_line(control.attributes.get("aria-label").or_else(|| control.attributes.get("title")).map_or("", String::as_str)),
        }
    }

    fn control(&mut self, control: &'a Tag, wrapping: &str) {
        self.flush();
        let name = control.get("name");
        let kind = if control.name == "input" { first([&control.get("type").to_lowercase(), "text"]) } else { control.name.clone() };
        if self.in_card || name.is_empty() || SILENT.contains(&&*kind) {
            return;
        }
        let label = first([wrapping, &self.detached_label(control)]);
        let required = control.has("required");
        if kind == "radio" || kind == "checkbox" {
            return self.choice(control, kind == "checkbox", &first([&label, control.get("value"), name]), required);
        }
        let mut field = OmpParsedFormField { name: name.to_owned(), label, required, ..OmpParsedFormField::default() };
        if kind == "select" {
            let options = control.all(&["option"]);
            let multiple = control.has("multiple");
            field.kind = if multiple { OmpFieldKind::Checkbox } else { OmpFieldKind::Select };
            let read = |option: &&Tag| {
                let text = one_line(&text_in(option, false));
                OmpParsedFormOption {
                    value: option.attributes.get("value").unwrap_or(&text).clone(),
                    label: first([&text, option.get("value"), "—"]),
                    description: None,
                    checked: option.has("selected"),
                }
            };
            field.options = options.iter().filter(|option| !option.has("disabled")).map(read).collect();
            // A list for one choice always shows one: its first, unless another is marked.
            if !multiple
                && !options.iter().any(|option| option.has("selected"))
                && let Some(option) = field.options.first_mut()
            {
                option.checked = true;
            }
            field.list = multiple && options.len() > 1;
        } else {
            field.kind = match &*kind {
                "textarea" => OmpFieldKind::Textarea,
                "number" | "range" => OmpFieldKind::Number,
                _ => OmpFieldKind::Text,
            };
            field.placeholder = some(control.get("placeholder"));
            field.prefill = if kind == "textarea" { some(&re!(r"^\r?\n", "").replace(&text_in(control, false), "")) } else { some(control.get("value")) };
        }
        self.blocks.push(Block::Field { field, end: 0 });
    }

    /// One option of a group of radio buttons or checkboxes.
    fn choice(&mut self, control: &Tag, many: bool, label: &str, required: bool) {
        let name = control.get("name");
        let group = self.groups.entry((many, name.to_owned())).or_insert_with(|| {
            let kind = if many { OmpFieldKind::Checkbox } else { OmpFieldKind::Radio };
            let field = OmpParsedFormField { name: name.to_owned(), kind, ..OmpParsedFormField::default() };
            self.blocks.push(Block::Field { field, end: 0 });
            Group { at: self.blocks.len() - 1, options: 0, own_other: false }
        });
        group.options += 1;
        group.own_other |= re!(r"^\s*other\b", "i").test(label);
        let count = self.blocks.len();
        // Text between two options belongs to their field, unless another field stands there too.
        let only_text = self.blocks[group.at + 1..].iter().all(|block| matches!(block, Block::Text(_) | Block::Other(_)));
        let Some(Block::Field { field, end }) = self.blocks.get_mut(group.at) else { return };
        if only_text {
            *end = count;
        }
        field.required |= required;
        if !control.has("disabled") {
            let value = control.attributes.get("value").cloned().unwrap_or_else(|| "on".to_owned());
            field.options.push(OmpParsedFormOption { value, label: label.to_owned(), description: None, checked: control.has("checked") });
        }
    }
}

/// Parse an omp `extension_ui_request` with `method: "form"` (sent by omp's built-in
/// `ask` tool or `ui.formDialog`) into structured form fields that TaroBird can
/// render with `AskUserQuestion` and map back to `{ data: Record<string, string | number | boolean | string[]> }`.
pub fn parse_omp_form_request(request: &Value) -> Vec<OmpParsedFormField> {
    let fields: Vec<_> = request.arr_prop("fields").into_iter().flatten().filter_map(structured_field).collect();
    if !fields.is_empty() {
        return fields;
    }
    let Some(html) = request.str_prop("html").filter(|html| !trim(html).is_empty()) else { return Vec::new() };
    let page = read_tags(html);
    let root = page.all(&["form"]).first().copied().unwrap_or(&page);
    FormReader::new(root).read(root)
}

fn structured_field(raw: &Value) -> Option<OmpParsedFormField> {
    let name = trim(raw.str_prop("name")?);
    if name.is_empty() {
        return None;
    }
    let present = |key: &str| raw.str_prop(key).filter(|text| !text.is_empty());
    let options: Vec<OmpParsedFormOption> = raw.arr_prop("options").into_iter().flatten().filter_map(structured_option).collect();
    let kind = match present("type").unwrap_or("text").to_lowercase().as_str() {
        "checkbox" | "multi" | "multiselect" => OmpFieldKind::Checkbox,
        "radio" => OmpFieldKind::Radio,
        "select" => OmpFieldKind::Select,
        "textarea" | "multiline" => OmpFieldKind::Textarea,
        "number" => OmpFieldKind::Number,
        _ if !options.is_empty() => OmpFieldKind::Radio,
        _ => OmpFieldKind::Text,
    };
    Some(OmpParsedFormField {
        name: name.to_owned(),
        kind,
        label: present("label").map(trim).filter(|label| !label.is_empty()).unwrap_or(name).to_owned(),
        context: None,
        placeholder: present("placeholder").map(str::to_owned),
        prefill: present("value").map(str::to_owned),
        options,
        required: raw.bool_prop("required") != Some(false),
        list: kind == OmpFieldKind::Checkbox,
        other: matches!(kind, OmpFieldKind::Checkbox | OmpFieldKind::Radio | OmpFieldKind::Select),
    })
}

fn structured_option(option: &Value) -> Option<OmpParsedFormOption> {
    if let Some(text) = option.as_str() {
        return Some(OmpParsedFormOption { value: text.to_owned(), label: text.to_owned(), ..OmpParsedFormOption::default() });
    }
    let label = option.str_prop("label")?;
    Some(OmpParsedFormOption {
        value: option.str_prop("value").unwrap_or(label).to_owned(),
        label: label.to_owned(),
        description: option.str_prop("description").and_then(some),
        checked: false,
    })
}

/// The answer of one field as omp takes it; `None` leaves the field out. One
/// value omp does not expect makes it drop the whole form. `raw` is the answer
/// in words, from a surface without selections.
pub fn omp_field_answer(field: &OmpParsedFormField, selection: Option<&PiQuestionSelection>, raw: &str) -> Option<Value> {
    let text = trim(raw);
    let value_at = |index: &usize| field.options.get(*index).map(|option| option.value.clone());
    let value_of = |words: &str| {
        let option = field.options.iter().find(|option| option.label == words || option.value == words);
        option.map(|option| option.value.clone()).or_else(|| field.other.then(|| words.to_owned()))
    };
    let typed = selection.and_then(|selection| selection.text.as_deref());
    let own = typed.map(trim).filter(|own| field.other && !own.is_empty()).map(str::to_owned);
    match field.kind {
        OmpFieldKind::Checkbox => {
            let picked: Vec<String> = match selection {
                Some(selection) => selection.options.iter().filter_map(value_at).chain(own).collect(),
                None => text.split(',').map(trim).filter(|part| !part.is_empty()).filter_map(value_of).collect(),
            };
            let mut values: Vec<String> = Vec::new();
            for value in picked {
                if !values.contains(&value) {
                    values.push(value);
                }
            }
            if field.list { Some(values.into()) } else { values.into_iter().next().map(Value::from) }
        }
        OmpFieldKind::Radio | OmpFieldKind::Select | OmpFieldKind::Card => {
            let picked = selection.and_then(|selection| selection.options.first()).and_then(value_at).or(own);
            let value = picked.or_else(|| (!text.is_empty()).then(|| value_of(text)).flatten())?;
            Some(if field.kind == OmpFieldKind::Card { (value == "true").into() } else { value.into() })
        }
        OmpFieldKind::Number => {
            let typed = trim(typed.unwrap_or(raw));
            let number = Some(number::from_text(typed)).filter(|number| number.is_finite());
            (!typed.is_empty()).then(|| number.map_or_else(|| typed.into(), Value::from))
        }
        OmpFieldKind::Text | OmpFieldKind::Textarea => Some(typed.unwrap_or(raw).into()),
    }
}
