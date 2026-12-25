//! `src/gateway/card-translator.ts`: the core's cards as App blocks.
use tb_js::json::{ValueExt, number_text};
use tb_js::{Map, Res, Value, bail, obj};
use tb_protocol::index::{block_schema, json_schema};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranslationWarning {
    pub path: String,
    /// `unknown_element` or `unknown_property`.
    pub kind: &'static str,
    pub name: String,
}

const MAX_ELEMENTS: usize = 20_000;
const MAX_DEPTH: usize = 64;

const LAYOUT_FIELDS: [(&str, &str); 18] = [
    ("padding", "padding"),
    ("margin", "margin"),
    ("vertical_spacing", "verticalSpacing"),
    ("horizontal_spacing", "horizontalSpacing"),
    ("background_style", "background"),
    ("text_size", "textSize"),
    ("text_color", "textColor"),
    ("text_align", "textAlign"),
    ("width", "width"),
    ("weight", "weight"),
    ("vertical_align", "verticalAlign"),
    ("horizontal_align", "horizontalAlign"),
    ("flex_mode", "flexMode"),
    ("column_spacing", "columnSpacing"),
    ("border", "border"),
    ("corner_radius", "borderRadius"),
    ("direction", "direction"),
    ("height", "height"),
];

const ELEMENT_FIELDS: [&str; 20] = [
    "tag",
    "element_id",
    "content",
    "text",
    "elements",
    "columns",
    "actions",
    "value",
    "name",
    "options",
    "type",
    "disabled",
    "required",
    "confirm",
    "expanded",
    "img_key",
    "url",
    "multi_url",
    "min_selected_count",
    "max_selected_count",
];

fn element_type(tag: &str) -> Option<&'static str> {
    Some(match tag {
        "markdown" | "plain_text" | "div" | "note" => "markdown",
        "button" => "button",
        "action" => "buttonGroup",
        "select_static" | "multi_select_static" => "select",
        "input" => "input",
        "form" => "form",
        "collapsible_panel" => "collapsible",
        "hr" => "divider",
        "column_set" => "columns",
        "column" => "column",
        "standard_icon" => "icon",
        "img" => "image",
        _ => return None,
    })
}

/// A present value that is not null, for `a ?? b`.
fn given<'a>(source: &'a Value, key: &str) -> Option<&'a Value> {
    source.get(key).filter(|value| !value.is_null())
}

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.as_f64().map(number_text).unwrap_or_default(),
        Some(value) => value.str_prop("content").unwrap_or_default().to_owned(),
        None => String::new(),
    }
}

