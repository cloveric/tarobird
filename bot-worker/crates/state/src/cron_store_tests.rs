use std::collections::HashSet;

use super::*;
use crate::files::Op;
use crate::testing::{Gate, Temp, dead_pid, local, sleep, temp};
use tb_js::{AbortController, json};

fn fixture() -> (Temp, CronStore) {
    let root = temp("cron");
    let store = CronStore::new(root.path(), None);
    (root, store)
}
fn input(chat_id: i64, prompt: &str) -> CronJobInput {
    CronJobInput { chat_id, user_id: 10, cron_expr: "* * * * *".into(), prompt: prompt.into(), ..CronJobInput::default() }
}
fn one_shot() -> CronJobInput {
    CronJobInput { run_once: Some(true), timeout_mins: Some(0), target_at: Some("2099-01-01T00:00:00.000Z".into()), ..input(1, "once") }
}
fn prompt(text: &str) -> CronJobUpdate {
    CronJobUpdate { prompt: Some(text.into()), ..CronJobUpdate::default() }
}
fn enabled(value: bool) -> CronJobUpdate {
    CronJobUpdate { enabled: Some(value), ..CronJobUpdate::default() }
}
fn success(ran_at: &str) -> CronRunResult {
    CronRunResult { success: true, ran_at: ran_at.into(), ..CronRunResult::default() }
}
fn failure(ran_at: &str, error: &str) -> CronRunResult {
    CronRunResult { error: Some(error.into()), ran_at: ran_at.into(), ..CronRunResult::default() }
}
fn conflicts(result: Result<impl std::fmt::Debug, JsError>) {
    assert_eq!(result.unwrap_err().message(), "schedule_conflict");
}

#[test]
fn adds_a_job_with_defaults_and_writes_it_in_schema_order() {
    local(async {
        let (root, store) = fixture();
        assert!(store.list().await.unwrap().is_empty());
        let store = CronStore::new(root.path(), Some(" Asia/Shanghai "));
        let job = store.add(input(100, "morning summary")).await.unwrap();
        assert!(tb_js::re!("^[a-f0-9]{8}$").test(&job.id));
        assert_eq!(job.created_at, job.updated_at);
        let text = std::fs::read_to_string(resolve_cron_store_path(root.path())).unwrap();
        let expected = format!(
            r#"{{
  "jobs": [
    {{
      "id": "{}",
      "channel": "telegram",
      "chatId": 100,
      "userId": 10,
      "chatType": "private",
      "cronExpr": "* * * * *",
      "timezone": "Asia/Shanghai",
      "prompt": "morning summary",
      "enabled": true,
      "runOnce": false,
      "sessionMode": "new_per_run",
      "deliveryMode": "agent",
      "mute": false,
      "silent": false,
      "timeoutMins": 30,
      "maxFailures": 3,
      "createdAt": "{1}",
      "updatedAt": "{1}",
      "failureCount": 0,
      "runHistory": []
    }}
  ],
  "schemaVersion": 2
}}"#,
            job.id, job.created_at
        );
        assert_eq!(text, expected);
        assert_eq!(store.get(&job.id).await.unwrap(), Some(job));
        let reuse = CronJobInput { session_mode: Some(CronSessionMode::Reuse), timezone: Some("+08:00".into()), ..input(1, "x") };
        let job = store.add(reuse).await.unwrap();
        assert_eq!((job.session_mode, job.timezone.as_deref()), (CronSessionMode::Reuse, Some("+08:00")));
    });
}

#[test]
fn reads_jobs_of_older_versions() {
    local(async {
        let (root, _) = fixture();
        let old = |id: &str, run_once: bool| {
            json!({
                "id": id, "chatId": 100, "userId": 200, "cronExpr": "0 9 22 5 *", "prompt": "legacy", "runOnce": run_once,
                "createdAt": "2026-04-29T00:00:00.000Z", "updatedAt": "2026-04-29T00:00:00.000Z",
            })
        };
        let mut explicit = old("abcdef14", true);
        explicit["deliveryMode"] = json!("agent");
        std::fs::write(
            resolve_cron_store_path(root.path()),
            json!({ "schemaVersion": 1, "jobs": [old("abcdef12", true), old("abcdef13", false), explicit] }).to_string(),
        )
        .unwrap();
        let jobs = CronStore::new(root.path(), Some("Asia/Shanghai")).list().await.unwrap();
        assert_eq!(jobs.iter().map(|job| job.delivery_mode.as_str()).collect::<Vec<_>>(), ["notify", "agent", "agent"]);
        assert!(jobs.iter().all(|job| job.timezone.as_deref() == Some("Asia/Shanghai") && job.enabled && job.run_once_execution.is_none()));
    });
}

