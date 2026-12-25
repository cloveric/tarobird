//! `src/core/recorded-diff.ts` and `src/runtime/credential-files.ts`: recorded
//! results, and the tests of `tests/run-changes.test.ts` and
//! `tests/credential-files.test.ts` that concern them.
mod common;

use std::rc::Rc;

use common::{Check, vectors};
use tb_engine_kit::credential_files::{is_credential_style_file_name, is_credential_style_path};
use tb_engine_kit::recorded_diff::*;
use tb_js::json::ValueExt;
use tb_js::{Value, hash, json, string::len16};
use tb_protocol::run::RunEntry;

fn build(text: &Value) -> Option<String> {
    let pieces = text.as_array()?;
    Some(pieces.iter().map(|piece| piece[0].as_str().unwrap().repeat(piece[1].as_u64().unwrap() as usize)).collect())
}

fn short(value: Option<&str>) -> Value {
    match value {
        None => Value::Null,
        Some(text) if len16(text) <= 600 => json!(text),
        Some(text) => json!({ "length": len16(text), "sha": hash::sha256_hex(text) }),
    }
}

fn list<'a>(value: &'a Value, key: &str) -> &'a Vec<Value> {
    value.arr_prop(key).unwrap()
}

#[test]
fn recorded_patches() {
    let recorded = vectors("kit-diff");
    let mut check = Check::default();
    for case in list(&recorded, "diffs") {
        let (old, new) = (build(&case["old"]), build(&case["new"]).unwrap());
        let patch = unified_patch_from_texts(old.as_deref(), &new, case["max"].as_u64().unwrap() as usize);
        let label = tb_js::string::head16(&case.to_string(), 700).to_owned();
        check.same(&label, short(patch.as_deref()), &case["patch"]);
        check.same(&label, json!(patch.is_none()), &case["missing"]);
    }
    for case in list(&recorded, "whole") {
        let side = if case.str_prop("side") == Some("add") { PatchSide::Add } else { PatchSide::Delete };
        let patch = whole_file_patch(case.str_prop("text").unwrap(), side, case["max"].as_u64().map(|max| max as usize));
        check.same(&case.to_string(), json!(patch), &case["patch"]);
    }
    check.finish(1500);
}

#[test]
fn recorded_parsing() {
    let mut check = Check::default();
    for case in list(&vectors("kit-diff"), "parsed") {
        let result = parse_recorded_patch(case.str_prop("text").unwrap(), case["limit"].as_u64().unwrap() as usize);
        check.same(tb_js::string::head16(&case.to_string(), 700), json!(result), &case["out"]);
    }
    check.finish(500);
}

#[test]
fn recorded_summaries() {
    let mut check = Check::default();
    for case in list(&vectors("kit-diff"), "summaries") {
        let entries: Vec<Rc<RunEntry>> = serde_json::from_value(case["entries"].clone()).unwrap();
        let edits: Vec<_> = recorded_edits(&entries)
            .edits
            .iter()
            .map(|edit| json!([edit.entry.seq, edit.index, edit.partial, edit.stats.format, recorded_file_identity(edit)]))
            .collect();
        check.same(&case["entries"].to_string(), summarize_recorded_changes(&entries), &case["summary"]);
        check.same(&case["entries"].to_string(), json!(edits), &case["edits"]);
    }
    check.finish(500);
}

#[test]
fn recorded_credential_locations() {
    let recorded = vectors("kit-diff");
    let mut check = Check::default();
    for case in list(&recorded["credentials"], "paths") {
        check.same(&case.to_string(), json!(is_credential_style_path(case[0].as_str().unwrap())), &case[1]);
    }
    for case in list(&recorded["credentials"], "names") {
        check.same(&case.to_string(), json!(is_credential_style_file_name(case[0].as_str().unwrap())), &case[1]);
    }
    check.finish(800);
}

const PATCH: &str = "@@ -1,2 +1,3 @@\n const keep = 1;\n-old();\n+newCall();\n+done();";

