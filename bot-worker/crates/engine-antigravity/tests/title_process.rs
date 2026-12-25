//! A title against a real process in place of `agy`, found with the system's
//! own `lsof`: only its port is asked, and nothing of it is left behind.
#![cfg(unix)]
mod common;

use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::rc::Rc;

use common::{TempDir, run, until};
use tb_engine_antigravity::antigravity_acp_adapter::{AntigravityAcpAdapter, AntigravityAcpAdapterOptions};
use tb_engine_api::{EngineAdapter, OpenTitleInput, SideMessage, SideSession, event_sink};
use tb_engine_kit::Env;
use tb_engine_kit::loopback_json::fake::{Answer, LoopbackServer};
use tb_js::{AbortController, json};

/// The other side of the tests below, in a process of its own: agy's local
/// service, which wants the token of its environment. It runs until killed.
#[test]
fn stands_in_for_agy() {
    if std::env::var_os("TB_STANDS_IN_FOR_AGY").is_none() {
        return;
    }
    let token = std::env::var("ANTIGRAVITY_SERVER_CSRF_TOKEN").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        let _server = LoopbackServer::start(move |asked| {
            if asked.headers.get("x-antigravity-csrf-token") != Some(&token) {
                return Answer::json(401, &json!({ "message": "CSRF" }));
            }
            if asked.path.ends_with("/GetAvailableModels") {
                return Answer::json(200, &json!({ "response": { "defaultAgentModelId": "neon-low", "models": { "neon-low": { "model": "M_LOW" } } } }));
            }
            // The question is never answered when it says so.
            if json::stringify(&asked.body).contains("take your time") {
                return Answer::Never;
            }
            Answer::json(200, &json!({ "response": "{\"title\":\"Backup drive\"}", "stopReason": "STOP_REASON_STOP_PATTERN" }))
        });
        std::future::pending::<()>().await;
    });
}

fn alive(pid: &str) -> bool {
    Command::new("/bin/kill").args(["-0", pid]).stderr(std::process::Stdio::null()).status().unwrap().success()
}

/// An adapter whose `agy` is the process above, with a helper that it started.
fn adapter(root: &TempDir) -> AntigravityAcpAdapter {
    let this = std::env::current_exe().unwrap();
    let script = format!(
        "#!/bin/sh\nsleep 600 &\necho \"$$ $!\" >> \"$0.pids\"\nTB_STANDS_IN_FOR_AGY=1 exec '{}' --exact stands_in_for_agy --nocapture\n",
        this.display()
    );
    let executable = root.write("agy", script);
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    root.write("config.json", r#"{"engine":"antigravity","approvalMode":"normal"}"#);
    let env: Env = [("PATH", "/usr/bin:/bin:/usr/sbin:/sbin".to_owned()), ("HOME", root.text())].into_iter().collect();
    let options = AntigravityAcpAdapterOptions {
        child_env: Some(env),
        workspace_path: root.text(),
        config_path: Some(root.path("config.json")),
        ..AntigravityAcpAdapterOptions::default()
    };
    AntigravityAcpAdapter::new(&executable, options)
}

fn pids(root: &TempDir) -> Vec<String> {
    std::fs::read_to_string(root.path("agy.pids")).unwrap_or_default().split_whitespace().map(str::to_owned).collect()
}

async fn open(adapter: &AntigravityAcpAdapter) -> Rc<dyn SideSession> {
    let input = OpenTitleInput { source_session_id: "conversation".to_owned(), ..OpenTitleInput::default() };
    adapter.open_title_session(input).await.unwrap()
}

fn question(text: &str) -> SideMessage {
    SideMessage {
        text: text.to_owned(),
        attachments: Vec::new(),
        app_platform_tools: None,
        turn_instructions: None,
        on_engine_event: event_sink(|_| ()),
        abort_signal: AbortController::new().signal(),
    }
}

fn has_lsof() -> bool {
    let found = Command::new("lsof").arg("-v").output().is_ok();
    if !found {
        eprintln!("no lsof here: not tested");
    }
    found
}

#[test]
fn asks_the_process_it_started_and_leaves_nothing_of_it() {
    if !has_lsof() {
        return;
    }
    run(async {
        let root = TempDir::new("title");
        let adapter = adapter(&root);
        let title = open(&adapter).await;
        let own = pids(&root);
        assert!(own.len() == 2 && own.iter().all(|pid| alive(pid)));
        let answer = title.send(question("Write a title.")).await.unwrap();
        assert_eq!(answer.text, "{\"title\":\"Backup drive\"}");
        title.dispose().await.unwrap();
        assert!(until(|| !own.iter().any(|pid| alive(pid)), 5_000).await);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn the_end_of_the_adapter_ends_the_process_of_a_question_that_still_waits() {
    if !has_lsof() {
        return;
    }
    run(async {
        let root = TempDir::new("title-end");
        let adapter = adapter(&root);
        let title = open(&adapter).await;
        let own = pids(&root);
        let asked = title.clone();
        let answer = tb_js::Promise::start(async move { asked.send(question("Please take your time.")).await.map(drop) });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        adapter.destroy().await.unwrap();
        assert!(answer.await.is_err());
        assert!(until(|| !own.iter().any(|pid| alive(pid)), 5_000).await);
        let input = OpenTitleInput { source_session_id: "conversation".to_owned(), ..OpenTitleInput::default() };
        assert_eq!(adapter.open_title_session(input).await.err().unwrap().message(), "expired");
        assert_eq!(pids(&root).len(), 2);
    });
}
