//! The widget check judges markup and scripts like the TypeScript one.
use std::collections::BTreeMap;

use tb_gateway::widget::validate_widget;
use tb_js::{Value, json};

fn error_of(html: &str) -> Option<String> {
    validate_widget(&json!({ "title": "t", "summary": "s", "html": html })).err().map(|error| error.message().to_string())
}

/// `Widget script 2, line 3` of a syntax error; other errors in full. The words
/// of a syntax error belong to the parser and differ.
fn place(error: &str) -> &str {
    if error.starts_with("Widget script ") || error.contains(" handler") {
        return error.split(", line ").next().unwrap_or(error).split(": ").next().unwrap_or(error);
    }
    error
}

#[test]
fn agrees_with_the_original() {
    let path = std::env::var("WIDGET_CASES").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../vectors/widget.json").into());
    let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut wrong: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut lines = 0;
    for case in &cases {
        let html = case["html"].as_str().unwrap();
        let (theirs, ours) = (case["error"].as_str(), error_of(html));
        let kind = match (theirs, ours.as_deref()) {
            (None, None) => continue,
            (Some(theirs), Some(ours)) if place(theirs) == place(ours) => {
                let line = |text: &str| text.split(", line ").nth(1).and_then(|rest| rest.split(':').next()).map(str::to_string);
                lines += usize::from(line(theirs) != line(ours));
                continue;
            }
            (Some(_), Some(_)) => "other error",
            (Some(_), None) => "missed",
            (None, Some(_)) => "false alarm",
        };
        let name = case.get("name").and_then(Value::as_str).map(str::to_string);
        wrong.entry(kind).or_default().push(format!("{}\n    ts: {theirs:?}\n    rs: {ours:?}", name.unwrap_or_else(|| format!("{html:?}"))));
    }
    println!("{} cases, {lines} on another line", cases.len());
    for (kind, list) in &wrong {
        println!("{kind}: {}", list.len());
        for entry in list.iter().take(25) {
            println!("  {}", entry.chars().take(700).collect::<String>());
        }
    }
    assert!(wrong.is_empty());
}
