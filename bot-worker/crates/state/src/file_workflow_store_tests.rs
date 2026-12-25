use super::*;
use crate::files::{Op, faults};
use crate::testing::{Gate, Temp, list, local, sleep, temp};
use FileWorkflowKind::{Archive, Document};
use FileWorkflowStatus::{AwaitingContinue, Completed, Failed, Preparing, Processing};

fn fixture() -> (Temp, FileWorkflowStore) {
    let root = temp("workflow");
    let store = FileWorkflowStore::new(root.path());
    (root, store)
}
fn record(id: &str, kind: FileWorkflowKind, status: FileWorkflowStatus, minute: u32) -> FileWorkflowRecord {
    let at = format!("2026-04-10T00:{minute:02}:00.000Z");
    FileWorkflowRecord {
        upload_id: id.into(),
        chat_id: 100,
        user_id: 100,
        kind,
        status,
        source_files: vec![format!("{id}.dat")],
        derived_files: vec![],
        summary: id.into(),
        summary_message_id: None,
        extracted_path: None,
        created_at: at.clone(),
        updated_at: at,
    }
}
fn with_message(record: FileWorkflowRecord, message: i64) -> FileWorkflowRecord {
    FileWorkflowRecord { summary_message_id: Some(message), ..record }
}
fn ids(records: Vec<FileWorkflowRecord>) -> Vec<String> {
    records.into_iter().map(|record| record.upload_id).collect()
}
fn chat() -> FileWorkflowListFilter {
    FileWorkflowListFilter { chat_id: Some(100), status: None }
}
async fn status(store: &FileWorkflowStore, id: &str) -> FileWorkflowStatus {
    store.find(id).await.unwrap().unwrap().status
}

#[test]
fn settles_a_claim_once() {
    local(async {
        for (outcome, expected) in
            [(FileWorkflowOutcome::NotStarted, AwaitingContinue), (FileWorkflowOutcome::Failed, Failed), (FileWorkflowOutcome::Delivered, Completed)]
        {
            let (_root, store) = fixture();
            store.append(record("archive", Archive, Processing, 0)).await.unwrap();
            for outcome in [outcome, FileWorkflowOutcome::Failed] {
                store.settle_processing("archive", outcome).await.unwrap();
                let settled = store.find("archive").await.unwrap().unwrap();
                assert_eq!(settled.status, expected);
                assert_eq!(settled.summary.matches("no automatic replay").count(), usize::from(expected == Failed));
            }
        }
        let (_root, store) = fixture();
        store.append(record("document", Document, Preparing, 0)).await.unwrap();
        store.settle_processing("document", FileWorkflowOutcome::NotStarted).await.unwrap();
        assert_eq!(status(&store, "document").await, Failed);
    });
}

#[test]
fn prunes_old_finished_records_only() {
    local(async {
        let (_root, store) = fixture();
        let at = |ago: i64| time::iso(now_ms() - ago);
        let recent = |id: &str, status, at: String| FileWorkflowRecord { updated_at: at, ..record(id, Document, status, 0) };
        for record in [
            recent("stale-completed", Completed, at(FILE_WORKFLOW_TERMINAL_RETENTION_MS + 1)),
            recent("stale-active", Processing, at(FILE_WORKFLOW_TERMINAL_RETENTION_MS + 1)),
            recent("stale-waiting", AwaitingContinue, at(FILE_WORKFLOW_TERMINAL_RETENTION_MS + 1)),
            recent("recent-failed", Failed, at(60_000)),
            recent("trigger", Processing, at(60_000)),
        ] {
            store.append(record).await.unwrap();
        }
        let updated = store.update("trigger", |record| record.status = Completed).await.unwrap().unwrap();
        assert!(updated.updated_at > at(30_000));
        let mut left = ids(store.list(FileWorkflowListFilter::default()).await.unwrap());
        left.sort();
        assert_eq!(left, ["recent-failed", "stale-active", "stale-waiting", "trigger"]);
        assert!(store.update("missing", |_| panic!("no such record")).await.unwrap().is_none());

        // The number of finished records is capped as well; the oldest go.
        let mut state = FileWorkflowState::default();
        state.records.extend((0..502).map(|index| recent(&format!("r{index}"), Completed, at(60_000 - index))));
        assert!(state.prune_terminal());
        assert_eq!((state.records.len(), state.records[0].upload_id.as_str()), (500, "r2"));
    });
}

