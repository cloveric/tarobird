//! A new configuration needs a new `codex app-server`: the old process has to
//! be gone first, because it can hold the writer locks of its threads. These
//! tests run a real process, a shell script that speaks the protocol; the
//! recordings have children without a process id, which end at once.
#![cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use tb_engine_api::{EngineAdapter, UserMessageInput};
use tb_engine_codex::app_server::{CodexAppServerAdapter, CodexAppServerOptions};
use tb_js::Promise;

/// Notes its process id and arguments, and answers every turn at once.
const APP_SERVER: &str = r#"#!/bin/sh
echo "$$ $*" >> "$FIXTURE_LOG"
while read -r line; do
  id=${line#*\"id\":}; id=${id%%,*}
  thread=${line#*\"threadId\":\"}; thread=${thread%%\"*}
  case "$line" in
    *'"method":"initialize"'*) echo "{\"id\":$id,\"result\":{}}";;
    *'"method":"thread/resume"'*) echo "{\"id\":$id,\"result\":{\"thread\":{\"id\":\"$thread\"}}}";;
    *'"method":"turn/start"'*)
      echo "{\"id\":$id,\"result\":{\"turn\":{\"id\":\"turn-$id\"}}}"
      echo "{\"method\":\"turn/completed\",\"params\":{\"threadId\":\"$thread\",\"turn\":{\"id\":\"turn-$id\",\"status\":\"completed\",\"items\":[{\"type\":\"agentMessage\",\"text\":\"answer from $$\"}]}}}";;
    *'"id":'*) echo "{\"id\":$id,\"result\":{}}";;
  esac
done
"#;

struct Fixture {
    root: PathBuf,
    adapter: CodexAppServerAdapter,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!("tb-restart-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(root.join("home")).unwrap();
        let text = |name: &str| root.join(name).to_str().unwrap().to_owned();
        std::fs::write(root.join("fixture-app-server"), APP_SERVER).unwrap();
        std::fs::set_permissions(root.join("fixture-app-server"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = [("PATH", "/usr/bin:/bin".to_owned()), ("HOME", text("home")), ("CODEX_HOME", text("home")), ("FIXTURE_LOG", text("starts"))];
        let options = CodexAppServerOptions { child_env: Some(env.into_iter().collect()), config_path: Some(text("config.json")), ..Default::default() };
        let adapter = CodexAppServerAdapter::new(&text("fixture-app-server"), root.to_str().unwrap(), options);
        let fixture = Self { root, adapter };
        fixture.set_effort("low");
        fixture
    }

    fn set_effort(&self, effort: &str) {
        std::fs::write(self.root.join("config.json"), format!("{{\"engine\":\"codex\",\"approvalMode\":\"normal\",\"effort\":\"{effort}\"}}\n")).unwrap();
    }

    /// A task of its own, as in the worker: the order in which tasks that wait
    /// for the same thing are woken is what these tests are about.
    fn turn(&self, thread: &str) -> Promise<String> {
        let (adapter, thread) = (self.adapter.clone(), thread.to_owned());
        let input = UserMessageInput { text: "hello".to_owned(), ..Default::default() };
        Promise::start(async move { adapter.send_user_message(&thread, input).await.map(|response| response.text) })
    }

    /// `(process id, arguments)` of every start.
    fn starts(&self) -> Vec<(i32, String)> {
        let log = std::fs::read_to_string(self.root.join("starts")).unwrap();
        log.lines().map(|line| line.split_once(' ').unwrap()).map(|(pid, args)| (pid.parse().unwrap(), args.to_owned())).collect()
    }
}

fn is_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process is there.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Watched from another thread: work that goes round without ever yielding
/// stops every timer of its own thread.
fn run(test: impl AsyncFnOnce(Fixture) + Send + 'static) {
    let (done, finished) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async { test(Fixture::new()).await });
        done.send(()).unwrap();
    });
    match finished.recv_timeout(Duration::from_secs(20)) {
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("the worker is frozen"),
        _ => worker.join().unwrap(),
    }
}

#[test]
fn a_new_effort_gives_the_next_turn_a_new_child() {
    run(async |f| {
        let first = f.turn("thread-1").await.unwrap();
        assert_eq!(f.turn("thread-1").await.unwrap(), first);
        f.set_effort("high");
        let second = f.turn("thread-1").await.unwrap();
        let starts = f.starts();
        assert_eq!(starts.len(), 2, "{starts:?}");
        assert!(starts[0].1.contains("model_reasoning_effort=\"low\"") && starts[1].1.contains("model_reasoning_effort=\"high\""), "{starts:?}");
        assert_eq!((first, second), (format!("answer from {}", starts[0].0), format!("answer from {}", starts[1].0)));
        assert!(!is_alive(starts[0].0) && is_alive(starts[1].0));
        // And back again: nothing of the first change is left behind.
        f.set_effort("low");
        f.turn("thread-1").await.unwrap();
        assert_eq!(f.starts().len(), 3);
        f.adapter.destroy().await.unwrap();
    });
}

#[test]
fn turns_that_wait_together_for_the_old_child_share_the_new_one() {
    run(async |f| {
        f.turn("thread-1").await.unwrap();
        f.set_effort("high");
        let answers = tokio::join!(f.turn("thread-1"), f.turn("thread-2"), f.turn("thread-3"));
        let starts = f.starts();
        assert_eq!(starts.len(), 2, "{starts:?}");
        let expected = format!("answer from {}", starts[1].0);
        assert_eq!([answers.0.unwrap(), answers.1.unwrap(), answers.2.unwrap()], [expected.clone(), expected.clone(), expected]);
        f.adapter.destroy().await.unwrap();
    });
}

#[test]
fn a_turn_right_after_the_end_of_the_adapter_waits_for_the_old_child() {
    run(async |f| {
        f.turn("thread-1").await.unwrap();
        f.adapter.destroy().await.unwrap();
        f.turn("thread-1").await.unwrap();
        let starts = f.starts();
        assert_eq!(starts.len(), 2, "{starts:?}");
        assert!(!is_alive(starts[0].0));
        f.adapter.destroy().await.unwrap();
    });
}
