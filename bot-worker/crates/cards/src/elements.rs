//! Building blocks of cards. The JSON of a card (`body`), key order included,
//! is what `tb-gateway`'s `card_translator` reads.
use tb_js::Value;

/// An object literal whose values are moved in, so that long texts are not
/// copied at every level as `obj!` would. `"key" ?: option` leaves the key out
/// for `None`.
macro_rules! node {
    (@item $map:ident) => {};
    (@item $map:ident $key:literal ?: $value:expr, $($rest:tt)*) => {
        if let Some(value) = $value { $map.insert(($key).to_owned(), tb_js::Value::from(value)); }
        $crate::elements::node!(@item $map $($rest)*);
    };
    (@item $map:ident $key:literal ?: $value:expr) => { $crate::elements::node!(@item $map $key ?: $value,); };
    (@item $map:ident $key:literal : $value:expr, $($rest:tt)*) => {
        $map.insert(($key).to_owned(), tb_js::Value::from($value));
        $crate::elements::node!(@item $map $($rest)*);
    };
    (@item $map:ident $key:literal : $value:expr) => { $crate::elements::node!(@item $map $key : $value,); };
    ($($body:tt)*) => {{
        #[allow(unused_mut, reason = "an empty literal changes nothing")]
        let mut map = tb_js::Map::new();
        $crate::elements::node!(@item map $($body)*);
        tb_js::Value::Object(map)
    }};
}
pub(crate) use node;

pub(crate) fn markdown(content: impl Into<String>) -> Value {
    node! { "tag": "markdown", "content": content.into() }
}

pub(crate) fn markdown_with_id(content: impl Into<String>, id: Option<String>) -> Value {
    node! { "tag": "markdown", "content": content.into(), "element_id" ?: id.filter(|id| !id.is_empty()) }
}

pub(crate) fn note(content: impl Into<String>) -> Value {
    node! { "tag": "markdown", "content": content.into(), "text_size": "notation" }
}

pub(crate) fn plain_text(content: impl Into<String>) -> Value {
    node! { "tag": "plain_text", "content": content.into() }
}

/// `behaviors: [callbackBehavior(value)]`
pub(crate) fn callback(value: Value) -> Value {
    vec![node! { "type": "callback", "value": value }].into()
}

pub(crate) fn hr() -> Value {
    node! { "tag": "hr" }
}

/// `{ ...element, [key]: value }`
pub(crate) fn with(mut element: Value, key: &str, value: impl Into<Value>) -> Value {
    if let Value::Object(map) = &mut element {
        map.insert(key.to_owned(), value.into());
    }
    element
}

/// The usual vertical card body.
pub(crate) fn vertical_body(padding: &str, elements: Vec<Value>) -> Value {
    node! { "direction": "vertical", "padding": padding, "elements": elements }
}

pub(crate) const PADDING: &str = "12px 12px 12px 12px";

pub(crate) struct Panel<'a> {
    pub title: String,
    pub expanded: bool,
    pub color: &'a str,
    pub body: String,
}

pub(crate) fn collapsible_panel(panel: Panel) -> Value {
    let title = if panel.title.contains("**") { panel.title } else { format!("**{}**", panel.title) };
    let body = if panel.body.is_empty() { "_无内容_".to_owned() } else { panel.body };
    node! {
        "tag": "collapsible_panel",
        "expanded": panel.expanded,
        "header": node! {
            "title": markdown(title),
            "vertical_align": "center",
            "icon": node! { "tag": "standard_icon", "token": "down-small-ccm_outlined", "size": "16px 16px" },
            "icon_position": "follow_text",
            "icon_expanded_angle": -180,
        },
        "border": node! { "color": panel.color, "corner_radius": "5px" },
        "vertical_spacing": "8px",
        "padding": "8px 8px 8px 8px",
        "elements": vec![note(body)],
    }
}
