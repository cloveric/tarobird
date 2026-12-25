//! `src/codex/omp-form.ts`: the fields of a form that omp asks to show.
use indexmap::IndexMap;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use tb_js::html::{Event, parse};
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{Value, re};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OmpParsedFormOption {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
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
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OmpParsedFormField {
    pub name: String,
    pub kind: OmpFieldKind,
    pub label: String,
    pub header: Option<String>,
    pub placeholder: Option<String>,
    pub prefill: Option<String>,
    pub options: Vec<OmpParsedFormOption>,
    pub required: bool,
}

fn clean_text(raw: &str) -> String {
    trim(&re!(r"\s+", "g").replace_all(raw, " ")).to_owned()
}

fn some(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

/// Parse an omp `extension_ui_request` with `method: "form"` (sent by omp's built-in
/// `ask` tool or `ui.formDialog`) into structured form fields that TaroBird can
/// render with `AskUserQuestion` and map back to `{ data: Record<string, string | number | string[]> }`.
pub fn parse_omp_form_request(request: &Value) -> Vec<OmpParsedFormField> {
    let fields: Vec<_> = request.arr_prop("fields").into_iter().flatten().filter_map(structured_field).collect();
    if !fields.is_empty() {
        return fields;
    }
    let Some(html) = request.str_prop("html").filter(|html| !trim(html).is_empty()) else { return Vec::new() };
    let mut form = Form::default();
    // The sink never fails.
    let _ = parse(html, &mut |event| {
        match event {
            Event::Open(tag, attributes) => form.open(tag, attributes),
            Event::Text(text) => form.text(text),
            Event::Close(tag) => form.close(tag),
        }
        Ok(())
    });
    // Filter out broken radio/checkbox/select fields with zero options.
    let mut fields = form.fields.into_iter().map(|(_, field)| field.take()).collect::<Vec<_>>();
    fields.retain(|field| matches!(field.kind, OmpFieldKind::Text | OmpFieldKind::Textarea | OmpFieldKind::Number) || !field.options.is_empty());
    fields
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
        header: None,
        placeholder: present("placeholder").map(str::to_owned),
        prefill: present("value").map(str::to_owned),
        options,
        required: raw.bool_prop("required") != Some(false),
    })
}

fn structured_option(option: &Value) -> Option<OmpParsedFormOption> {
    if let Some(text) = option.as_str() {
        return Some(OmpParsedFormOption { value: text.to_owned(), label: text.to_owned(), description: None });
    }
    let label = option.str_prop("label")?;
    Some(OmpParsedFormOption {
        value: option.str_prop("value").unwrap_or(label).to_owned(),
        label: label.to_owned(),
        description: option.str_prop("description").and_then(some),
    })
}

type Field = Rc<RefCell<OmpParsedFormField>>;
type Attributes = IndexMap<String, String>;

/// A field, or one of its options, that a label can still name.
#[derive(Clone)]
struct Target {
    field: Field,
    option: Option<usize>,
}

impl Target {
    fn rename(&self, label: &str) {
        let field = &mut *self.field.borrow_mut();
        match self.option {
            Some(index) => {
                if let Some(option) = field.options.get_mut(index) {
                    option.label = label.to_owned();
                }
            }
            None if field.label == field.name => field.label = label.to_owned(),
            None => {}
        }
    }

    /// An option takes any label, a field only while it has none.
    fn is_unnamed(&self) -> bool {
        self.option.is_some() || {
            let field = self.field.borrow();
            field.label == field.name
        }
    }
}

#[derive(Default)]
struct Form {
    fields: IndexMap<String, Field>,
    label_for_id: HashMap<String, String>,
    id_to_field: HashMap<String, Target>,
    current_legend: String,
    in_legend: bool,
    legend: String,
    in_label: bool,
    label_for: Option<String>,
    label: String,
    label_target: Option<Target>,
    select: Option<Field>,
    option: Option<OmpParsedFormOption>,
    option_text: String,
    textarea: Option<Field>,
    textarea_text: String,
}

/// `attrs.name?.trim() || attrs.id?.trim()`
fn field_name(attributes: &Attributes) -> Option<String> {
    ["name", "id"].into_iter().find_map(|key| attributes.get(key).and_then(|value| some(trim(value))))
}

impl Form {
    fn ensure(&mut self, field: OmpParsedFormField) -> Field {
        self.fields.entry(field.name.clone()).or_insert_with(|| Rc::new(RefCell::new(field))).clone()
    }

    fn remember(&mut self, id: Option<String>, target: Target) {
        if let Some(id) = id {
            self.id_to_field.insert(id, target.clone());
        }
        if self.in_label {
            self.label_target = Some(target);
        }
    }

