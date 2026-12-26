//! A title against a real process in place of `opencode serve`: the route is
//! proven before the question, and nothing of the server is left behind.
#![cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tb_engine_api::{EngineAdapter, OpenTitleInput, SideMessage, SideSession, event_sink};
use tb_engine_kit::Env;
use tb_engine_kit::loopback_json::fake::{Answer, LoopbackServer};
use tb_engine_opencode::opencode_acp_adapter::{OpenCodeAcpAdapter, OpenCodeAcpAdapterOptions};
use tb_js::{AbortController, Promise, hash, json};

/// The other side of the tests below, in a process of its own: OpenCode's
/// server, which wants the password of its environment. It runs until killed.
#[test]
fn stands_in_for_opencode() {
    if std::env::var_os("TB_STANDS_IN_FOR_OPENCODE").is_none() {
        return;
    }
    let wanted = format!("Basic {}", hash::base64(format!("opencode:{}", std::env::var("OPENCODE_SERVER_PASSWORD").unwrap())));
    let is_old = std::env::var_os("TB_IS_OLD").is_some();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        let server = LoopbackServer::start(move |asked| {
            if asked.headers.get("authorization") != Some(&wanted) {
                return Answer::json(401, &json!({ "_tag": "Unauthorized" }));
            }
            // An older OpenCode shows its web page for every path it does not know.
            if is_old {
                return Answer::Reply(200, "<!doctype html>".to_owned());
            }
            match asked.body.get("prompt").and_then(json::Value::as_str) {
                None => Answer::json(400, &json!({ "_tag": "InvalidRequestError", "message": "Missing key\n  at [\"prompt\"]", "kind": "Payload" })),
                Some(prompt) if prompt.contains("take your time") => Answer::Never,
                Some(_) => Answer::json(200, &json!({ "data": { "text": "{\"title\":\"Backup drive\"}" } })),
            }
        });
        println!("warning: http://127.0.0.1:0 is not the server");
        println!("{}", "startup ".repeat(3000));
        println!("opencode server listening on http://127.0.0.1:{}", server.port);
        std::future::pending::<()>().await;
    });
}

fn alive(pid: &str) -> bool {
    Command::new("/bin/kill").args(["-0", pid]).stderr(std::process::Stdio::null()).status().unwrap().success()
}

async fn all_end(pids: &[String]) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while pids.iter().any(|pid| alive(pid)) {
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

/// A directory under the system's temporary one, removed at the end.
struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("tb-opencode-title-{}", hash::uuid()));
        std::fs::create_dir_all(&path).unwrap();
        Self(std::fs::canonicalize(path).unwrap())
    }

    /// An adapter whose `opencode` is the process above, with a helper that it started.
    fn adapter(&self, more: &str) -> OpenCodeAcpAdapter {
        let (this, executable) = (std::env::current_exe().unwrap(), self.0.join("opencode"));
        let script = format!(
            "#!/bin/sh\nsleep 600 &\necho \"$$ $!\" >> \"$0.pids\"\nTB_STANDS_IN_FOR_OPENCODE=1 {more} exec '{}' --exact stands_in_for_opencode --nocapture\n",
            this.display()
        );
        std::fs::write(&executable, script).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let home = self.0.to_string_lossy().into_owned();
        let env: Env = [("PATH", "/usr/bin:/bin:/usr/sbin:/sbin".to_owned()), ("HOME", home.clone())].into_iter().collect();
        let options = OpenCodeAcpAdapterOptions { workspace_path: home, child_env: Some(env), ..OpenCodeAcpAdapterOptions::default() };
        OpenCodeAcpAdapter::new(executable.to_string_lossy(), options)
    }

    fn pids(&self) -> Vec<String> {
        std::fs::read_to_string(self.0.join("opencode.pids")).unwrap_or_default().split_whitespace().map(str::to_owned).collect()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn open(adapter: &OpenCodeAcpAdapter) -> tb_js::Res<Rc<dyn SideSession>> {
    adapter.open_title_session(OpenTitleInput { source_session_id: "ses_conversation".to_owned(), ..OpenTitleInput::default() }).await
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

fn run(work: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        tokio::time::timeout(Duration::from_secs(60), work).await.expect("the test hangs");
    });
}

#[test]
fn asks_the_server_it_started_and_leaves_nothing_of_it() {
    run(async {
        let root = Root::new();
        let adapter = root.adapter("");
        let title = open(&adapter).await.unwrap();
        let own = root.pids();
        assert!(own.len() == 2 && own.iter().all(|pid| alive(pid)));
        assert_eq!(title.send(question("Write a title.")).await.unwrap().text, "{\"title\":\"Backup drive\"}");
        title.dispose().await.unwrap();
        assert!(all_end(&own).await);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn an_older_opencode_is_refused_and_ended() {
    run(async {
        let root = Root::new();
        let adapter = root.adapter("TB_IS_OLD=1");
        assert_eq!(open(&adapter).await.err().unwrap().message(), "unsupported");
        let own = root.pids();
        assert!(own.len() == 2 && all_end(&own).await);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn the_end_of_the_adapter_ends_the_server_of_a_question_that_still_waits() {
    run(async {
        let root = Root::new();
        let adapter = root.adapter("");
        let title = open(&adapter).await.unwrap();
        let own = root.pids();
        let answer = Promise::start(async move { title.send(question("Please take your time.")).await.map(drop) });
        tokio::time::sleep(Duration::from_millis(200)).await;
        adapter.destroy().await.unwrap();
        assert!(answer.await.is_err());
        assert!(all_end(&own).await);
        assert_eq!(open(&adapter).await.err().unwrap().message(), "expired");
        assert_eq!(root.pids().len(), 2);
    });
}
