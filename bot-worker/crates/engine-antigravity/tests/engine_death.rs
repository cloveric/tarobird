//! Ported from tests/engine-death.test.ts: a real process in place of `agy` is
//! killed during a shell command. The shell of a command has a process group of
//! its own and goes to init, so nothing else would end it.
#![cfg(unix)]
mod common;

use std::os::unix::fs::PermissionsExt;
use std::rc::Rc;
use std::time::Duration;

use common::{TempDir, run, until};
use tb_engine_antigravity::antigravity_acp_adapter::{AntigravityAcpAdapter, AntigravityAcpAdapterOptions};
use tb_engine_antigravity::antigravity_adapter::{ProcessAntigravityAdapter, ProcessAntigravityAdapterOptions};
use tb_engine_api::{EngineAdapter, UserMessageInput};
use tb_engine_kit::Env;
use tb_js::Promise;

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process is there.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn a_running_command_ends_when_agy_dies(message: &str, create: impl FnOnce(&str, &TempDir, Env) -> Rc<dyn EngineAdapter>) {
    run(async {
        let root = TempDir::new("death");
        let executable = root.write("engine", include_str!("../../../../tests/fixtures/dying-engine.sh"));
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        root.write("config.json", r#"{"engine":"antigravity","approvalMode":"bypass"}"#);
        let env = [("PATH", "/usr/bin:/bin".to_owned()), ("HOME", root.text())].into_iter().collect();
        let adapter = create(&executable, &root, env);
        let sender = adapter.clone();
        let input = UserMessageInput { text: message.to_owned(), ..UserMessageInput::default() };
        let turn = Promise::start(async move { sender.send_user_message("tarobot-1", input).await.map(drop) });
        let noted = || std::fs::read_to_string(root.path("pids")).unwrap_or_default();
        assert!(until(|| noted().ends_with('\n'), 10_000).await);
        let pids: Vec<i32> = noted().split_whitespace().map(|pid| pid.parse().unwrap()).collect();
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        assert!(alive(pids[1]));
        // SAFETY: the script this test has started.
        unsafe { libc::kill(pids[0], libc::SIGKILL) };
        assert!(turn.await.is_err());
        let ended = until(|| !alive(pids[1]), 5_000).await;
        if !ended {
            // SAFETY: the command of that script.
            unsafe { libc::kill(pids[1], libc::SIGKILL) };
        }
        assert!(ended);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn a_running_command_ends_when_agy_acp_dies() {
    a_running_command_ends_when_agy_dies("hello", |executable, root, env| {
        let options = AntigravityAcpAdapterOptions {
            child_env: Some(env),
            workspace_path: root.text(),
            config_path: Some(root.path("config.json")),
            ..AntigravityAcpAdapterOptions::default()
        };
        Rc::new(AntigravityAcpAdapter::new(executable, options))
    });
}

#[test]
fn a_running_command_ends_when_agy_on_the_print_runtime_dies() {
    // A `/goal` has a process of its own.
    for message in ["hello", "/goal hello"] {
        a_running_command_ends_when_agy_dies(message, |executable, root, env| {
            let options = ProcessAntigravityAdapterOptions {
                child_env: Some(env),
                workspace_path: Some(root.text()),
                config_path: Some(root.path("config.json")),
                ..ProcessAntigravityAdapterOptions::default()
            };
            Rc::new(ProcessAntigravityAdapter::new(executable, options))
        });
    }
}
