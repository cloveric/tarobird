//! Ported from tests/engine-death.test.ts: a real process in place of Codex is
//! killed during a shell command. The shell of a command has a process group of
//! its own and goes to init, so nothing else would end it.
#![cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::{EngineAdapter, UserMessageInput};
use tb_engine_codex::app_server::{CodexAppServerAdapter, CodexAppServerOptions};
use tb_engine_codex::process_adapter::{ProcessCodexAdapter, ProcessCodexOptions};
use tb_js::Promise;

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process is there.
    unsafe { libc::kill(pid, 0) == 0 }
}

async fn until(mut check: impl FnMut() -> bool) -> bool {
    for _ in 0..500 {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

fn a_running_command_ends_when_codex_dies(create: impl FnOnce(&str, &str, [(&'static str, String); 3]) -> Rc<dyn EngineAdapter>) {
    let root = std::env::temp_dir().canonicalize().unwrap().join(format!("tb-death-{}", tb_js::hash::uuid()));
    std::fs::create_dir_all(&root).unwrap();
    let text = |name: &str| root.join(name).to_str().unwrap().to_owned();
    std::fs::write(text("engine"), include_str!("../../../../tests/fixtures/dying-engine.sh")).unwrap();
    std::fs::set_permissions(text("engine"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        let env = [("PATH", "/usr/bin:/bin".to_owned()), ("HOME", text("")), ("CODEX_HOME", text(""))];
        let adapter = create(&text("engine"), &text(""), env);
        let sender = adapter.clone();
        let input = UserMessageInput { text: "hello".to_owned(), ..UserMessageInput::default() };
        let turn = Promise::start(async move { sender.send_user_message("tarobot-1", input).await.map(drop) });
        let noted = || std::fs::read_to_string(text("pids")).unwrap_or_default();
        assert!(until(|| noted().ends_with('\n')).await);
        let pids: Vec<i32> = noted().split_whitespace().map(|pid| pid.parse().unwrap()).collect();
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        assert!(alive(pids[1]));
        // SAFETY: the script this test has started.
        unsafe { libc::kill(pids[0], libc::SIGKILL) };
        assert!(turn.await.is_err());
        let ended = until(|| !alive(pids[1])).await;
        if !ended {
            // SAFETY: the command of that script.
            unsafe { libc::kill(pids[1], libc::SIGKILL) };
        }
        assert!(ended);
        adapter.destroy().await.unwrap();
    });
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_running_command_ends_when_the_app_server_dies() {
    a_running_command_ends_when_codex_dies(|executable, cwd, env| {
        let options = CodexAppServerOptions { child_env: Some(env.into_iter().collect()), ..CodexAppServerOptions::default() };
        Rc::new(CodexAppServerAdapter::new(executable, cwd, options))
    });
}

#[test]
fn a_running_command_ends_when_codex_exec_dies() {
    a_running_command_ends_when_codex_dies(|executable, cwd, env| {
        let options =
            ProcessCodexOptions { child_env: Some(env.into_iter().collect()), workspace_path: Some(cwd.to_owned()), ..ProcessCodexOptions::default() };
        Rc::new(ProcessCodexAdapter::new(executable, options))
    });
}
