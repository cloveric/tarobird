//! `src/client-protocol/report.ts`
use tb_js::json::{ValueExt, stringify};
use tb_js::string::{head16, len16};
use tb_js::{Value, schema, z};

schema! {
    fn label() = z::string().trim().min(1).max(160);
    fn cell() = z::union([z::string().max(500), z::number().min(-1e12).max(1e12_f64), z::null()]);
    fn column_index() = z::number().int().min(0).max(11);
    pub fn report_schema() = z::object([
        ("version", z::literal(1)),
        ("columns", z::array(label()).min(1).max(12)),
        ("rows", z::array(z::array(cell()).min(1).max(12)).max(200)),
        (
            "chart",
            z::object([
                ("kind", z::choice(["bar", "line"])),
                ("category", column_index()),
                ("values", z::array(column_index()).min(1).max(4)),
                ("unit", z::string().max(30).optional()),
            ])
            .strict()
            .optional(),
        ),
        (
            "timeline",
            z::object([("date", column_index()), ("title", column_index()), ("detail", column_index().optional())]).strict().optional(),
        ),
        (
            "metrics",
            z::array(
                z::object([
                    ("label", label()),
                    ("column", column_index()),
                    ("operation", z::choice(["sum", "average", "min", "max", "count"])),
                    ("unit", z::string().max(30).optional()),
                ])
                .strict(),
            )
            .max(4)
            .optional(),
        ),
        ("source", z::string().max(1000).optional()),
        ("note", z::string().max(2000).optional()),
    ])
    .strict()
    .super_refine(|report, context| {
        if stringify(report).len() > 64 * 1024 {
            context.add(&[], "Report exceeds 64 KiB");
        }
        let empty = Vec::new();
        let list = |value: &Value, key: &str| value.arr_prop(key).cloned().unwrap_or_default();
        let number = |value: &Value, key: &str| value.f64_prop(key);
        let rows = report.arr_prop("rows").unwrap_or(&empty);
        let columns = report.arr_prop("columns").map_or(0, Vec::len);
        let width = |row: &Value| row.as_array().map_or(0, Vec::len);
        if rows.iter().any(|row| width(row) != columns) {
            context.add(&[], "Each row must match the columns");
        }
        let (chart, timeline, metrics) = (report.prop("chart"), report.prop("timeline"), list(report, "metrics"));
        if chart.is_some() && timeline.is_some() {
            context.add(&[], "Choose one chart or timeline");
        }
        let category = chart.and_then(|chart| number(chart, "category"));
        let values: Vec<f64> = chart.map(|chart| list(chart, "values")).unwrap_or_default().iter().filter_map(Value::as_f64).collect();
        let dates =
            timeline.into_iter().flat_map(|timeline| ["date", "title", "detail"].into_iter().filter_map(|key| number(timeline, key)));
        let measured = metrics.iter().filter_map(|metric| number(metric, "column"));
        if category.into_iter().chain(values.iter().copied()).chain(dates).chain(measured).any(|index| index >= columns as f64) {
            context.add(&[], "Unknown column index");
        }
        if chart.is_some()
            && ((1..values.len()).any(|end| values[..end].contains(&values[end])) || values.iter().any(|value| Some(*value) == category))
        {
            context.add(&[], "Chart columns must be distinct");
        }
        let summed =
            metrics.iter().filter(|metric| metric.str_prop("operation") != Some("count")).filter_map(|metric| number(metric, "column"));
        // A cell outside its row is `undefined`, which is neither a number nor null.
        let numeric = |row: &Value, index: f64| index >= 0.0 && matches!(row.get(index as usize), Some(Value::Null | Value::Number(_)));
        if values.iter().copied().chain(summed).any(|index| rows.iter().any(|row| !numeric(row, index))) {
            context.add(&[], "Chart and aggregate columns require numbers or null");
        }
        if chart.is_some() && rows.len() > 60 {
            context.add(&[], "Charts accept at most 60 rows; aggregate first or use a table");
        }
    });
}

/// `String(value ?? "—")` with the characters HTML treats specially escaped.
fn escape(value: &Value) -> String {
    let text = match value {
        Value::Null => "—".to_owned(),
        Value::String(text) => text.clone(),
        other => stringify(other),
    };
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// Old clients receive a useful script-free table, while current Apps render
/// the typed report directly. No generated JavaScript is needed on either path.
/// `report` has passed `report_schema`.
pub fn report_fallback(report: &Value) -> String {
    let empty = Vec::new();
    let list = |key: &str| report.arr_prop(key).unwrap_or(&empty);
    let (columns, rows) = (list("columns"), list("rows"));
    let head: String = columns.iter().map(|column| format!("<th>{}</th>", escape(column))).collect();
    let cell = |value: &Value| match value.as_str() {
        Some(text) if len16(text) > 80 => escape(&format!("{}…", head16(text, 80)).into()),
        _ => escape(value),
    };
    let body: String = rows
        .iter()
        .take(12)
        .map(|row| {
            let cells: String = row.as_array().unwrap_or(&empty).iter().map(|value| format!("<td>{}</td>", cell(value))).collect();
            format!("<tr>{cells}</tr>")
        })
        .collect();
    let shown = |key: &str| report.prop(key).filter(|text| text.truthy()).map(escape);
    let source = shown("source").map(|text| format!("<p>{text}</p>")).unwrap_or_default();
    let note = shown("note").map(|text| format!("<details><summary>Notes</summary><p>{text}</p></details>")).unwrap_or_default();
    format!("<table><thead><tr>{head}</tr></thead><tbody>{body}</tbody></table><p>Preview: {} / {}</p>{source}{note}", rows.len().min(12), rows.len())
}
