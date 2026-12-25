//! From `tests/conversation-resume.test.ts`; the rest by the results of the
//! original on files and folders.
use std::cell::Cell;

use tb_js::json::{self, Value, ValueExt};
use tb_js::obj;

use super::*;
use crate::testing::{Temp, assert_same, local, recorded};
use tb_config::instance_config::load_instance_config;

fn legacy(session: &str) -> ResumeState {
    let link = Some("/tmp/owner-project-link".to_owned());
    ResumeState { session_id: session.to_owned(), dir_name: "owner-project".to_owned(), workspace_path: "/tmp/owner-project".to_owned(), symlink_path: link }
}

fn chats(state: &Temp, sessions: &[&str]) -> SessionStore {
    let chat = |(index, session): (usize, &&str)| obj! { "telegramChatId": index, "conversationKey": format!("lark:gw_{index}"), "codexSessionId": *session, "status": "idle", "updatedAt": "2026-10-02T00:00:00.000Z" };
    let chats: Vec<Value> = sessions.iter().enumerate().map(chat).collect();
    SessionStore::new(&state.write("session.json", json::stringify(&obj! { "chats": chats })))
}

async fn resumes(store: &SessionStore) -> Vec<Option<ResumeState>> {
    store.load().await.unwrap().chats.into_iter().map(|record| record.resume.flatten()).collect()
}

#[test]
fn preserves_the_legacy_workspace_for_every_existing_conversation() {
    local(async {
        let state = Temp::new();
        let store = chats(&state, &["session-owner", "session-other"]);
        assert!(migrate_legacy_conversation_resume(&store, Some(&legacy("session-owner"))).await.unwrap());
        assert_eq!(resumes(&store).await, [Some(legacy("session-owner")), Some(ResumeState { symlink_path: None, ..legacy("session-other") })]);
    });
}

#[test]
fn migrates_existing_sessions_when_the_legacy_owner_is_no_longer_recorded() {
    local(async {
        let state = Temp::new();
        let store = chats(&state, &["different"]);
        assert!(migrate_legacy_conversation_resume(&store, Some(&legacy("missing"))).await.unwrap());
        assert_eq!(resumes(&store).await, [Some(ResumeState { symlink_path: None, ..legacy("different") })]);
    });
}

#[test]
fn keeps_the_legacy_field_until_a_session_can_own_its_workspace() {
    local(async {
        let state = Temp::new();
        let store = chats(&state, &[]);
        let before = state.read("session.json");
        assert!(!migrate_legacy_conversation_resume(&store, Some(&legacy("missing"))).await.unwrap());
        assert!(!migrate_legacy_conversation_resume(&store, None).await.unwrap());
        assert_eq!(state.read("session.json"), before);
    });
}

#[test]
fn scopes_the_settings_to_one_conversation_like_the_original() {
    local(async {
        for (index, case) in recorded("resumed").iter().enumerate() {
            let state = Temp::of(case);
            let mut config = load_instance_config(state.path()).await;
            apply_conversation_resume_scope(state.path(), case.str_prop("key").unwrap(), &mut config).await.unwrap();
            let stored = |name: &str| json::parse(&state.read(name)).unwrap_or_default();
            let port = obj! { "resume": tb_js::json!(config.resume), "config": stored("config.json"), "sessions": stored("session.json") };
            let original = obj! { "resume": case["resume"].clone(), "config": case["config"].clone(), "sessions": case["sessions"].clone() };
            assert_same(format_args!("case {index}"), &state.masked(&port), &json::stringify(&original));
        }
    });
}

#[test]
fn chooses_the_folder_of_a_turn_like_the_original() {
    local(async {
        for case in recorded("workspaces") {
            let tree = obj! { "files": obj! { "file": "x" }, "dirs": ["present", "own", "configured"] };
            let state = Temp::of(&tree);
            if case["managed"] == Value::Bool(true) {
                std::fs::create_dir(state.join("workspace")).unwrap();
            }
            let place = |key: &str| case.str_prop(key).map(|name| if name.is_empty() { String::new() } else { state.join(name) });
            let config = InstanceConfig {
                engine: Engine::from_name(case.str_prop("engine").unwrap()).unwrap(),
                workspace_path: place("configured"),
                resume: place("saved").map(|workspace_path| instance_config::ResumeState {
                    session_id: "s".to_owned(),
                    dir_name: "d".to_owned(),
                    workspace_path,
                    symlink_path: None,
                }),
                ..InstanceConfig::default()
            };
            let asked = Cell::new(0);
            let own = || {
                asked.set(asked.get() + 1);
                let own = place("own");
                async { Ok(own) }
            };
            let result = match resolve_conversation_turn_workspace(state.path(), &config, own, place("override").as_deref()).await {
                Ok(folder) => obj! { "folder": folder },
                Err(error) => obj! { "error": error.name(), "cause": error.cause().and_then(|cause| cause.code().map(str::to_owned)) },
            };
            let original = obj! { "asked": case["asked"].clone(), "result": case["result"].clone() };
            assert_same(&case, &state.masked(&obj! { "asked": asked.get(), "result": result }), &json::stringify(&original));
        }
    });
}
