//! Ported from tests/process-tree.test.ts.
mod common;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use common::{Log, advance, run_paused, settle};
use tb_engine_kit::child::{ExecFn, ExecHandle, ExecOptions, ExecOutput};
use tb_engine_kit::process_tree::{KillFn, ReadProcessIdentityFn};
use tb_engine_kit::*;
use tb_js::{Deferred, JsError, Promise};

fn answers(answer: impl Fn(&str, &[&str]) -> String + 'static) -> ExecFn {
    Rc::new(move |command, args, _: ExecOptions| {
        let output = ExecOutput { stdout: answer(command, args), stderr: String::new() };
        ExecHandle::new(Promise::resolved(output), || {})
    })
}

fn records(log: &Log) -> KillFn {
    let log = log.clone();
    Rc::new(move |pid, signal| {
        log.add(format!("{} {pid}", signal.map_or("0", Signal::name)));
        Ok(())
    })
}

fn identities(read: impl Fn(u32) -> Option<String> + 'static) -> ReadProcessIdentityFn {
    Rc::new(move |pid| Promise::resolved(read(pid)))
}

fn signals(log: &Log) -> Vec<String> {
    log.all().into_iter().filter(|entry| !entry.starts_with("0 ")).collect()
}

fn linux() -> KillOptions {
    KillOptions { platform: Some(Platform::Linux), ..KillOptions::default() }
}

#[test]
fn sends_sigterm_first_and_sigkill_after_the_grace_period_on_unix() {
    run_paused(async {
        let log = Log::new();
        let done = kill_process_tree(
            Some(100),
            KillOptions {
                exec_file: Some(answers(|command, args| if command == "pgrep" && args[1] == "100" { "200\n201\n".into() } else { String::new() })),
                kill: Some(records(&log)),
                read_identity: Some(identities(|pid| Some(format!("p{pid}")))),
                grace_ms: Some(2000),
                ..linux()
            },
        );
        settle().await;
        assert_eq!(signals(&log), ["SIGTERM 200", "SIGTERM 201", "SIGTERM 100"]);
        done.await.unwrap();
        assert_eq!(signals(&log)[3..], ["SIGKILL 200", "SIGKILL 201", "SIGKILL 100"]);
        // Each escalation is preceded by a liveness check of that exact PID.
        let all = log.all();
        assert_eq!(all[all.len() - 6..], ["0 200", "SIGKILL 200", "0 201", "SIGKILL 201", "0 100", "SIGKILL 100"]);
    });
}

