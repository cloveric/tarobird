//! `src/client-protocol/widget.ts`
use tb_js::json::ValueExt;
use tb_js::z::Schema;
use tb_js::{Res, Value, json, obj, schema, z};

use crate::as_text;
use crate::report::{report_fallback, report_schema};

pub const MAX_WIDGET_BYTES: usize = 128 * 1024;

schema! {
    fn html_widget_schema() = z::object([
        ("title", z::string().trim().min(1).max(160)),
        ("summary", z::string().trim().min(1).max(4000)),
        (
            "html",
            z::string().trim().min(1).refine_with(&[], "Widget HTML exceeds 128 KiB", |value| as_text(value).len() <= MAX_WIDGET_BYTES),
        ),
    ])
    .strict();
    pub fn widget_input_schema() = z::union([html_widget_schema(), html_widget_schema().omit(&["html"]).extend([("report", report_schema())]).strict()]);
    pub fn widget_schema() = html_widget_schema().extend([("version", z::literal(1))]);
}

/// A v1 card envelope keeps old Apps, search, quotes and CLI history readable.
/// HTML is data, never part of the Markdown renderer or a model's quoted text.
pub fn widget_block(input: &Value) -> Res<Value> {
    let parsed = widget_input_schema().parse(input)?;
    let report = parsed.prop("report");
    let html = report.map_or_else(|| parsed.prop("html").cloned(), |report| Some(report_fallback(report).into()));
    let widget = widget_schema().parse(&obj! {
        "title" ?: parsed.prop("title"), "summary" ?: parsed.prop("summary"), "html" ?: html, "version": 1,
    })?;
    let (title, summary) = (widget["title"].clone(), widget["summary"].clone());
    let elements = json!([{ "type": "markdown", "text": summary }]);
    let extra = obj! { "widget": widget, "report" ?: report };
    Ok(obj! { "type": "card", "title": title, "summary": summary, "elements": elements, "extra": extra })
}

/// `extra?.[key]` of a card block, if it fits the schema.
fn card_extra(block: &Value, key: &str, schema: &Schema) -> Option<Value> {
    if block.str_prop("type") != Some("card") {
        return None;
    }
    schema.ok(block.prop("extra")?.prop(key)?)
}

pub fn read_widget(block: &Value) -> Option<Value> {
    card_extra(block, "widget", &widget_schema())
}

/// Report data is independent of the v1 HTML fallback for older readers.
pub fn read_report(block: &Value) -> Option<Value> {
    card_extra(block, "report", &report_schema())
}
