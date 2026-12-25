//! What the owner sees of a Bot, read by the original and by the port from the
//! same folder: a client that pages through the logs may get one page from
//! each. Needs the worktree's node_modules and is skipped without them.
//!
//! `PAGES_LIVE_LINES=200000 cargo test --release --test pages_live -- --nocapture`
//! shows the times of both.
#![cfg(unix)]
use std::process::Command;
use std::time::Instant;

use tb_js::json::{self, Value, ValueExt};
use tb_js::{Res, obj};
use tb_runtime::{bot_dashboard::read_bot_dashboard, diagnostics::read_bot_diagnostics, recovery::recover_interrupted_core_turns};

fn line(index: usize) -> String {
    let at = tb_js::time::iso(1_790_000_000_000 + index as i64 * 997);
    let message = format!("om_{}", index / 2);
    let (kind, outcome) = match index % 10 {
        0..=6 if index.is_multiple_of(2) => ("input.received", "accepted"),
        9 => return "{broken\n".to_owned(),
        // Some turns stay open.
        1 if index.is_multiple_of(7) => ("turn.started", "pending"),
        _ => ("turn.completed", "success"),
    };
    let detail = match index % 101 {
        0 => format!("needle token=fixture-secret {}", "中文🙂".repeat(9000)),
        _ => format!("Record {index} of a synthetic log"),
    };
    let metadata = obj! { "larkMessageId": message, "larkChatId": "gw_a", "bridgeChatType": "private", "attachments": 0, "note": "synthetic" };
    let event = obj! {
        "timestamp": at, "type": kind, "channel": "gateway", "chatId": 42, "userId": 2, "conversationKey": format!("lark:gw_{}", index % 7),
        "outcome": outcome, "detail": detail, "metadata": metadata,
    };
    format!("{}\n", json::stringify(&event))
}

fn cron_jobs() -> Value {
    let job = |index: usize| {
        obj! {
            "id": format!("{index:08x}"), "channel": "lark", "chatId": 1, "userId": 1, "conversationKey": "lark:gw_scale",
            "cronExpr": format!("{} {} * * *", index % 60, index % 24), "timezone": if index % 2 == 1 { "Asia/Shanghai" } else { "UTC" }, "enabled": true,
            "prompt": format!("Synthetic reminder {index}"), "createdAt": "2026-10-03T00:00:00.000Z", "updatedAt": "2026-10-03T00:00:00.000Z",
        }
    };
    obj! { "jobs": (0..1000).map(job).collect::<Vec<_>>() }
}

struct Folder(String);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn state(lines: usize) -> Folder {
    let path = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("tb-pages-live-{}", tb_js::hash::uuid()));
    std::fs::create_dir_all(&path).unwrap();
    for (file, part) in [("timeline.log.jsonl.2", 0), ("timeline.log.jsonl.1", 1), ("timeline.log.jsonl", 2)] {
        let text: String = (part * lines / 3..(part + 1) * lines / 3).map(line).collect();
        std::fs::write(path.join(file), text).unwrap();
    }
    std::fs::write(path.join("cron-jobs.json"), json::stringify(&cron_jobs())).unwrap();
    Folder(path.to_string_lossy().into_owned())
}

#[test]
fn both_programs_show_the_same_pages_with_the_same_cursors_and_recover_the_same_turns() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
    if !std::path::Path::new(&format!("{root}/node_modules/tsx")).exists() {
        tb_js::warn!("skipped: the node_modules of the worktree are missing");
        return;
    }
    let lines = std::env::var("PAGES_LIVE_LINES").ok().and_then(|lines| lines.parse().ok()).unwrap_or(3000);
    // Recovery adds to the log, so each program has a copy for it.
    let (shared, ours, theirs) = (state(lines), state(lines), state(lines));
    let output =
        Command::new("node").args(["--import", "tsx", "bot-worker/vectors/rtparts-live.ts", "pages", &shared.0, &theirs.0]).current_dir(root).output().unwrap();
    let original = json::parse(&String::from_utf8(output.stdout).unwrap()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (pages, recovered, times) = tokio::task::LocalSet::new()
        .block_on(&runtime, async {
            let mut times = Vec::new();
            let mut clock = Instant::now();
            let mut took = || times.push(std::mem::replace(&mut clock, Instant::now()).elapsed().as_secs_f64() * 1000.0);
            let newest = read_bot_diagnostics(&shared.0, &obj! { "limit": 50 }).await?;
            took();
            // The cursor of the original, not our own.
            let older = read_bot_diagnostics(&shared.0, &obj! { "limit": 50, "before": original["pages"][0]["next"].clone() }).await?;
            took();
            let found = read_bot_diagnostics(&shared.0, &obj! { "search": "needle" }).await?;
            took();
            let dashboard = read_bot_dashboard(&shared.0, Value::Null).await?;
            took();
            let recovered = recover_interrupted_core_turns(&ours.0, "fixture").await?;
            took();
            Res::Ok((vec![newest, older, found, dashboard], recovered, times))
        })
        .unwrap();
    for (index, (page, expected)) in pages.iter().zip(original.arr_prop("pages").unwrap()).enumerate() {
        let shown = |page: &Value| {
            let mut page = page.clone();
            page["generatedAt"] = "<now>".into();
            json::stringify(&page)
        };
        assert!(shown(page) == shown(expected), "page {index}\n{:.2000}\n{:.2000}", shown(page), shown(expected));
    }
    assert!(!pages[1].arr_prop("events").unwrap().is_empty() && pages[1]["cursorExpired"] == false);
    assert_eq!(original["recovered"], recovered);
    assert!(recovered > 0);
    let log = |folder: &Folder| {
        let text = std::fs::read_to_string(format!("{}/timeline.log.jsonl", folder.0)).unwrap();
        text.lines().filter(|line| line.contains("interrupted")).map(|line| line.split_once("\",").unwrap().1.to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(log(&ours).len(), recovered);
    assert!(log(&ours) == log(&theirs));
    eprintln!(
        "milliseconds for two pages, a search, the dashboard and the recovery of {recovered} turns\n  original {}\n  port     {times:.1?}",
        original["times"]
    );
}