#[test]
fn lists_finds_filters_and_removes() {
    local(async {
        let (root, store) = fixture();
        store.append(record("one", Archive, AwaitingContinue, 0)).await.unwrap();
        store.append(record("two", Document, Failed, 1)).await.unwrap();
        store.append(FileWorkflowRecord { chat_id: 200, ..record("three", Document, Failed, 2) }).await.unwrap();
        assert_eq!(ids(store.list(chat()).await.unwrap()), ["two", "one"]);
        assert_eq!(ids(store.list(FileWorkflowListFilter { status: Some(Failed), chat_id: None }).await.unwrap()), ["three", "two"]);
        assert_eq!(store.find_safe("three").await.unwrap().0.unwrap().chat_id, 200);
        assert!(store.remove("one").await.unwrap());
        assert!(!store.remove("one").await.unwrap());
        assert_eq!(store.remove_recovering("two").await.unwrap(), (true, false));
        let text = std::fs::read_to_string(resolve_file_workflow_state_path(root.path())).unwrap();
        assert!(text.starts_with("{\n  \"schemaVersion\": 2,\n  \"records\": [\n    {\n      \"uploadId\": \"three\",\n      \"chatId\": 200,"), "{text}");
        store.reset().await.unwrap();
        assert!(store.load().await.unwrap().records.is_empty());
    });
}

#[test]
fn fails_stale_or_interrupted_work_but_not_waiting_archives() {
    local(async {
        let (_root, store) = fixture();
        for entry in [
            record("processing", Document, Processing, 0),
            FileWorkflowRecord { summary: String::new(), ..record("preparing", Archive, Preparing, 0) },
            record("later", Document, Processing, 45),
            record("waiting", Archive, AwaitingContinue, 0),
        ] {
            store.append(entry).await.unwrap();
        }
        let cutoff = time::parse("2026-04-10T00:30:00.000Z").unwrap();
        assert_eq!(store.fail_stale_processing(cutoff, "stale startup cleanup").await.unwrap(), 2);
        assert_eq!(store.find("processing").await.unwrap().unwrap().summary, "processing\n\nstale startup cleanup");
        assert_eq!(store.find("preparing").await.unwrap().unwrap().summary, "stale startup cleanup");
        assert_eq!((status(&store, "later").await, status(&store, "waiting").await), (Processing, AwaitingContinue));
        assert_eq!(store.fail_interrupted_processing(FILE_WORKFLOW_RESTART_SUMMARY).await.unwrap(), 1);
        assert_eq!(store.fail_interrupted_processing(FILE_WORKFLOW_RESTART_SUMMARY).await.unwrap(), 0);
        assert_eq!((status(&store, "later").await, status(&store, "waiting").await), (Failed, AwaitingContinue));
    });
}

#[test]
fn claims_the_archive_that_is_meant() {
    local(async {
        let (_root, store) = fixture();
        store.append(with_message(record("one", Archive, AwaitingContinue, 0), 41)).await.unwrap();
        store.append(with_message(record("two", Archive, AwaitingContinue, 1), 42)).await.unwrap();
        store.append(with_message(record("three", Archive, Failed, 2), 43)).await.unwrap();
        let by_message = |message| ArchiveTarget { chat_id: 100, summary_message_id: Some(message), upload_id: None };
        let by_upload = |id: &str| ArchiveTarget { chat_id: 100, upload_id: Some(id.into()), summary_message_id: None };
        assert_eq!(store.get_awaiting_archive_by_summary_message_id(100, 41).await.unwrap().unwrap().upload_id, "one");
        assert!(store.get_awaiting_archive_by_summary_message_id(100, 43).await.unwrap().is_none());
        assert_eq!(store.get_awaiting_archive(100, "two").await.unwrap().unwrap().upload_id, "two");
        assert_eq!(store.get_latest_awaiting_archive(100).await.unwrap().unwrap().upload_id, "two");
        assert_eq!(store.get_archive_continuation_target(&by_message(43)).await.unwrap().unwrap().status, Failed);
        assert!(store.get_archive_continuation_target(&ArchiveTarget { chat_id: 100, ..ArchiveTarget::default() }).await.unwrap().is_none());
        assert_eq!(store.begin_archive_continuation(by_upload("three")).await.unwrap().unwrap().upload_id, "three");
        // A stale message never falls back to the latest archive.
        assert!(store.begin_archive_continuation(by_message(99)).await.unwrap().is_none());
        assert_eq!(store.begin_archive_continuation(by_message(41)).await.unwrap().unwrap().status, Processing);
        assert!(store.begin_archive_continuation(by_message(41)).await.unwrap().is_none());
        let latest = ArchiveTarget { chat_id: 100, ..ArchiveTarget::default() };
        assert_eq!(store.begin_archive_continuation(latest.clone()).await.unwrap().unwrap().upload_id, "two");
        store.settle_processing("two", FileWorkflowOutcome::Failed).await.unwrap();
        assert!(store.begin_archive_continuation(latest).await.unwrap().is_none());
    });
}

