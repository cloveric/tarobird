//! From `tests/diagnostics.test.ts` (the part about a Bot); filters, counters
//! and texts by the results of the original on generated logs.
use tb_js::obj;

use super::*;
use crate::testing::{Temp, assert_same, local, recorded};

const TIMELINE: &str = "timeline.log.jsonl";
const AUDIT: &str = "audit.log.jsonl";

fn at(second: usize) -> String {
    time::iso(time::parse("2026-10-02T00:00:00.000Z").unwrap() + second as i64 * 1000)
}

/// One record; `extra` replaces fields.
fn event(second: usize, extra: Value) -> String {
    let mut record = obj! {
        "timestamp": at(second), "type": "turn.completed", "outcome": "success", "channel": "lark", "chatId": 42,
        "conversationKey": "lark:gw_example", "detail": format!("Record {second}"),
    };
    json::assign(record.as_object_mut().unwrap(), extra.as_object().unwrap());
    format!("{}\n", json::stringify(&record))
}

fn records(seconds: std::ops::RangeInclusive<usize>) -> String {
    seconds.map(|second| event(second, obj! {})).collect()
}

fn page(state: &Temp, query: Value) -> Value {
    local(read_bot_diagnostics(state.path(), &query)).unwrap()
}

fn details(page: &Value) -> Vec<&str> {
    page.arr_prop("events").unwrap().iter().map(|event| event.str_prop("detail").unwrap()).collect()
}

/// Rows are named by their place, as their ids come from the file system.
fn numbered(mut page: Value) -> Value {
    let ids: Vec<Value> = page["events"].as_array().unwrap().iter().map(|event| event["id"].clone()).collect();
    for (index, event) in page["events"].as_array_mut().unwrap().iter_mut().enumerate() {
        event["id"] = format!("row {index}").into();
    }
    if !page["next"].is_null() {
        page["next"] = format!("row {}", ids.iter().position(|id| *id == page["next"]).unwrap()).into();
    }
    page["generatedAt"] = "<now>".into();
    page
}

#[test]
fn shows_what_the_original_shows() {
    for (index, case) in recorded("diagnostics").iter().enumerate() {
        if cfg!(windows) && case.prop("links").is_some() {
            continue;
        }
        let state = Temp::of(case);
        for asked in case.arr_prop("pages").unwrap() {
            let port = match local(read_bot_diagnostics(state.path(), &asked[0])) {
                Ok(page) => numbered(page),
                Err(error) => obj! { "error": error.name() },
            };
            assert_same(format_args!("case {index}, {}", asked[0]), &json::stringify(&port), &json::stringify(&asked[1]));
        }
    }
}

#[test]
fn compares_utc_timestamps_chronologically_across_fractional_precision() {
    let state = Temp::new();
    let (from, to) = ("2026-10-15T09:00:00Z", "2026-10-15T09:00:00.001Z");
    let times = ["2026-10-15T08:59:59.999Z", "2026-10-15T09:00:00.000Z", "2026-10-15T09:00:00.000Z", to, "2026-10-15T09:00:00.002Z"];
    state.write(TIMELINE, times.iter().enumerate().map(|(index, at)| event(index + 1, obj! { "timestamp": *at })).collect::<String>());
    assert_eq!(details(&page(&state, obj! { "from": from, "to": to })), ["Record 4", "Record 3", "Record 2"]);
    assert_eq!(details(&page(&state, obj! { "to": from })), ["Record 3", "Record 2", "Record 1"]);
    assert!(local(read_bot_diagnostics(state.path(), &obj! { "from": to, "to": from })).is_err());
}

#[test]
fn keeps_the_cursor_across_append_and_rotation_and_reports_its_expiry() {
    let state = Temp::new();
    let name = |index: usize| state.join(&format!("{TIMELINE}.{index}"));
    state.write(&format!("{TIMELINE}.1"), records(1..=2));
    let current = state.write(TIMELINE, records(3..=4));
    let first = page(&state, obj! { "source": "timeline", "limit": 2 });
    assert_eq!(details(&first), ["Record 4", "Record 3"]);
    assert_eq!((&first["total"], &first["next"]), (&4.into(), &first["events"][1]["id"]));
    std::fs::rename(name(1), name(2)).unwrap();
    std::fs::rename(&current, name(1)).unwrap();
    state.write(TIMELINE, records(5..=5));
    let second = page(&state, obj! { "limit": 2, "before": first["next"].clone() });
    assert_eq!(details(&second), ["Record 2", "Record 1"]);
    assert_eq!((&second["next"], &second["total"]), (&Value::Null, &5.into()));
    std::fs::remove_file(name(1)).unwrap();
    let expired = page(&state, obj! { "before": first["next"].clone() });
    assert_eq!((&expired["cursorExpired"], &expired["events"], &expired["next"]), (&true.into(), &Value::Array(Vec::new()), &Value::Null));
}