    fn open(&mut self, tag: &str, attributes: &Attributes) {
        let get = |key: &str| attributes.get(key).filter(|value| !value.is_empty());
        let header = some(&self.current_legend);
        let required = attributes.contains_key("required");
        let id = attributes.get("id").and_then(|id| some(trim(id)));
        let label_from_for = id.as_ref().and_then(|id| self.label_for_id.get(id)).cloned().filter(|label| !label.is_empty());
        match tag.to_lowercase().as_str() {
            "fieldset" => self.current_legend.clear(),
            "legend" => {
                self.in_legend = true;
                self.legend.clear();
            }
            "label" => {
                self.in_label = true;
                self.label_for = attributes.get("for").cloned();
                self.label.clear();
                self.label_target = None;
            }
            "input" => {
                let kind = get("type").map_or_else(|| "text".to_owned(), |kind| kind.to_lowercase());
                if ["submit", "button", "reset", "hidden"].contains(&kind.as_str()) {
                    return;
                }
                let Some(name) = field_name(attributes) else { return };
                if kind == "radio" || kind == "checkbox" {
                    let value = attributes.get("value").cloned().unwrap_or_else(|| "on".to_owned());
                    let field = self.ensure(OmpParsedFormField {
                        kind: if kind == "radio" { OmpFieldKind::Radio } else { OmpFieldKind::Checkbox },
                        label: header.clone().or_else(|| label_from_for.clone()).unwrap_or_else(|| name.clone()),
                        name,
                        header,
                        required,
                        ..OmpParsedFormField::default()
                    });
                    let option = {
                        let options = &mut field.borrow_mut().options;
                        options.push(OmpParsedFormOption { label: label_from_for.unwrap_or_else(|| value.clone()), value, description: None });
                        options.len() - 1
                    };
                    return self.remember(id, Target { field, option: Some(option) });
                }
                let field = self.ensure(OmpParsedFormField {
                    kind: if kind == "number" { OmpFieldKind::Number } else { OmpFieldKind::Text },
                    label: label_from_for.or_else(|| header.clone()).or_else(|| get("placeholder").cloned()).unwrap_or_else(|| name.clone()),
                    name,
                    header,
                    placeholder: get("placeholder").cloned(),
                    prefill: get("value").cloned(),
                    required,
                    ..OmpParsedFormField::default()
                });
                self.remember(id, Target { field, option: None });
            }
            "select" => {
                let Some(name) = field_name(attributes) else { return };
                let field = self.ensure(OmpParsedFormField {
                    kind: if attributes.contains_key("multiple") { OmpFieldKind::Checkbox } else { OmpFieldKind::Select },
                    label: label_from_for.or_else(|| header.clone()).unwrap_or_else(|| name.clone()),
                    name,
                    header,
                    required,
                    ..OmpParsedFormField::default()
                });
                self.select = Some(field.clone());
                self.remember(id, Target { field, option: None });
            }
            "option" if self.select.is_some() => {
                self.option = Some(OmpParsedFormOption { value: attributes.get("value").cloned().unwrap_or_default(), ..OmpParsedFormOption::default() });
                self.option_text.clear();
            }
            "textarea" => {
                let Some(name) = field_name(attributes) else { return };
                let field = self.ensure(OmpParsedFormField {
                    kind: OmpFieldKind::Textarea,
                    label: label_from_for.or_else(|| header.clone()).or_else(|| get("placeholder").cloned()).unwrap_or_else(|| name.clone()),
                    name,
                    header,
                    placeholder: get("placeholder").cloned(),
                    required,
                    ..OmpParsedFormField::default()
                });
                self.textarea = Some(field.clone());
                self.textarea_text.clear();
                self.remember(id, Target { field, option: None });
            }
            _ => {}
        }
    }

    fn text(&mut self, text: &str) {
        if self.in_legend {
            self.legend.push_str(text);
        }
        if self.in_label && self.option.is_none() && self.textarea.is_none() {
            self.label.push_str(text);
        }
        if self.option.is_some() {
            self.option_text.push_str(text);
        }
        if self.textarea.is_some() {
            self.textarea_text.push_str(text);
        }
    }

    fn close(&mut self, tag: &str) {
        match tag.to_lowercase().as_str() {
            "legend" => {
                self.in_legend = false;
                self.current_legend = clean_text(&self.legend);
            }
            "fieldset" => self.current_legend.clear(),
            "option" => {
                let (Some(select), Some(mut option)) = (&self.select, self.option.clone()) else { return };
                let text = clean_text(&self.option_text);
                option.label = if text.is_empty() { option.value.clone() } else { text };
                if option.value.is_empty() {
                    option.value = option.label.clone();
                }
                if !option.label.is_empty() {
                    select.borrow_mut().options.push(option);
                }
                self.option = None;
                self.option_text.clear();
            }
            "select" => self.select = None,
            "textarea" => {
                let Some(field) = self.textarea.take() else { return };
                if let Some(prefill) = some(trim(&self.textarea_text)) {
                    field.borrow_mut().prefill = Some(prefill);
                }
                self.textarea_text.clear();
            }
            "label" => {
                let text = clean_text(&self.label);
                let (label_for, target) = (self.label_for.take().filter(|id| !id.is_empty()), self.label_target.take());
                if !text.is_empty() {
                    if let Some(target) = target.filter(Target::is_unnamed) {
                        target.rename(&text);
                    } else if let Some(id) = label_for {
                        if let Some(target) = self.id_to_field.get(&id) {
                            target.rename(&text);
                        }
                        self.label_for_id.insert(id, text);
                    }
                }
                self.in_label = false;
                self.label.clear();
            }
            _ => {}
        }
    }
}