#[test]
fn uses_taskkill_on_windows() {
    run_paused(async {
        let (log, kills) = (Log::new(), Log::new());
        let calls = log.clone();
        let hung: ExecFn = Rc::new(move |command, args, options| {
            calls.add(format!("{command} {args:?} {} {:?}", options.windows_hide, options.timeout_ms));
            ExecHandle::new(Deferred::new().promise(), || {})
        });
        let options = KillOptions { exec_file: Some(hung), kill: Some(records(&kills)), platform: Some(Platform::Win32), ..KillOptions::default() };
        drop(kill_process_tree(Some(123), options));
        // Called at once, not on the next turn.
        assert_eq!(log.all(), [r#"taskkill ["/F", "/T", "/PID", "123"] true Some(3000)"#]);
        advance(10_000).await;
        assert!(kills.all().is_empty());
    });
}

#[test]
fn falls_back_to_the_owned_root_only_if_windows_tree_termination_fails() {
    run_paused(async {
        let kills = Log::new();
        let failing: ExecFn = Rc::new(|_, _, _| ExecHandle::new(Promise::rejected(JsError::new("taskkill failed")), || {}));
        let options = KillOptions { exec_file: Some(failing), kill: Some(records(&kills)), platform: Some(Platform::Win32), ..KillOptions::default() };
        kill_process_tree(Some(123), options).await.unwrap();
        assert_eq!(kills.all(), ["SIGKILL 123"]);
    });
}

#[test]
fn skips_sigkill_when_the_pid_identity_changed_during_the_grace_period() {
    run_paused(async {
        let log = Log::new();
        let identity = Rc::new(RefCell::new("original".to_owned()));
        let current = identity.clone();
        let done = kill_process_tree(
            Some(123),
            KillOptions {
                exec_file: Some(answers(|_, _| String::new())),
                kill: Some(records(&log)),
                read_identity: Some(identities(move |_| Some(current.borrow().clone()))),
                grace_ms: Some(2000),
                ..linux()
            },
        );
        settle().await;
        assert_eq!(signals(&log), ["SIGTERM 123"]);
        *identity.borrow_mut() = "reused".to_owned();
        done.await.unwrap();
        assert_eq!(signals(&log), ["SIGTERM 123"]);
    });
}

#[test]
fn still_signals_the_root_and_resolves_within_its_bound_when_pgrep_and_ps_never_answer() {
    run_paused(async {
        let (log, stopped) = (Log::new(), Rc::new(Cell::new(0)));
        let count = stopped.clone();
        let hung: ExecFn = Rc::new(move |_, _, _| {
            let count = count.clone();
            ExecHandle::new(Deferred::new().promise(), move || count.set(count.get() + 1))
        });
        let done = kill_process_tree(Some(100), KillOptions { exec_file: Some(hung), kill: Some(records(&log)), grace_ms: Some(2000), ..linux() });
        advance(3000).await;
        // The hung pgrep is abandoned (and its process killed); the root is still signalled.
        assert!(stopped.get() > 0 && signals(&log).is_empty());
        advance(3000).await;
        assert_eq!(signals(&log), ["SIGTERM 100"]);
        advance(2000 + 5000).await;
        assert!(done.is_settled());
    });
}

#[test]
fn sends_no_signal_after_its_wait_bound_expired_even_when_a_tool_answers_late() {
    run_paused(async {
        let log = Log::new();
        let late: Deferred<Option<String>> = Deferred::new();
        let answer = late.promise();
        let done = kill_process_tree(
            Some(100),
            KillOptions {
                exec_file: Some(answers(|_, _| String::new())),
                kill: Some(records(&log)),
                read_identity: Some(Rc::new(move |_| answer.clone())),
                grace_ms: Some(100),
                ..linux()
            },
        );
        advance(100 + 5000).await;
        done.await.unwrap();
        // The PID may belong to another process by now; the expired kill must stay silent.
        late.resolve(Some("start".into()));
        advance(10_000).await;
        assert!(log.all().is_empty());
    });
}

#[test]
fn expires_kills_still_pending_when_a_settling_process_reaches_its_deadline() {
    run_paused(async {
        let log = Log::new();
        let late: Deferred<Option<String>> = Deferred::new();
        let answer = late.promise();
        drop(kill_process_tree(
            Some(100),
            KillOptions {
                exec_file: Some(answers(|_, _| String::new())),
                kill: Some(records(&log)),
                read_identity: Some(Rc::new(move |_| answer.clone())),
                ..linux()
            },
        ));
        settle_process_tree_kills(1000).await;
        // The worker may now release its lock; this kill must never signal again.
        late.resolve(Some("start".into()));
        advance(10_000).await;
        assert!(log.all().is_empty());
    });
}

#[test]
fn reads_each_start_time_before_sending_any_signal() {
    run_paused(async {
        let log = Log::new();
        let (kills, reads) = (log.clone(), log.clone());
        kill_process_tree(
            Some(100),
            KillOptions {
                exec_file: Some(answers(|_, _| String::new())),
                kill: Some(Rc::new(move |pid, signal| match signal {
                    None => Err(JsError::new("gone").with_code("ESRCH")),
                    Some(signal) => {
                        kills.add(format!("{signal}:{pid}"));
                        Ok(())
                    }
                })),
                read_identity: Some(identities(move |pid| {
                    reads.add(format!("identity:{pid}"));
                    Some("start".into())
                })),
                grace_ms: Some(20),
                ..linux()
            },
        )
        .await
        .unwrap();
        assert_eq!(log.all(), ["identity:100", "SIGTERM:100"]);
    });
}

#[test]
fn lists_every_descendant_before_signalling_the_root_even_when_pgrep_answers_later() {
    run_paused(async {
        // 100 forwards SIGTERM to 200 and both exit; 300 is then re-parented and
        // `pgrep -P 200` no longer finds it. It must already have been listed.
        let tree = HashMap::from([(100, "200"), (200, "300"), (300, "")]);
        let gone: Rc<RefCell<HashSet<u32>>> = Rc::default();
        let signalled = Log::new();
        let ended = gone.clone();
        let exec_file: ExecFn = Rc::new(move |_, args, _| {
            let pid: u32 = args[args.len() - 1].parse().unwrap();
            let (ended, children) = (ended.clone(), tree[&pid]);
            let result = Promise::start(async move {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                let stdout = if ended.borrow().contains(&pid) { "" } else { children };
                Ok(ExecOutput { stdout: stdout.to_owned(), stderr: String::new() })
            });
            ExecHandle::new(result, || {})
        });
        let log = signalled.clone();
        let kill: KillFn = Rc::new(move |pid, signal| {
            if gone.borrow().contains(&pid) {
                return Err(JsError::new("gone").with_code("ESRCH"));
            }
            let Some(signal) = signal else { return Ok(()) };
            log.add(format!("{signal} {pid}"));
            if pid == 100 {
                gone.borrow_mut().insert(200);
            }
            gone.borrow_mut().insert(pid);
            Ok(())
        });
        kill_process_tree(
            Some(100),
            KillOptions { exec_file: Some(exec_file), kill: Some(kill), read_identity: Some(identities(|_| None)), grace_ms: Some(50), ..linux() },
        )
        .await
        .unwrap();
        assert_eq!(signalled.all(), ["SIGTERM 300", "SIGTERM 200", "SIGTERM 100"]);
    });
}

#[test]
fn does_nothing_without_a_pid() {
    run_paused(async {
        assert!(kill_process_tree(None, KillOptions::default()).is_settled());
        assert!(kill_process_tree(Some(0), KillOptions::default()).is_settled());
        settle_process_tree_kills(5000).await;
    });
}

#[cfg(unix)]
mod with_real_processes {
    use std::time::Instant;

    use super::common::{alive, run, until};
    use super::*;

    struct Leftovers(Vec<u32>);

    impl Drop for Leftovers {
        fn drop(&mut self) {
            for pid in &self.0 {
                let _ = child::kill_pid(*pid, Some(Signal::SIGKILL));
            }
        }
    }

    fn node(script: &str) -> ChildProcess {
        let options = SpawnOptions { stdio: vec![Stdio::Ignore, Stdio::Pipe, Stdio::Ignore], ..SpawnOptions::default() };
        spawn_engine("node", &["-e", script], options).unwrap()
    }

    async fn first_line(child: &ChildProcess) -> String {
        let line: Deferred<String> = Deferred::new();
        let (text, done) = (RefCell::new(String::new()), line.clone());
        child.stdout().on_data(move |chunk| {
            text.borrow_mut().push_str(&String::from_utf8_lossy(chunk));
            if let Some((line, _)) = text.borrow().split_once('\n') {
                done.resolve(line.to_owned());
            }
        });
        line.promise().await.unwrap()
    }

    #[test]
    fn does_not_orphan_a_tool_when_the_engine_forwards_sigterm_to_its_shell_and_exits() {
        run(async {
            // engine (node) -> shell (bash) -> tool (sleep). Reproduces a CLI that
            // forwards SIGTERM to its tool shell; the tool must not be re-parented alive.
            let engine = node(
                r#"
                const { spawn } = require("node:child_process");
                const shell = spawn("/bin/bash", ["-c", "sleep 300 & echo $!; wait"], { stdio: ["ignore", "pipe", "ignore"] });
                shell.stdout.once("data", (tool) => process.stdout.write(shell.pid + " " + String(tool).trim() + "\n"));
                process.on("SIGTERM", () => { try { shell.kill("SIGTERM"); } catch {} process.exit(0); });
                setInterval(() => {}, 1000);
                "#,
            );
            let line = first_line(&engine).await;
            let pids: Vec<u32> = line.split(' ').map(|pid| pid.parse().unwrap()).collect();
            let root = engine.pid().unwrap();
            let _leftovers = Leftovers(vec![root, pids[0], pids[1]]);
            assert!(alive(pids[1]));
            kill_process_tree(Some(root), KillOptions::grace(300)).await.unwrap();
            assert!(until(|| !alive(pids[1]), 2000).await);
            assert!(until(|| !alive(root), 1000).await);
            assert_eq!(engine.exited().await.unwrap().code, Some(0));
        });
    }

    #[test]
    fn delivers_sigkill_escalation_to_an_engine_ignoring_sigterm_before_a_settling_process_exits() {
        run(async {
            let engine = node(r#"process.on("SIGTERM", () => {}); process.stdout.write("ready\n"); setInterval(() => {}, 1000);"#);
            first_line(&engine).await;
            let pid = engine.pid().unwrap();
            let _leftovers = Leftovers(vec![pid]);
            // Adapters fire and forget; the worker's exit path settles them.
            drop(kill_process_tree(Some(pid), KillOptions::grace(1000)));
            settle_process_tree_kills(5000).await;
            // Settling means escalation was already sent; only reaping may remain.
            assert!(until(|| !alive(pid), 300).await);
            assert_eq!(engine.exited().await.unwrap().signal, Some(Signal::SIGKILL));
        });
    }

    #[test]
    fn resolves_as_soon_as_the_tree_is_gone_instead_of_waiting_for_the_full_grace_period() {
        run(async {
            let engine = node(r#"process.stdout.write("ready\n"); setInterval(() => {}, 1000);"#);
            first_line(&engine).await;
            let pid = engine.pid().unwrap();
            let _leftovers = Leftovers(vec![pid]);
            let started = Instant::now();
            kill_process_tree(Some(pid), KillOptions::grace(10_000)).await.unwrap();
            assert!(started.elapsed().as_secs() < 5);
            assert!(!alive(pid));
        });
    }
}