fn entry(more: Value) -> RunEntry {
    let mut value = json!({ "seq": 1, "revision": 1, "kind": "tool", "status": "done", "name": "Edit", "at": 10, "changes": [{ "path": "/project/app.ts", "diff": PATCH }] });
    for (key, item) in more.as_object().unwrap() {
        value[key] = item.clone();
    }
    serde_json::from_value(value).unwrap()
}

fn lines(patch: &RecordedPatch) -> Vec<&WorkspaceDiffLine> {
    patch.hunks.iter().flat_map(|hunk| &hunk.lines).collect()
}

#[test]
fn preserves_actual_coordinates_and_treats_raw_text_honestly() {
    let patch = parse_recorded_patch(PATCH, 1000);
    assert_eq!((patch.format, patch.additions, patch.deletions, patch.partial), (PatchFormat::Unified, Some(2), Some(1), false));
    let line = &patch.hunks[0].lines[2];
    assert_eq!((line.text.as_str(), line.new_line, line.old_line), ("newCall();", Some(2), None));
    assert!(lines(&parse_recorded_patch("-old\n+new", 1000)).iter().all(|line| line.old_line.is_none() && line.new_line.is_none()));
    for value in ["@@ -1,2 +1,2 @@\n-old\n+new", &format!("{PATCH}\n@@ -1 +1 @@\n-x\n+y"), &format!("-unpositioned\n+missing\n{PATCH}")] {
        let result = parse_recorded_patch(value, 1000);
        assert!(result.partial && lines(&result).iter().all(|line| line.old_line.is_none() && line.new_line.is_none()));
    }
}

#[test]
fn bounds_rows_and_keeps_complete_counts() {
    let result = parse_recorded_patch(&whole_file_patch(&"x\n".repeat(3000), PatchSide::Add, None), 200);
    assert_eq!((result.additions, result.rows, lines(&result).len()), (Some(3000), 3001, 199));
}

#[test]
fn counts_receipts_once_and_marks_missing_evidence() {
    let child = json!({ "seq": 4, "scope": { "id": "child", "kind": "subagent" } });
    let mut bare = entry(json!({ "seq": 5 }));
    bare.changes = None;
    let result = summarize_recorded_changes(&[entry(json!({})), entry(json!({ "seq": 2 })), entry(json!({ "seq": 3, "status": "error" })), entry(child), bare]);
    assert_eq!(result, json!({ "files": 1, "edits": 2, "additions": 4, "deletions": 2, "unavailable": 2, "childEdits": 1, "partial": false }));
    let relative = json!({ "changes": [{ "path": "app.ts", "diff": PATCH }] });
    let mut second = entry(relative.clone());
    second.seq = 2;
    assert_eq!(summarize_recorded_changes(&[entry(relative), second])["files"], json!(2));
    assert_eq!(summarize_recorded_changes(&[entry(json!({ "changes": [{ "path": "/project/.env", "diff": PATCH }] }))])["additions"], Value::Null);
}

#[test]
fn large_files_are_compared_quickly() {
    // 4.5 MiB with one changed line, and a long file with edits at both ends.
    let base = "unchanged_payload_0123456789_abcdef_0123\n".repeat(54_999);
    let started = std::time::Instant::now();
    let patch = unified_patch_from_texts(Some(&format!("{base}before\n")), &format!("{base}after\n"), RECORDED_DIFF_MAX_CHARS).unwrap();
    let parsed = parse_recorded_patch(&patch, 1000);
    assert_eq!(parsed.hunks[0].header, "@@ -54997,4 +54997,4 @@");
    let rows: Vec<_> = (1..=90_000).map(|row| format!("row_{row}\n")).collect();
    let mut changed = rows.clone();
    changed[0] = "first\n".to_owned();
    changed[89_999] = "last\n".to_owned();
    let patch = unified_patch_from_texts(Some(&rows.concat()), &changed.concat(), RECORDED_DIFF_MAX_CHARS).unwrap();
    assert_eq!(parse_recorded_patch(&patch, 1000).hunks.len(), 2);
    assert!(started.elapsed().as_secs() < 5, "took {:?}", started.elapsed());
}
