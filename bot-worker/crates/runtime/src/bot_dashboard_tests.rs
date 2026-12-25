//! From `tests/bot-dashboard.test.ts` (the part about a Bot); everything else
//! by the results of the original on generated state.
use tb_js::obj;
use tb_state::cron_store::{CronJobInput, CronRunResult, CronStore};
use tb_state::cron_store_schema::{CronChannel, CronSessionMode};

use super::*;
use crate::testing::{Temp, assert_same, local, recorded};

const AT: &str = "2026-10-02T00:00:00.000Z";

fn save(state: &Temp, name: &str, value: &Value) {
    state.write(name, json::stringify(value));
}
fn page(state: &Temp) -> Value {
    local(read_bot_dashboard(state.path(), Value::Null)).unwrap()
}
fn warnings(page: &Value) -> Vec<&str> {
    page.arr_prop("warnings").unwrap().iter().filter_map(Value::as_str).collect()
}

fn usage(extra: Value) -> Value {
    let mut usage = obj! { "totalInputTokens": 100, "totalOutputTokens": 40, "totalCachedTokens": 20, "totalCostUsd": 0, "requestCount": 2, "unmeteredRequestCount": 3, "lastUpdatedAt": AT };
    json::assign(usage.as_object_mut().unwrap(), extra.as_object().unwrap());
    usage
}

/// `dashboardScaleJobs`
fn jobs(count: usize) -> Vec<Value> {
    let at = "2026-10-03T00:00:00.000Z";
    let history = vec![obj! { "ranAt": at, "success": true }; 10];
    let job = |index: usize| {
        obj! {
            "id": format!("{index:08x}"), "channel": "lark", "chatId": 1, "userId": 1, "conversationKey": "lark:gw_scale",
            "cronExpr": format!("{} {} * * *", index % 60, index % 24), "timezone": if index % 2 == 1 { "Asia/Shanghai" } else { "UTC" }, "enabled": index.is_multiple_of(2),
            "prompt": format!("Synthetic reminder {index}"), "description": format!("定时任务 {index:05}"), "createdAt": at, "updatedAt": at, "runHistory": history.clone(),
        }
    };
    (0..count).map(job).collect()
}

#[test]
fn shows_what_the_original_shows() {
    for (index, case) in recorded("dashboards").iter().enumerate() {
        if cfg!(windows) && case.prop("links").is_some() {
            continue;
        }
        let state = Temp::of(case);
        let port = match local(read_bot_dashboard(state.path(), case["live"].clone())) {
            Ok(mut page) => {
                page["generatedAt"] = "<now>".into();
                for job in page["cron"].as_array_mut().into_iter().flatten() {
                    if job["kind"] == "recurring" && job["nextRunAt"].is_string() {
                        job["nextRunAt"] = "<next>".into();
                    }
                }
                page
            }
            Err(error) => obj! { "error": error.name() },
        };
        assert_same(format_args!("case {index}"), &json::stringify(&port), &json::stringify(&case["page"]));
        assert_same(
            format_args!("usage of case {index}"),
            &json::stringify(&local(read_dashboard_usage(state.path())).unwrap()),
            &json::stringify(&case["usage"]),
        );
    }
}

#[test]
fn keeps_every_job_of_a_large_list_and_shows_no_part_of_a_corrupt_one() {
    let state = Temp::new();
    let mut all = jobs(5000);
    all[4999]["prompt"] = "token=fixture-secret".into();
    save(&state, "cron-jobs.json", &obj! { "jobs": all.clone() });
    let before = state.read("cron-jobs.json");
    let shown = page(&state);
    let rows = shown.arr_prop("cron").unwrap();
    assert_eq!(rows.len(), 5000);
    assert_eq!(rows.iter().filter_map(|row| row.str_prop("id")).collect::<HashSet<_>>().len(), 5000);
    let last = rows.iter().find(|row| row["id"] == all[4999]["id"]).unwrap();
    assert_eq!((&last["enabled"], &last["nextRunAt"], &last["prompt"]), (&false.into(), &Value::Null, &"token=[redacted]".into()));
    assert!(rows.iter().all(|row| row.arr_prop("history").unwrap().len() == 10));
    assert_eq!(state.read("cron-jobs.json"), before);

    all.truncate(66);
    all[65]["id"] = "invalid".into();
    save(&state, "cron-jobs.json", &obj! { "jobs": all });
    let shown = page(&state);
    assert_eq!((&shown["cron"], warnings(&shown)), (&Value::Null, vec!["cron-jobs.json: invalid"]));
    save(&state, "cron-jobs.json", &obj! { "schemaVersion": "invalid", "jobs": Value::Array(Vec::new()) });
    assert!(page(&state)["cron"].is_null());
}

