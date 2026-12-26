//! Rules that need time to pass, work that never ends or a file that cannot be
//! written; everything else is in the recorded comparisons.
use std::cell::RefCell;
use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::Scheduler;
use tb_js::{AbortController, Res, Value, json, obj, time};
use tb_state::session_store::SessionStore;

use super::scripted::{Script, message};
use super::{TempDir, local};
use crate::commands::handle_core_simple_command;
use crate::commands::outside::scripted::set_local_sessions;
use crate::shared::session_commands::{make_resume_scans_older, release_conversation_sessions};

fn bot(config: &str) -> TempDir {
    let state = TempDir::new();
    std::fs::write(state.join("config.json"), config).unwrap();
    state
}

#[test]
fn a_scan_can_be_picked_from_for_ten_minutes() {
    local(async {
        let state = bot(r#"{"engine":"claude","locale":"en"}"#);
        let session = json!({ "sessionId": "session-1", "dirName": "project-a", "workspacePath": state.path(), "modifiedAt": "2026-04-19T09:55:00.000Z", "displayName": "project-a" });
        let script = Script::new(json!({ "recentClaude": [[session]] }));
        set_local_sessions(script.local_sessions());
        let input = script.input(state.path());
        let send = async |text: &str| {
            script.sends.borrow_mut().clear();
            handle_core_simple_command(&input, &mut message(&Value::Null, text), text).await.unwrap();
            json::stringify(&*script.sends.borrow())
        };
        send("/resume").await;
        make_resume_scans_older(9 * 60_000);
        assert!(send("/resume 1").await.contains("Attached session: session-1"));
        send("/resume").await;
        make_resume_scans_older(11 * 60_000);
        assert!(send("/resume 1").await.contains("Invalid selection. Send /resume first to scan."));
    });
}

#[test]
fn conversations_that_were_put_away_release_sessions_no_other_one_uses() {
    local(async {
        let state = TempDir::new();
        let chat = |number: i64, session: &str, previous: Value| {
            let previous = if previous.is_null() { json!({}) } else { json!({ "suspendedPrevious": { "sessionId": previous, "resume": null } }) };
            obj! { ..previous.as_object().unwrap().clone(), "telegramChatId": number, "conversationKey": format!("conv-{number}"), "codexSessionId": session, "status": "idle", "updatedAt": "2026-12-25T00:00:00.000Z" }
        };
        let none = Value::Null;
        let chats = json!([
            chat(1, "ses_a", none.clone()),
            chat(2, "ses_shared", none.clone()),
            chat(3, "ses_shared", none.clone()),
            chat(4, "ses_d", json!("ses_e")),
            chat(5, "ses_e", none),
            chat(6, "ses_f", json!("ses_g"))
        ]);
        let file = state.join("session.json");
        std::fs::write(&file, json::stringify(&json!({ "chats": chats }))).unwrap();
        let sessions = SessionStore::new(&file);
        let release = async |keys: &[&str]| {
            let (released, keys) = (RefCell::new(Vec::new()), keys.iter().map(|key| (*key).to_owned()).collect::<Vec<_>>());
            release_conversation_sessions(&sessions, &keys, |id| released.borrow_mut().push(id.to_owned())).await.unwrap();
            released.into_inner()
        };
        assert_eq!(release(&["conv-1", "conv-9"]).await, ["ses_a"]);
        assert!(release(&["conv-2"]).await.is_empty());
        assert_eq!(release(&["conv-2", "conv-3"]).await, ["ses_shared", "ses_shared"]);
        assert!(release(&["conv-5"]).await.is_empty());
        assert_eq!(release(&["conv-4"]).await, ["ses_d"]);
        assert_eq!(release(&["conv-6"]).await, ["ses_f", "ses_g"]);
        // Its record stays, so that the conversation can come back.
        assert_eq!(sessions.inspect().await.unwrap().state.chats.len(), 6);
    });
}

/// A schedule whose run never ends.
struct Endless;

#[async_trait(?Send)]
impl Scheduler for Endless {
    async fn refresh(&self) -> Res {
        Ok(())
    }
    async fn run_job_now(&self, _job_id: &str) -> Res<bool> {
        std::future::pending().await
    }
}

#[test]
fn a_run_by_hand_answers_before_the_run_ends() {
    local(async {
        let state = bot(r#"{"engine":"claude","locale":"en"}"#);
        let script = Script::new(Value::Null);
        let input = script.input(state.path());
        input.runtime.scheduler.replace(Some(Rc::new(Endless)));
        let send = async |text: &str| handle_core_simple_command(&input, &mut message(&Value::Null, text), text).await.unwrap();
        send("/cron add 0 9 * * * report").await;
        let jobs = json::parse(&std::fs::read_to_string(state.join("cron-jobs.json")).unwrap()).unwrap();
        let id = jobs["jobs"][0]["id"].as_str().unwrap().to_owned();
        script.sends.borrow_mut().clear();
        let run = format!("/cron run {id}");
        tokio::select! {
            handled = send(&run) => assert!(handled),
            () = time::sleep(2000) => panic!("/cron run waits for the run"),
        }
        assert_eq!(script.sends.borrow().len(), 2);
    });
}

#[test]
fn a_stop_reaches_a_command_that_runs_in_the_engine() {
    local(async {
        let state = bot(r#"{"engine":"claude","locale":"en"}"#);
        let script = Script::new(Value::Null);
        let mut input = script.input(state.path());
        let mut normalized = message(&Value::Null, "/compact");
        handle_core_simple_command(&input, &mut normalized, "/compact").await.unwrap();
        assert!(!json::stringify(&*script.calls.borrow()).contains("abortSignal"));
        input.abort_signal = Some(AbortController::new().signal());
        handle_core_simple_command(&input, &mut normalized, "/compact").await.unwrap();
        assert!(json::stringify(&*script.calls.borrow()).contains(r#""abortSignal":"<signal>""#));
    });
}

/// `core-engine-switch.test.ts`: the sessions go first, so a Bot never talks to
/// a new engine with the sessions of the old one.
#[test]
fn the_engine_stays_when_the_sessions_cannot_be_cleared() {
    local(async {
        let state = bot(r#"{"engine":"claude","locale":"en","model":"opus"}"#);
        // A folder in the place of the file can neither be read nor replaced.
        std::fs::create_dir(state.join("session.json")).unwrap();
        std::fs::write(state.join("session.json/kept"), "x").unwrap();
        let input = Script::new(Value::Null).input(state.path());
        let switched = handle_core_simple_command(&input, &mut message(&Value::Null, "/engine codex"), "/engine codex").await;
        assert!(switched.is_err());
        let config = std::fs::read_to_string(state.join("config.json")).unwrap();
        assert!(config.contains(r#""engine":"claude""#) && config.contains(r#""model":"opus""#), "{config}");
    });
}