fn array(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn non_empty(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

struct Translator<'a> {
    count: usize,
    warn: &'a mut dyn FnMut(TranslationWarning),
}

/// Layout properties under their App names, and everything not understood.
#[derive(Default)]
struct Properties {
    layout: Map<String, Value>,
    extra: Map<String, Value>,
}

impl Translator<'_> {
    fn properties(&mut self, source: &Value, used: &[&str], at: &str) -> Properties {
        let mut found = Properties::default();
        for (name, value) in source.as_object().into_iter().flatten() {
            if let Some((_, field)) = LAYOUT_FIELDS.iter().find(|(key, _)| key == name) {
                found.layout.insert((*field).to_owned(), value.clone());
            } else if !used.contains(&name.as_str()) {
                found.extra.insert(name.clone(), value.clone());
                (self.warn)(TranslationWarning { path: at.to_owned(), kind: "unknown_property", name: name.clone() });
            }
        }
        found
    }

    fn element(&mut self, source: &Value, at: &str, depth: usize) -> Res<Value> {
        self.count += 1;
        if self.count > MAX_ELEMENTS || depth > MAX_DEPTH {
            bail!("card_complexity_limit");
        }
        let tag = text(source.get("tag"));
        let Some(kind) = element_type(&tag) else {
            (self.warn)(TranslationWarning { path: at.to_owned(), kind: "unknown_element", name: tag.clone() });
            let shown = non_empty(text(source.get("content"))).or_else(|| non_empty(text(source.get("text"))));
            let shown = shown.unwrap_or_else(|| format!("[Unsupported element: {}]", if tag.is_empty() { "unknown" } else { &tag }));
            let extra = if source.is_object() {
                source.clone()
            } else {
                obj! {}
            };
            return Ok(obj! { "type": "markdown", "text": shown, "extra": extra });
        };
        let null = Value::Null;
        let header = source.get("header").unwrap_or(&null);
        let behaviors = array(source.get("behaviors"));
        let behavior = |name: &str| behaviors.iter().find(|behavior| behavior.str_prop("type") == Some(name));
        let children = array(given(source, "elements").or_else(|| given(source, "columns")).or_else(|| source.get("actions")));
        let mut result = Map::new();
        let mut set = |key: &str, value: Value| {
            result.insert(key.to_owned(), value);
        };
        set("type", kind.into());
        let found = self.properties(source, &ELEMENT_FIELDS, at);
        if !found.layout.is_empty() {
            set("layout", found.layout.into());
        }
        if !found.extra.is_empty() {
            set("extra", found.extra.into());
        }
        if source["element_id"].truthy() {
            set("id", text(source.get("element_id")).into());
        }
        if source["name"].truthy() {
            set("name", text(source.get("name")).into());
        }
        let body = match kind {
            "collapsible" => text(header.get("title")),
            "image" => text(source.get("alt")),
            "icon" => text(source.get("token")),
            _ => text(given(source, "content").or_else(|| source.get("text"))),
        };
        if tag == "note" {
            let lines: Vec<_> = array(source.get("elements")).iter().map(|line| text(Some(line))).collect();
            set("text", lines.join("\n").into());
        } else if !body.is_empty() {
            set("text", body.into());
        }
        if !children.is_empty() {
            let children = children.iter().enumerate().map(|(index, child)| self.element(child, &format!("{at}.{index}"), depth + 1));
            set("children", children.collect::<Res<Vec<_>>>()?.into());
        }
        if matches!(kind, "button" | "select" | "input" | "form") {
            let action = non_empty(text(source.get("element_id"))).or_else(|| non_empty(text(source.get("name"))));
            set("actionId", action.unwrap_or_else(|| format!("action:{at}")).into());
            // Card 2.0 puts the callback payload in behaviors, while legacy cards
            // use value. Behaviors stay in extra too, so no source data is lost.
            let callback = behavior("callback").and_then(|callback| given(callback, "value"));
            if let Some(value) = callback.or_else(|| source.get("value")) {
                set("value", value.clone());
            }
            for flag in ["disabled", "required"] {
                if let Some(value) = source.get(flag) {
                    set(flag, (*value == true).into());
                }
            }
        }
        if kind == "button" {
            set("style", source.str_prop("type").filter(|style| matches!(*style, "primary" | "danger")).unwrap_or("default").into());
            if source["confirm"].truthy() {
                let confirm = &source["confirm"];
                set("confirm", obj! { "title": text(confirm.get("title")), "text": text(confirm.get("text")) });
            }
            let opened = behavior("open_url").and_then(|open| given(open, "default_url").or_else(|| given(open, "url")));
            let url = text(opened.or_else(|| given(source, "url")).or_else(|| source.get("multi_url").and_then(|urls| urls.get("url"))));
            if !url.is_empty() {
                set("url", url.into());
            }
        }
        if kind == "select" {
            set("multiple", (tag == "multi_select_static").into());
            let options = array(source.get("options")).iter().map(|option| obj! { "label": text(option.get("text")), "value": text(option.get("value")) });
            set("options", options.collect());
            for (key, limit) in [("min_selected_count", "min"), ("max_selected_count", "max")] {
                if let Some(count @ Value::Number(_)) = source.get(key) {
                    set(limit, count.clone());
                }
            }
        }
        if kind == "collapsible" {
            set("open", (source["expanded"] == true).into());
        }
        if kind == "image" && source["img_key"].truthy() {
            set("attachmentId", text(source.get("img_key")).into());
        }
        Ok(result.into())
    }
}

/// Pure, bounded translation. Raw unknown properties stay JSON, never HTML.
pub fn translate_card(input: &Value, mut warn: impl FnMut(TranslationWarning)) -> Res<Value> {
    let source = json_schema().parse(input)?;
    let mut translator = Translator { count: 0, warn: &mut warn };
    let null = Value::Null;
    let (header, body) = (source.get("header").unwrap_or(&null), source.get("body").unwrap_or(&null));
    let elements = array(given(body, "elements").or_else(|| source.get("elements")))
        .iter()
        .enumerate()
        .map(|(index, value)| translator.element(value, &index.to_string(), 0))
        .collect::<Res<Vec<_>>>()?;
    let mut meta = translator.properties(&source, &["header", "body", "elements"], "card");
    // Header, body, and config attributes not yet rendered are still preserved.
    if header.as_object().is_some_and(|header| !header.is_empty()) {
        meta.extra.insert("header".into(), header.clone());
    }
    if let Some(body) = body.as_object().filter(|body| !body.is_empty()) {
        let rest: Map<_, _> = body.iter().filter(|(key, _)| *key != "elements").map(|(key, value)| (key.clone(), value.clone())).collect();
        meta.extra.insert("body".into(), rest.into());
    }
    let title = non_empty(text(header.get("title")));
    let summary = given(&source, "summary").or_else(|| source.get("config").and_then(|config| config.get("summary")));
    for (name, value) in translator.properties(body, &["elements"], "body").layout {
        meta.layout.insert(name, value);
    }
    block_schema().parse(&obj! {
        "type": "card", "elements": elements, "title" ?: title, "summary" ?: non_empty(text(summary)),
        "template" ?: non_empty(text(header.get("template"))), "layout": meta.layout, "extra": meta.extra
    })
}
