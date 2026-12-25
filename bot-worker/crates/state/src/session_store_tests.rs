use std::cell::Cell;
use std::rc::Rc;

use super::*;
use crate::files::{Op, faults};
use crate::testing::{Gate, Temp, list, local, sleep, temp};
use tb_js::Deferred;

fn record(chat: i64, session: &str) -> SessionRecord {
    SessionRecord {
        telegram_chat_id: chat,
        codex_session_id: session.into(),
        status: SessionStatus::Running,
        updated_at: "2026-04-08T03:00:00.000Z".into(),
        ..SessionRecord::default()
    }
}
fn keyed(key: &str, chat: i64, session: &str) -> SessionRecord {
    SessionRecord { conversation_key: Some(key.into()), ..record(chat, session) }
}
fn fixture() -> (Temp, String, SessionStore) {
    let root = temp("session");
    let path = root.join("session.json");
    let store = SessionStore::new(&path);
    (root, path, store)
}
fn fails(result: Result<impl std::fmt::Debug, JsError>, message: &str) {
    assert_eq!(result.unwrap_err().message(), message);
}

const SOURCE: &str = "lark:source";
fn source() -> SessionRecord {
    SessionRecord { status: SessionStatus::Idle, ..keyed(SOURCE, 7, "native-source") }
}
async fn history() -> (Temp, SessionStore, SessionStore, String) {
    let (root, path, store) = fixture();
    store.upsert(source()).await.unwrap();
    let revision = store.inspect_history(SOURCE).await.unwrap().unwrap().record.history_revision.unwrap();
    (root, store, SessionStore::new(&path), revision)
}
async fn fence(store: &SessionStore) -> Option<String> {
    store.find_by_conversation_key(SOURCE).await.unwrap().unwrap().history_fence.map(|fence| fence.operation_id)
}
fn finalization(destination: SessionRecord) -> SessionHistoryFinalization {
    SessionHistoryFinalization { operation_id: "op1".into(), rewind: false, destination: Some(destination) }
}

#[test]
fn stores_replaces_finds_and_removes_bindings() {
    local(async {
        let (_root, path, store) = fixture();
        assert!(!store.remove_by_chat_id(999).await.unwrap());
        assert!(!std::path::Path::new(&path).exists());
        store.upsert(record(123, "session-1")).await.unwrap();
        assert_eq!(store.find_by_chat_id(123).await.unwrap(), Some(record(123, "session-1")));
        store.upsert(SessionRecord { status: SessionStatus::Queued, ..record(123, "session-2") }).await.unwrap();
        store.upsert(record(200, "thread-b")).await.unwrap();
        assert_eq!(store.load().await.unwrap().chats.iter().map(|chat| chat.codex_session_id.as_str()).collect::<Vec<_>>(), ["session-2", "thread-b"]);
        assert!(store.remove_by_chat_id(123).await.unwrap());
        assert_eq!(store.find_by_chat_id(123).await.unwrap(), None);
        assert_eq!(store.clear_all().await.unwrap(), 1);
        assert_eq!(store.clear_all().await.unwrap(), 0);
        assert!(store.load().await.unwrap().chats.is_empty());
    });
}

#[test]
fn keeps_topics_separate_and_matches_lark_chats_by_number() {
    local(async {
        let (_root, _, store) = fixture();
        for topic in [10, 20] {
            let mut entry = record(-100123, &format!("thread-topic-{topic}"));
            entry.telegram_thread_id = Some(topic);
            store.upsert(entry).await.unwrap();
        }
        let found = store.find_by_conversation_key("chat:-100123:topic:20").await.unwrap().unwrap();
        assert_eq!((found.codex_session_id.as_str(), found.conversation_key.as_deref()), ("thread-topic-20", Some("chat:-100123:topic:20")));
        assert_eq!(store.find_by_chat_id(-100123).await.unwrap(), None);
        store.upsert(keyed("lark:oc_fixture", 4242, "lark-thread")).await.unwrap();
        assert!(store.remove_by_chat_id(4242).await.unwrap());
        store.upsert(keyed("weixin:x", 4343, "other")).await.unwrap();
        assert!(!store.remove_by_chat_id(4343).await.unwrap());
        assert!(store.remove_by_conversation_key("weixin:x").await.unwrap());
    });
}