#[test]
fn invents_no_usage_repairs_nothing_and_names_the_last_good_data() {
    let state = Temp::new();
    let mut empty = page(&state);
    empty.as_object_mut().unwrap().shift_remove("generatedAt");
    let nothing = Value::Array(Vec::new());
    assert_eq!(
        empty,
        obj! { "live": Value::Null, "config": Value::Null, "sessions": Value::Null, "usage": Value::Null, "cron": nothing.clone(), "crew": Value::Null, "warnings": nothing }
    );
    let names = || {
        let mut names: Vec<String> = std::fs::read_dir(state.path()).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    };
    assert!(names().is_empty());

    state.write("usage.json", "{broken");
    let bucket = usage(obj! {});
    let periods = |good: &str, bad: &str| Value::Object([good, bad].map(|key| (key.to_owned(), bucket.clone())).into_iter().collect());
    let stored = usage(obj! { "secret": "never expose extras", "daily": periods("2026-09-30", "2026-02-30"), "monthly": periods("2026-09", "bad-period") });
    save(&state, "usage.last-good.json", &stored);
    let shown = page(&state);
    let expected =
        obj! { "source": "last-good", "total": bucket.clone(), "daily": obj! { "2026-09-30": bucket.clone() }, "monthly": obj! { "2026-09": bucket.clone() } };
    assert_eq!(shown["usage"], expected);
    assert_eq!(warnings(&shown), ["usage.json: invalid period", "usage.json: unreadable", "usage.last-good.json: fallback"]);
    assert_eq!((state.read("usage.json").as_str(), names()), ("{broken", vec!["usage.json".to_owned(), "usage.last-good.json".to_owned()]));

    save(&state, "usage.json", &usage(obj! { "schemaVersion": CURRENT_SCHEMA_VERSION + 1 }));
    assert_eq!(page(&state)["usage"]["source"], "last-good");
    save(&state, "usage.last-good.json", &usage(obj! { "requestCount": -1 }));
    assert!(page(&state)["usage"].is_null());
}

#[test]
fn shows_jobs_with_the_rules_of_the_scheduler() {
    let state = Temp::new();
    save(&state, "config.json", &obj! { "engine": "claude", "timezone": "Asia/Shanghai", "model": "token=fixture-secret" });
    let input = || CronJobInput { chat_id: 42, user_id: 2, cron_expr: "0 9 * * *".to_owned(), prompt: "每天报告".to_owned(), ..CronJobInput::default() };
    let shared = CronJobInput {
        channel: Some(CronChannel::Lark),
        conversation_key: Some("lark:gw_shared".to_owned()),
        session_mode: Some(CronSessionMode::Reuse),
        silent: Some(true),
        mute: Some(true),
        ..input()
    };
    let (recurring, once, disabled) = local(async {
        let store = CronStore::new(state.path(), Some("Asia/Shanghai"));
        let recurring = store.add(shared).await.unwrap();
        let failed = CronRunResult { ran_at: AT.to_owned(), success: false, error: Some("token=fixture-secret".to_owned()), ..CronRunResult::default() };
        store.record_run(&recurring.id, failed, None).await.unwrap();
        let once = store.add(CronJobInput { run_once: Some(true), target_at: Some("2030-10-02T01:00:00.000Z".to_owned()), ..input() }).await.unwrap();
        let disabled = store.add(CronJobInput { enabled: Some(false), ..input() }).await.unwrap();
        (recurring.id, once.id, disabled.id)
    });
    let mut raw = json::parse(&state.read("cron-jobs.json")).unwrap();
    for job in raw["jobs"].as_array_mut().unwrap() {
        let job = job.as_object_mut().unwrap();
        job.shift_remove("timezone");
        job.shift_remove("deliveryMode");
    }
    save(&state, "cron-jobs.json", &raw);
    let shown = page(&state);
    let job = |id: &str| shown.arr_prop("cron").unwrap().iter().find(|job| job["id"] == id).unwrap();
    let fields = |id: &str, names: &[&str]| names.iter().map(|name| job(id)[*name].clone()).collect::<Vec<_>>();
    assert_eq!(fields(&once, &["kind", "nextRunAt", "deliveryMode", "timezone"]), ["once", "2030-10-02T01:00:00.000Z", "notify", "Asia/Shanghai"]);
    assert!(job(&disabled)["nextRunAt"].is_null());
    assert!(job(&recurring).str_prop("nextRunAt").unwrap().ends_with("T01:00:00.000Z"));
    assert_eq!(fields(&recurring, &["channel", "sessionMode"]), ["gateway", "reuse"]);
    assert_eq!(fields(&recurring, &["silent", "mute"]), [true, true]);
    assert_eq!(fields(&recurring, &["failureCount", "maxFailures"]), [1, 3]);
    assert_eq!(job(&recurring)["history"], tb_js::json!([obj! { "ranAt": AT, "success": false, "error": "token=[redacted]" }]));
    assert!(!json::stringify(&shown).contains("fixture-secret"));
    state.write("cron-jobs.json", "null");
    assert!(page(&state)["cron"].is_null());
}

