//! `tests/session-manager.test.ts`.
use tb_core_api::ConversationScope;
use tb_runtime::Sessions;
use tb_runtime::session_manager::SESSION_STATE;
use tb_state::session_store::{ResumeState, SessionRecord, SessionStatus};

use crate::support::*;

fn scopes() -> [ConversationScope; 3] {
    [
        ConversationScope { chat_id: 84, ..ConversationScope::default() },
        ConversationScope { chat_id: 84, message_thread_id: Some(5), conversation_key: None },
        ConversationScope::new(84, "lark:owned-reset-fixture"),
    ]
}

#[test]
fn a_reset_never_leads_back_to_the_old_native_session() {
    local(async {
        for scope in scopes() {
            let f = Stored::new();
            // Some engines accept this id as their native session id.
            let first = f.manager.get_or_create_session(&scope).await.unwrap();
            f.manager.bind_session(&scope, &first).await.unwrap();
            assert_eq!(f.manager.get_or_create_session(&scope).await.unwrap(), first);
            assert!(f.manager.clear_session(&scope).await.unwrap());
            assert_eq!(f.manager.get_existing_session(&scope).await.unwrap(), None);
            let fresh = f.manager.get_or_create_session(&scope).await.unwrap();
            assert_ne!(fresh, first);
            assert!(fresh.starts_with("tarobot-84-"), "{fresh}");
        }
    });
}

#[test]
fn names_a_fresh_context_after_its_chat_and_topic() {
    local(async {
        let f = Stored::new();
        let [chat, topic, _] = scopes();
        let id = "[0-9a-f]{8}-[0-9a-f-]{27}$";
        let name = f.manager.get_or_create_session(&chat).await.unwrap();
        assert!(tb_js::Regex::new(&format!("^tarobot-84-{id}"), "").test(&name), "{name}");
        let name = f.manager.get_or_create_session(&topic).await.unwrap();
        assert!(tb_js::Regex::new(&format!("^tarobot-84-topic-5-{id}"), "").test(&name), "{name}");
        // Nothing is stored before the engine confirmed a session.
        assert!(f.store.load().await.unwrap().chats.is_empty());
    });
}

#[test]
fn returns_a_stored_native_id_unchanged() {
    local(async {
        for native in ["thread-123", "telegram-84"] {
            let (f, scope) = (Stored::new(), ConversationScope { chat_id: 84, ..ConversationScope::default() });
            f.manager.bind_session(&scope, native).await.unwrap();
            assert_eq!(f.manager.get_or_create_session(&scope).await.unwrap(), native);
        }
    });
}

#[test]
fn reports_whether_an_unreadable_state_can_be_repaired() {
    local(async {
        let f = Stored::new();
        std::fs::write(f.store.file_path(), "{ not json").unwrap();
        let [scope, ..] = scopes();
        for error in [f.manager.get_or_create_session(&scope).await.unwrap_err(), f.manager.get_existing_session(&scope).await.unwrap_err()] {
            assert!(error.is(SESSION_STATE) && error.name() == SESSION_STATE);
            assert_eq!(error.get("repairable"), Some(true.into()));
            assert_eq!(error.message(), "Session state is unreadable right now. The operator needs to repair session state and retry.");
        }
        assert!(f.manager.is_session_shared("chat:84", "native").await.unwrap_err().is(SESSION_STATE));
    });
}

#[cfg(unix)]
#[test]
fn a_state_without_read_access_is_not_repairable() {
    use std::os::unix::fs::PermissionsExt;
    local(async {
        let f = Stored::new();
        let [scope, ..] = scopes();
        f.manager.bind_session(&scope, "native").await.unwrap();
        std::fs::set_permissions(f.store.file_path(), std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(f.store.file_path()).is_ok() {
            return; // The administrator reads everything.
        }
        let error = f.manager.get_or_create_session(&scope).await.unwrap_err();
        assert_eq!(error.get("repairable"), Some(false.into()));
        assert_eq!(error.message(), "Session state is unavailable right now. The operator needs to restore read access and retry.");
    });
}

#[test]
fn binding_another_session_keeps_the_project_it_continues() {
    local(async {
        let (f, scope) = (Stored::new(), ConversationScope::new(84, "lark:project"));
        let resume =
            ResumeState { session_id: "old".to_owned(), dir_name: "project".to_owned(), workspace_path: "/synthetic/project".to_owned(), symlink_path: None };
        let record = SessionRecord {
            telegram_chat_id: 84,
            conversation_key: scope.conversation_key.clone(),
            codex_session_id: "old".to_owned(),
            status: SessionStatus::Idle,
            updated_at: "2026-01-01T00:00:00.000Z".to_owned(),
            resume: Some(Some(resume.clone())),
            ..SessionRecord::default()
        };
        f.store.upsert(record).await.unwrap();
        f.manager.bind_session(&scope, "new").await.unwrap();
        let stored = f.store.find_by_conversation_key("lark:project").await.unwrap().unwrap();
        assert_eq!((stored.codex_session_id.as_str(), stored.resume_state()), ("new", Some(&resume)));
        // Only another conversation makes a session shared.
        assert!(!f.manager.is_session_shared("lark:project", "new").await.unwrap());
        assert!(f.manager.is_session_shared("lark:other", "new").await.unwrap());
    });
}