#[test]
fn filters_by_channel_conversation_and_text_and_shows_no_secret() {
    let state = Temp::new();
    let long = format!("{}后部搜索标记", "语".repeat(2400));
    state.write(
        TIMELINE,
        [
            event(1, obj! { "type": "turn.retried", "outcome": "error", "detail": "Authorization: Bearer fixture-hidden-secret" }),
            event(2, obj! { "type": "file.rejected", "outcome": "error", "conversationKey": "lark:oc_feishu" }),
            event(3, obj! { "type": "crew.run.failed", "outcome": "error", "metadata": obj! { "client_secret": "fixture-private", "nested": obj! { "api_key": "fixture-key" } }, "detail": long }),
            event(4, obj! { "type": "engine.lock.waiting", "outcome": "pending", "metadata": obj! { "reason": "turn_pool" } }),
        ]
        .concat(),
    );
    let all = page(&state, obj! {});
    for counter in ["retryCount", "fileRejectedCount", "crewRunsFailedCount", "turnPoolWaitCount"] {
        assert_eq!(all["counts"][counter], 1, "{counter}");
    }
    let text = json::stringify(&all);
    assert!(["fixture-hidden-secret", "fixture-private", "fixture-key"].iter().all(|secret| !text.contains(secret)));
    assert_eq!(page(&state, obj! { "channel": "gateway", "outcome": "error" })["matched"], 2);
    assert_eq!(page(&state, obj! { "chat": "42" })["matched"], 4);
    assert_eq!(page(&state, obj! { "chat": "lark:oc_feishu" })["events"][0]["type"], "file.rejected");
    let searched = page(&state, obj! { "search": "后部搜索标记", "from": at(2), "to": at(3) });
    assert_eq!((&searched["matched"], &searched["events"][0]["truncated"]), (&1.into(), &true.into()));
    assert_eq!(page(&state, obj! { "search": "fixture-private" })["matched"], 0);
}

#[test]
#[cfg(unix)]
fn skips_corrupt_oversized_and_unfinished_lines_and_refuses_links() {
    let state = Temp::new();
    let outside = state.write("outside.txt", event(0, obj! { "detail": "must not be exposed" }));
    std::os::unix::fs::symlink(outside, state.join(&format!("{AUDIT}.1"))).unwrap();
    let content = format!("{{broken}}\n{}{}{{\"partial\":", event(1, obj! { "detail": "x".repeat(300_000) }), records(2..=2));
    state.write(AUDIT, &content);
    let shown = page(&state, obj! { "source": "audit" });
    assert_eq!(details(&shown), ["Record 2"]);
    let expected = [
        "无法读取轮转日志 1，统计可能不完整。",
        "已跳过 1 条格式损坏的记录。",
        "已跳过 1 条超过 256 KiB 的记录。",
        "有 1 处记录尚未写完或日志读取中发生变化，请刷新。",
    ];
    assert_eq!(shown["warnings"], tb_js::json!(expected));
    assert_eq!(state.read(AUDIT), content);
    let empty = page(&Temp::new(), obj! {});
    assert_eq!((&empty["missing"], &empty["events"], &empty["total"]), (&true.into(), &Value::Array(Vec::new()), &0.into()));
}

#[test]
fn a_line_of_exactly_the_limit_is_read_and_one_byte_more_is_not() {
    let state = Temp::new();
    let sized = |size: usize| {
        let frame = event(1, obj! { "detail": "" }).len() - 1;
        event(1, obj! { "detail": "x".repeat(size - frame) })
    };
    state.write(TIMELINE, sized(MAX_LINE_BYTES) + &sized(MAX_LINE_BYTES + 1) + &records(7..=7));
    let shown = page(&state, obj! {});
    assert_eq!((&shown["total"], &shown["warnings"]), (&2.into(), &tb_js::json!(["已跳过 1 条超过 256 KiB 的记录。"])));
}

#[test]
fn keeps_characters_split_across_chunks_and_a_full_page_below_the_rpc_frame() {
    let state = Temp::new();
    let line = |second| event(second, obj! { "detail": "中文".repeat(25_000), "metadata": obj! { "description": "🙂".repeat(2500) } });
    state.write(TIMELINE, (0..90).map(line).collect::<String>());
    let shown = page(&state, obj! { "limit": 50 });
    let text = json::stringify(&shown);
    assert_eq!((&shown["total"], shown["events"].as_array().unwrap().len(), &shown["warnings"]), (&90.into(), 50, &Value::Array(Vec::new())));
    assert!(!text.contains('\u{fffd}') && text.len() < 1024 * 1024);
    let line = |second| {
        event(
            second,
            obj! {
                "type": format!("{second}{}", "中".repeat(160)), "outcome": format!("{second}{}", "中".repeat(80)), "channel": format!("{second}{}", "中".repeat(40)),
                "conversationKey": "中".repeat(200), "userId": second, "detail": "\u{fffd}".repeat(2500), "metadata": obj! { "detail": "中".repeat(2500) },
            },
        )
    };
    state.write(AUDIT, (0..200).map(line).collect::<String>());
    let shown = page(&state, obj! { "source": "audit", "limit": 50 });
    assert_eq!(shown["total"], 200);
    assert!(json::stringify(&shown).len() < 1024 * 1024);
}