#[test]
#[cfg(unix)]
fn shows_the_latest_saved_crew_run_follows_no_link_and_reads_no_huge_file() {
    use std::os::unix::fs::symlink;
    let state = Temp::new();
    let crew = |id: &str, updated: &str| {
        obj! {
            "runId": id, "workflow": "research-report", "status": "running", "currentStage": "review", "coordinator": "tester", "chatId": 42, "userId": 2, "locale": "zh",
            "originalPrompt": "token=fixture-secret", "createdAt": AT, "updatedAt": updated, "finalOutput": "private hidden output",
            "stages": obj! {
                "research": obj! { "status": "completed", "updatedAt": AT, "researchPacket": "private hidden packet" },
                "review": obj! { "status": "running", "updatedAt": AT, "verdict": "revise", "revisionCount": 1, "detail": "token=fixture-secret" },
            },
        }
    };
    save(&state, "crew-runs/a.json", &crew("crew-a", AT));
    save(&state, "crew-runs/old.json", &crew("old", "2026-01-01T00:00:00.000Z"));
    state.write("crew-runs/broken.json", "bad");
    save(&state, "external.json", &crew("crew-a", "2030-01-01T00:00:00.000Z"));
    symlink(state.join("external.json"), state.join("crew-runs/link.json")).unwrap();
    symlink(state.join("external.json"), state.join("usage.json")).unwrap();
    let shown = page(&state);
    let (run, stages) = (&shown["crew"], shown["crew"].arr_prop("stages").unwrap());
    assert_eq!((&run["runId"], &run["status"], &run["updatedAt"], stages.len()), (&"crew-a".into(), &"running".into(), &AT.into(), 2));
    assert_eq!((&stages[0]["stage"], &stages[0]["status"]), (&"research".into(), &"completed".into()));
    assert_eq!((&stages[1]["stage"], &stages[1]["verdict"], &stages[1]["revisionCount"]), (&"review".into(), &"revise".into(), &1.into()));
    let text = json::stringify(&shown);
    assert!(!text.contains("fixture-secret") && !text.contains("private hidden"));
    assert!(warnings(&shown).contains(&"crew-runs: unreadable") && shown["usage"].is_null());

    std::fs::remove_dir_all(state.join("crew-runs")).unwrap();
    symlink(state.path(), state.join("crew-runs")).unwrap();
    assert!(page(&state)["crew"].is_null());
    state.write("session.json", " ".repeat(MAX_FILE_BYTES as usize + 1));
    assert!(warnings(&page(&state)).contains(&"session.json: unreadable"));
}

#[test]
fn counts_sessions_once_and_takes_what_runs_from_the_caller_only() {
    let state = Temp::new();
    save(&state, "runtime-state.json", &obj! { "activeTurnCount": 99, "activeTurnStartedAt": AT });
    let chat = |index: i64| obj! { "telegramChatId": index, "conversationKey": format!("lark:gw_{index}"), "codexSessionId": "same-session", "status": "running", "updatedAt": AT };
    save(&state, "session.json", &obj! { "chats": [chat(1), chat(2)] });
    let live = obj! {
        "sampledAt": AT, "activeCount": 1, "active": [obj! { "conversation": "lark:gw_live", "startedAt": AT }],
        "queued": 0, "approvals": 0, "choices": 0, "batches": 0, "schedulerAvailable": false,
    };
    let shown = local(read_bot_dashboard(state.path(), live.clone())).unwrap();
    assert_eq!((&shown["sessions"], &shown["live"]), (&1.into(), &live));
    assert!(page(&state)["live"].is_null());
}