#[test]
fn concurrent_writes_from_one_and_from_many_stores_all_arrive() {
    local(async {
        let (_root, path, store) = fixture();
        let stores = [store.clone(), store.clone(), SessionStore::new(&path), SessionStore::new(&path)];
        let writes: Vec<_> = stores.iter().zip(101..).map(|(store, chat)| store.upsert(record(chat, &format!("session-{chat}")))).collect();
        for write in writes {
            write.await.unwrap();
        }
        assert_eq!(store.load().await.unwrap().chats.len(), 4);
    });
}

#[test]
fn readers_wait_behind_a_clear_and_update_transaction() {
    local(async {
        let (_root, path, writer) = fixture();
        writer.upsert(record(123, "session-1")).await.unwrap();
        let (started, gate) = (Deferred::new(), Deferred::new());
        let (signal, wait) = (started.clone(), gate.promise());
        let transaction = writer.clear_all_then(move || async move {
            signal.resolve(());
            wait.await?;
            Ok("done")
        });
        started.promise().await.unwrap();
        let reader = SessionStore::new(&path);
        let read = Promise::start(async move { reader.load().await });
        sleep(50).await;
        assert!(!read.is_settled());
        gate.resolve(());
        assert_eq!(transaction.await.unwrap(), ClearedSessions { removed_count: 1, result: "done" });
        assert!(read.await.unwrap().chats.is_empty());
    });
}

#[test]
fn restores_bindings_when_the_paired_update_fails() {
    local(async {
        let (root, path, store) = fixture();
        store.upsert(record(123, "original")).await.unwrap();
        let before = store.load().await.unwrap();
        fails(store.clear_all_then(|| async { Err::<(), _>(JsError::new("config disk failure")) }).await, "config disk failure");
        assert_eq!(store.load().await.unwrap(), before);
        let blocked = Rc::new(Cell::new(false));
        let flag = blocked.clone();
        let _hook =
            faults::install(move |op, _| (op == Op::Rename && flag.get()).then(|| faults::fail(JsError::new("disk full").with_code("ENOSPC"))).flatten());
        let error = store
            .clear_all_then(move || async move {
                blocked.set(true);
                Err::<(), _>(JsError::new("config disk failure"))
            })
            .await
            .unwrap_err();
        assert!(error.is("AggregateError"));
        assert_eq!(error.message(), "session bindings could not be restored after a failed update");
        assert_eq!(error.data::<Vec<JsError>>().unwrap().iter().map(JsError::message).collect::<Vec<_>>(), ["config disk failure", "disk full"]);
        assert_eq!(list(root.path()), ["session.json"]);
        assert!(std::fs::read_to_string(path).unwrap().contains("\"chats\": []"));
    });
}

#[test]
fn rejects_corrupt_records_and_strips_unknown_fields() {
    local(async {
        let (_root, path, store) = fixture();
        let put = |chat: &str, status: &str, extra: &str| {
            std::fs::write(
                &path,
                format!(r#"{{"chats":[{{"telegramChatId":{chat},"codexSessionId":"s","status":"{status}","updatedAt":"2026-04-08T03:00:00.000Z"{extra}}}]}}"#),
            )
            .unwrap();
        };
        put("123", "not-a-real-status", "");
        fails(store.load().await, "invalid session state");
        put("123.5", "running", "");
        fails(store.load().await, "invalid session state");
        put("123.0", "running", r#","rogue":true,"resume":null"#);
        let state = store.load().await.unwrap();
        assert_eq!(state.chats, [SessionRecord { resume: Some(None), ..record(123, "s") }]);
        store.upsert(record(5, "t")).await.unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"resume\": null") && !text.contains("rogue") && text.ends_with("],\n  \"schemaVersion\": 2\n}"), "{text}");
    });
}