#[test]
fn rejects_bad_records_and_strips_unknown_fields() {
    local(async {
        let (root, store) = fixture();
        let good = serde_json::to_value(record("one", Archive, AwaitingContinue, 0)).unwrap();
        let put = |key: &str, value: tb_js::Value| {
            let mut entry = good.clone();
            entry[key] = value;
            std::fs::write(resolve_file_workflow_state_path(root.path()), tb_js::json!({ "records": [entry] }).to_string()).unwrap();
        };
        for (key, value) in [("createdAt", "2026-04-10 00:00:00.000Z".into()), ("chatId", 100.5.into()), ("status", "unknown".into())] {
            put(key, value);
            assert_eq!(store.load().await.unwrap_err().message(), "invalid file workflow state");
        }
        put("rogue", true.into());
        assert_eq!(store.load().await.unwrap().records, [record("one", Archive, AwaitingContinue, 0)]);
    });
}

#[test]
fn concurrent_changes_all_arrive_and_respect_the_cap() {
    local(async {
        let (root, store) = fixture();
        let stores = [store.clone(), store.clone(), FileWorkflowStore::new(root.path())];
        let writes: Vec<_> = (0..12).map(|index| stores[index % 3].append(record(&format!("upload-{index}"), Document, Processing, index as u32))).collect();
        for write in writes {
            write.await.unwrap();
        }
        assert_eq!(ids(store.list(chat()).await.unwrap()), (0..12).rev().map(|index| format!("upload-{index}")).collect::<Vec<_>>());
        let (update, remove) = (store.update("upload-0", |record| record.summary = "updated".into()), store.remove("upload-1"));
        assert!(update.await.unwrap().is_some() && remove.await.unwrap());
        assert_eq!(store.find("upload-0").await.unwrap().unwrap().summary, "updated");
        let (first, second) = (
            store.append_if_chat_below_active_limit(record("a", Document, Processing, 0), 12),
            store.append_if_chat_below_active_limit(record("b", Document, Processing, 0), 12),
        );
        assert_eq!((first.await.unwrap(), second.await.unwrap()), (true, false));
    });
}

#[test]
fn recovers_from_corruption_but_not_from_denied_access() {
    local(async {
        let (root, store) = fixture();
        let path = resolve_file_workflow_state_path(root.path());
        let hook = faults::install(|op, _| (op == Op::Read).then(|| faults::fail(JsError::new("permission denied").with_code("EPERM"))).flatten());
        assert_eq!(store.inspect().await.unwrap().warning, Some("file workflow state unreadable"));
        assert!(store.remove_recovering("x").await.unwrap_err().has_code("EPERM"));
        drop(hook);
        std::fs::write(&path, "{not valid json").unwrap();
        assert_eq!(store.inspect().await.unwrap().warning, Some("file workflow state unreadable"));
        let gate = Gate::new(Op::Rename, move |from| from == path);
        let recovery = store.remove_recovering("missing");
        gate.reached().await;
        let append = store.append(record("concurrent", Document, Processing, 0));
        sleep(50).await;
        gate.open();
        assert_eq!(recovery.await.unwrap(), (false, true));
        append.await.unwrap();
        assert!(store.find("concurrent").await.unwrap().is_some());
        let backups: Vec<_> = list(root.path()).into_iter().filter(|name| name.starts_with("file-workflow.json.")).collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read_to_string(root.join(&backups[0])).unwrap(), "{not valid json");
    });
}