#[test]
fn explains_an_invalid_file_and_invalid_input() {
    local(async {
        let (root, store) = fixture();
        std::fs::write(resolve_cron_store_path(root.path()), r#"{"jobs":[{"id":"XYZ"}]}"#).unwrap();
        let error = store.list().await.unwrap_err();
        assert!(
            error.message().starts_with("invalid cron store state: [\n") && error.message().contains("cron id must be 8-char lowercase hex"),
            "{}",
            error.message()
        );
        std::fs::remove_file(resolve_cron_store_path(root.path())).unwrap();
        for bad in [CronJobInput { cron_expr: "x".repeat(200), ..input(1, "a") }, input(1, ""), input(1, &"x".repeat(4001))] {
            assert!(store.add(bad).await.unwrap_err().is("ZodError"));
        }
        assert!(store.list().await.unwrap().is_empty());
    });
}

#[test]
fn filters_removes_updates_and_toggles() {
    local(async {
        let (_root, store) = fixture();
        let a = store.add(CronJobInput { description: Some("x".into()), ..input(1, "a") }).await.unwrap();
        store.add(CronJobInput { message_thread_id: Some(4), ..input(1, "topic") }).await.unwrap();
        store.add(input(2, "b")).await.unwrap();
        assert_eq!(store.list_by_chat(1).await.unwrap().len(), 2);
        assert_eq!(store.list_by_conversation(1, None).await.unwrap(), std::slice::from_ref(&a));
        let patch = CronJobUpdate { cron_expr: Some("*/5 * * * *".into()), description: Some(None), timezone: Some("nowhere".into()), ..prompt("b") };
        let updated = store.update(&a.id, patch, None).await.unwrap().unwrap();
        assert_eq!((updated.cron_expr.as_str(), updated.prompt.as_str(), &updated.description, &updated.timezone), ("*/5 * * * *", "b", &None, &a.timezone));
        assert!(updated.updated_at > a.updated_at && updated.created_at == a.created_at);
        assert!(!store.toggle_enabled(&a.id).await.unwrap().unwrap().enabled);
        assert!(store.toggle_enabled(&a.id).await.unwrap().unwrap().enabled);
        assert!(store.toggle_enabled("00000000").await.unwrap().is_none());
        assert!(store.remove(&a.id, None).await.unwrap());
        assert!(!store.remove(&a.id, None).await.unwrap());
    });
}

#[test]
fn revisions_only_grow_and_stale_edits_are_refused() {
    local(async {
        let (root, store) = fixture();
        let other = CronStore::new(root.path(), None);
        let job = store.add(input(1, "summary")).await.unwrap();
        let (first, second) = (store.update(&job.id, prompt("first"), Some(&job.updated_at)), other.update(&job.id, prompt("second"), Some(&job.updated_at)));
        assert_eq!([first.await.is_ok(), second.await.is_ok()].into_iter().filter(|ok| *ok).count(), 1);
        let mut seen = store.get(&job.id).await.unwrap().unwrap().updated_at;
        assert!(seen > job.updated_at);
        for step in 0..6 {
            let next =
                if step % 2 == 0 { store.toggle_enabled(&job.id).await } else { store.record_run(&job.id, success("2026-04-28T10:00:00.000Z"), None).await };
            let next = next.unwrap().unwrap().updated_at;
            assert!(next > seen, "{next} {seen}");
            seen = next;
        }
        conflicts(other.remove(&job.id, Some(&job.updated_at)).await);
        store.remove(&job.id, Some(&seen)).await.unwrap();
        conflicts(other.update(&job.id, prompt("gone"), Some(&seen)).await);
        assert!(other.update(&job.id, prompt("legacy behavior"), None).await.unwrap().is_none());
    });
}

#[test]
fn records_runs_failures_and_a_capped_history() {
    local(async {
        let (_root, store) = fixture();
        let job = store.add(input(1, "a")).await.unwrap();
        let ran = store.record_run(&job.id, success("2026-04-28T10:00:00.000Z"), None).await.unwrap().unwrap();
        assert_eq!(
            (ran.last_run_at.as_deref(), ran.last_success_at.as_deref(), ran.last_error),
            (Some("2026-04-28T10:00:00.000Z"), Some("2026-04-28T10:00:00.000Z"), None)
        );
        for index in 0..12 {
            store.record_run(&job.id, failure(&format!("2026-04-28T11:{index:02}:00.000Z"), &format!("boom-{index}")), None).await.unwrap();
        }
        let failed = store.get(&job.id).await.unwrap().unwrap();
        assert_eq!((failed.failure_count, failed.run_history.len(), failed.last_error.as_deref()), (12, 10, Some("boom-11")));
        assert_eq!(failed.last_success_at.as_deref(), Some("2026-04-28T10:00:00.000Z"));
        assert_eq!(failed.run_history[0], CronRunHistoryEntry { ran_at: "2026-04-28T11:02:00.000Z".into(), success: false, error: Some("boom-2".into()) });
        let recovered = store.record_run(&job.id, success("2026-04-28T12:00:00.000Z"), None).await.unwrap().unwrap();
        assert_eq!((recovered.failure_count, recovered.last_error), (0, None));
        // A run of an older revision is remembered but controls nothing.
        assert!(store.record_run(&job.id, failure("2026-04-28T13:00:00.000Z", "old"), Some(&job.updated_at)).await.unwrap().is_none());
        let kept = store.get(&job.id).await.unwrap().unwrap();
        assert_eq!((kept.failure_count, kept.last_error.as_deref(), kept.run_history.len()), (0, Some("old"), 10));
    });
}

#[test]
fn a_preparation_failure_disables_a_one_shot_unless_it_was_rescheduled() {
    local(async {
        let (_root, store) = fixture();
        let early = || CronRunResult { failed_before_admission: true, ..failure("2026-04-28T13:00:00.000Z", "no channel") };
        let job = store.add(one_shot()).await.unwrap();
        assert_eq!(job.delivery_mode, CronDeliveryMode::Notify);
        assert!(!store.record_run(&job.id, early(), Some(&job.updated_at)).await.unwrap().unwrap().enabled);
        let job = store.add(one_shot()).await.unwrap();
        store.update(&job.id, prompt("moved"), None).await.unwrap();
        assert!(store.record_run(&job.id, early(), Some(&job.updated_at)).await.unwrap().is_none());
        assert!(store.get(&job.id).await.unwrap().unwrap().enabled);
    });
}

#[test]
fn caps_enabled_jobs_per_conversation() {
    local(async {
        let (_root, store) = fixture();
        let disabled = store.add(CronJobInput { enabled: Some(false), ..input(1, "disabled") }).await.unwrap();
        for index in 0..50 {
            store.add(input(1, &format!("p{index}"))).await.unwrap();
        }
        let message = "maximum enabled cron jobs per chat reached (50)";
        assert_eq!(store.add(input(1, "overflow")).await.unwrap_err().message(), message);
        assert_eq!(store.update(&disabled.id, enabled(true), None).await.unwrap_err().message(), message);
        assert_eq!(store.toggle_enabled(&disabled.id).await.unwrap_err().message(), message);
        store.add(input(2, "other chat")).await.unwrap();
        store.add(CronJobInput { message_thread_id: Some(1), ..input(1, "topic") }).await.unwrap();
        store.add(CronJobInput { enabled: Some(false), ..input(1, "off") }).await.unwrap();
    });
}

#[test]
fn concurrent_adds_from_many_stores_all_arrive() {
    local(async {
        let (root, store) = fixture();
        let adds: Vec<_> =
            (0..20).map(|index| if index % 2 == 0 { store.clone() } else { CronStore::new(root.path(), None) }.add(input(1, &format!("p{index}")))).collect();
        let mut ids = HashSet::new();
        for add in adds {
            ids.insert(add.await.unwrap().id);
        }
        assert_eq!((ids.len(), store.list().await.unwrap().len()), (20, 20));
    });
}

#[test]
fn claims_a_one_shot_once_and_releases_or_completes_it() {
    local(async {
        let (root, store) = fixture();
        let other = CronStore::new(root.path(), None);
        let job = store.add(one_shot()).await.unwrap();
        let (first, second) = futures_util::join!(
            store.claim_run_once(&job.id, &job.updated_at, RunOnceTrigger::Manual, None),
            other.claim_run_once(&job.id, &job.updated_at, RunOnceTrigger::Scheduled, None)
        );
        let claimed = match (first, second) {
            (Ok(claimed), Err(error)) | (Err(error), Ok(claimed)) => {
                assert_eq!(error.message(), "schedule_conflict");
                claimed
            }
            outcome => panic!("{outcome:?}"),
        };
        let claim = claimed.run_once_execution.clone().unwrap();
        assert!(!claimed.enabled && claim.status == RunOnceStatus::Started && claim.pid == os::pid() && claim.process_birth.is_some());
        // Windows has no boot id; there the start of the process tells them apart.
        assert_eq!(claim.boot_id.is_some(), cfg!(unix));
        // A live owner keeps its claim.
        assert!(other.recover_run_once_executions().await.unwrap().is_empty());
        store.release_unstarted_run_once(&job.id, "other", &claimed.updated_at).await.unwrap();
        assert!(store.get(&job.id).await.unwrap().unwrap().run_once_execution.is_some());
        store.release_unstarted_run_once(&job.id, &claim.id, &claimed.updated_at).await.unwrap();
        let released = store.get(&job.id).await.unwrap().unwrap();
        assert!(released.enabled && released.run_once_execution.is_none());
        let claimed = store.claim_run_once(&job.id, &released.updated_at, RunOnceTrigger::Scheduled, None).await.unwrap();
        let done = CronRunResult { claim_id: claimed.run_once_execution.map(|claim| claim.id), ..success("2026-04-28T10:00:00.000Z") };
        let finished = store.record_run(&job.id, done, None).await.unwrap().unwrap();
        assert!(!finished.enabled && finished.run_once_execution.is_none());
        // Moving the target of a claimed job arms it again.
        let armed = store.update(&job.id, enabled(true), None).await.unwrap().unwrap();
        store.claim_run_once(&job.id, &armed.updated_at, RunOnceTrigger::Manual, None).await.unwrap();
        let patch = CronJobUpdate { target_at: Some(Some("2099-02-01T00:00:00.000Z".into())), ..CronJobUpdate::default() };
        let moved = store.update(&job.id, patch, None).await.unwrap().unwrap();
        assert!(moved.enabled && moved.run_once_execution.is_none());
    });
}

#[test]
fn recovers_a_dead_owner_as_unconfirmed() {
    local(async {
        let (root, store) = fixture();
        let path = resolve_cron_store_path(root.path());
        let edit = |change: &dyn Fn(&mut Value)| {
            let mut state = tb_js::json::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
            change(&mut state["jobs"][0]["runOnceExecution"]);
            std::fs::write(&path, state.to_string()).unwrap();
        };
        for (name, change) in [
            ("absent", &(|claim: &mut Value| claim["pid"] = dead_pid().into()) as &dyn Fn(&mut Value)),
            ("reused pid", &|claim: &mut Value| claim["processBirth"] = "darwin:1".into()),
            #[cfg(unix)]
            ("other boot", &|claim: &mut Value| claim["bootId"] = "darwin:00000000-0000-4000-8000-000000000000".into()),
        ] {
            let job = store.add(one_shot()).await.unwrap();
            store.claim_run_once(&job.id, &job.updated_at, RunOnceTrigger::Scheduled, None).await.unwrap();
            edit(&|claim| {
                change(claim);
                claim["machineId"] = "win32:00000000-0000-4000-8000-000000000000".into();
            });
            // An owner on another computer cannot be judged from here.
            #[cfg(windows)]
            assert!(store.recover_run_once_executions().await.unwrap().is_empty());
            edit(&|claim| {
                claim.as_object_mut().unwrap().remove("machineId");
            });
            let recovered = CronStore::new(root.path(), None).recover_run_once_executions().await.unwrap();
            assert_eq!(recovered.len(), 1, "{name}");
            let job = &recovered[0];
            assert!(!job.enabled && job.failure_count == 0 && job.last_error.as_ref().unwrap().contains("结果未确认") && job.run_history.len() == 1);
            assert_eq!(job.run_once_execution.as_ref().unwrap().status, RunOnceStatus::Unknown);
            assert!(store.mark_run_once_unconfirmed(&job.id, &job.run_once_execution.as_ref().unwrap().id).await.unwrap().is_none());
            store.remove(&job.id, None).await.unwrap();
        }
    });
}

#[test]
fn cancels_a_claim_waiting_behind_an_earlier_write() {
    local(async {
        let (_root, store) = fixture();
        let job = store.add(one_shot()).await.unwrap();
        let gate = Gate::new(Op::Write, |path| path.contains("cron-jobs.json."));
        let preceding = store.update(&job.id, CronJobUpdate { description: Some(Some("fixture".into())), ..CronJobUpdate::default() }, None);
        gate.reached().await;
        let controller = AbortController::new();
        let outcome = std::rc::Rc::new(RefCell::new(None));
        let tail = store.pending_write.borrow().clone();
        let claim = Promise::start({
            let (store, job, signal, outcome) = (store.clone(), job.clone(), controller.signal(), outcome.clone());
            async move {
                *outcome.borrow_mut() = store.claim_run_once(&job.id, &job.updated_at, RunOnceTrigger::Scheduled, Some(signal)).await.err();
                Ok(())
            }
        });
        while store.pending_write.borrow().same(&tail) {
            sleep(5).await;
        }
        controller.abort_with(JsError::new("cancel queued claim"));
        claim.await.unwrap();
        assert_eq!(outcome.borrow().as_ref().unwrap().message(), "cancel queued claim");
        assert!(!preceding.is_settled());
        // A later write still waits for the one that is running.
        let later = store.toggle_enabled(&job.id);
        sleep(30).await;
        assert!(!later.is_settled());
        gate.open();
        preceding.await.unwrap();
        later.await.unwrap();
        let job = store.get(&job.id).await.unwrap().unwrap();
        assert!(!job.enabled && job.run_once_execution.is_none() && job.description.as_deref() == Some("fixture"));
        assert_eq!(store.claim_run_once(&job.id, "x", RunOnceTrigger::Manual, Some(controller.signal())).await.unwrap_err().message(), "cancel queued claim");
    });
}