#[test]
fn reports_unreadable_state_and_recovers_only_from_corruption() {
    local(async {
        let (root, path, store) = fixture();
        std::fs::write(&path, "{not valid json").unwrap();
        let unreadable =
            |repairable| SessionInspection { state: SessionState::default(), warning: Some(SESSION_STATE_UNREADABLE_WARNING), repairable: Some(repairable) };
        assert_eq!(store.inspect().await.unwrap(), unreadable(true));
        assert_eq!(store.find_by_chat_id_safe(1).await.unwrap().warning, Some("session state unreadable"));
        let hook = faults::install(|op, _| (op == Op::Read).then(|| faults::fail(JsError::new("permission denied").with_code("EACCES"))).flatten());
        assert_eq!(store.inspect().await.unwrap(), unreadable(false));
        assert!(store.remove_by_chat_id_recovering(123).await.unwrap_err().has_code("EACCES"));
        drop(hook);
        assert_eq!(store.remove_by_chat_id_recovering(123).await.unwrap(), RecoveredRemoval { removed: false, repaired: true });
        assert!(store.load().await.unwrap().chats.is_empty());
        let backups: Vec<_> = list(root.path()).into_iter().filter(|name| name.starts_with("session.json.")).collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read_to_string(root.join(&backups[0])).unwrap(), "{not valid json");
        store.upsert(record(1, "s")).await.unwrap();
        assert_eq!(store.remove_by_chat_id_recovering(1).await.unwrap(), RecoveredRemoval { removed: true, repaired: false });
    });
}

#[test]
fn keeps_an_upsert_that_arrives_during_corruption_recovery() {
    local(async {
        let (_root, path, store) = fixture();
        std::fs::write(&path, "{not valid json").unwrap();
        let gate = Gate::new(Op::Rename, move |from| from == path);
        let recovery = store.remove_by_chat_id_recovering(123);
        gate.reached().await;
        let upsert = store.upsert(record(456, "concurrent"));
        sleep(50).await;
        gate.open();
        recovery.await.unwrap();
        upsert.await.unwrap();
        assert_eq!(store.find_by_chat_id(456).await.unwrap().unwrap().codex_session_id, "concurrent");
    });
}

#[test]
fn reset_repairs_a_corrupt_file() {
    local(async {
        let (_root, store, _, _) = history().await;
        std::fs::write(store.file_path(), "{invalid json").unwrap();
        store.reset().await.unwrap();
        assert!(store.load().await.unwrap().chats.is_empty());
    });
}

#[test]
fn enrolls_a_binding_once_and_advances_revisions_across_stores() {
    local(async {
        let (_root, store, second, revision) = history().await;
        let initial = store.inspect_history(SOURCE).await.unwrap().unwrap();
        assert_eq!(second.inspect_history(SOURCE).await.unwrap().unwrap(), initial);
        assert!(second.inspect_history("lark:none").await.unwrap().is_none());
        second.upsert(source()).await.unwrap();
        let next = store.inspect_history(SOURCE).await.unwrap().unwrap().record;
        assert_eq!(next.history_generation, initial.record.history_generation);
        assert_ne!(next.history_revision, initial.record.history_revision);
        // Rebinding away and back is a different binding.
        store.upsert(SessionRecord { codex_session_id: "other".into(), ..source() }).await.unwrap();
        store.upsert(source()).await.unwrap();
        assert_ne!(store.inspect_history(SOURCE).await.unwrap().unwrap().record.history_generation, initial.record.history_generation);
        fails(store.reserve_history(SOURCE, &revision, "op1").await, "history_source_changed");
    });
}

#[test]
fn a_fence_blocks_every_replacement_until_a_definite_outcome() {
    local(async {
        let (_root, store, second, revision) = history().await;
        store.reserve_history(SOURCE, &revision, "op1").await.unwrap();
        let pending = "history_outcome_pending";
        assert!(second.upsert(source()).await.unwrap_err().is("SessionHistoryPendingError"));
        fails(second.upsert(SessionRecord { conversation_key: Some("lark:alias".into()), telegram_chat_id: 9, ..source() }).await, pending);
        fails(second.remove_by_conversation_key(SOURCE).await, pending);
        fails(second.remove_by_chat_id(7).await, pending);
        fails(second.clear_all().await, pending);
        fails(second.clear_all_then(|| async { Ok(()) }).await, pending);
        fails(second.reset().await, pending);
        assert_eq!(fence(&second).await.as_deref(), Some("op1"));
        fails(second.release_history(SOURCE, "wrong").await, "history_source_changed");
        second.release_history(SOURCE, "op1").await.unwrap();
        second.release_history(SOURCE, "op1").await.unwrap();
        assert_eq!(store.inspect_history(SOURCE).await.unwrap().unwrap().record.history_revision.as_ref(), Some(&revision));
        second.upsert(SessionRecord { codex_session_id: "allowed".into(), ..source() }).await.unwrap();
    });
}

#[test]
fn refuses_shared_sessions() {
    local(async {
        let (_root, store, second, revision) = history().await;
        second.upsert(SessionRecord { conversation_key: Some("lark:alias".into()), telegram_chat_id: 8, ..source() }).await.unwrap();
        assert!(store.inspect_history(SOURCE).await.unwrap().unwrap().shared);
        fails(store.reserve_history(SOURCE, &revision, "op1").await, "history_shared_session");
    });
}

#[test]
fn commits_a_fork_once_and_refuses_occupied_destinations() {
    local(async {
        let (_root, store, second, revision) = history().await;
        let fork = |key: &str, chat, session: &str| SessionRecord { status: SessionStatus::Idle, ..keyed(key, chat, session) };
        store.upsert(fork("lark:destination", 9, "occupied")).await.unwrap();
        store.reserve_history(SOURCE, &revision, "op1").await.unwrap();
        fails(store.finalize_history(SOURCE, finalization(fork("lark:destination", 9, "new"))).await, "history_destination_exists");
        fails(store.finalize_history(SOURCE, finalization(fork("lark:fork", 10, "occupied"))).await, "history_destination_exists");
        assert_eq!(fence(&store).await.as_deref(), Some("op1"));
        let input = finalization(fork("lark:fork", 10, "native-fork"));
        let result = store.finalize_history(SOURCE, input.clone()).await.unwrap();
        assert_eq!(result, revision);
        assert_eq!(second.finalize_history(SOURCE, input).await.unwrap(), result);
        assert_eq!(store.find_by_conversation_key(SOURCE).await.unwrap().unwrap().codex_session_id, "native-source");
        assert_eq!(store.find_by_conversation_key("lark:fork").await.unwrap().unwrap().codex_session_id, "native-fork");
        assert_eq!(store.load().await.unwrap().chats.len(), 3);
        fails(second.finalize_history(SOURCE, finalization(fork("lark:fork", 10, "wrong"))).await, "history_request_conflict");
    });
}

#[test]
fn a_confirmed_rewind_advances_the_revision_only() {
    local(async {
        let (_root, store, _, _) = history().await;
        let resume =
            ResumeState { session_id: "native-source".into(), dir_name: "fixture".into(), workspace_path: "/fixture/workspace".into(), symlink_path: None };
        store.upsert(SessionRecord { resume: Some(Some(resume.clone())), ..source() }).await.unwrap();
        let before = store.inspect_history(SOURCE).await.unwrap().unwrap().record;
        store.reserve_history(SOURCE, before.history_revision.as_ref().unwrap(), "op1").await.unwrap();
        store.finalize_history(SOURCE, SessionHistoryFinalization { operation_id: "op1".into(), rewind: true, destination: None }).await.unwrap();
        let after = store.inspect_history(SOURCE).await.unwrap().unwrap().record;
        assert_eq!((&after.history_generation, after.resume_state(), &after.history_fence), (&before.history_generation, Some(&resume), &None));
        assert_ne!(after.history_revision, before.history_revision);
    });
}
