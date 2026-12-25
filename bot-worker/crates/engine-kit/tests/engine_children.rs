//! Ported from tests/engine-children.test.ts.
#![cfg(unix)]
mod common;

use std::cell::RefCell;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::time::Duration;

use common::{Log, advance, alive, run, run_paused};
use tb_engine_kit::child::{ExecFn, ExecHandle, ExecOptions, ExecOutput};
use tb_engine_kit::engine_children::EngineChildren;
use tb_js::Promise;

/// An engine with one command.
struct Engine {
    process: Child,
    shell: u32,
}

impl Engine {
    fn start() -> Self {
        let program = "/bin/sh -c 'sleep 60; true' >/dev/null & echo $!; wait";
        let mut process = Command::new("/bin/sh").args(["-c", program]).stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(process.stdout.take().unwrap()), &mut line).unwrap();
        Self { process, shell: line.trim().parse().unwrap() }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        if alive(self.shell) {
            let _ = Command::new("kill").args(["-9", &self.shell.to_string()]).status();
        }
    }
}

#[test]
fn a_command_ends_with_an_engine_that_died_and_only_then() {
    for died in [true, false] {
        run(async {
            let (mut engine, other) = (Engine::start(), Engine::start());
            let children = EngineChildren::new(Some(engine.process.id()));
            children.started("command", false);
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            engine.process.kill().unwrap();
            engine.process.wait().unwrap();
            assert!(alive(engine.shell));
            children.end(died).await.unwrap();
            assert_eq!((alive(engine.shell), alive(other.shell)), (!died, true));
        });
    }
}

const START: &str = "Fri Dec 25 18:55:41 2026";

fn scripted(listings: Vec<String>) -> (EngineChildren, Log) {
    let (log, listings) = (Log::new(), RefCell::new(listings.into_iter()));
    let (looks, kills) = (log.clone(), log.clone());
    let exec: ExecFn = Rc::new(move |command, _, _: ExecOptions| {
        looks.add(command);
        let stdout = listings.borrow_mut().next().unwrap_or_default();
        ExecHandle::new(Promise::resolved(ExecOutput { stdout, stderr: String::new() }), || {})
    });
    let kill = Rc::new(move |pid: u32| {
        kills.add(pid.to_string());
        Promise::resolved(())
    });
    (EngineChildren::with(Some(100), exec, kill), log)
}

#[test]
fn ends_only_its_own_children_and_none_whose_number_went_to_another_process() {
    run_paused(async {
        let (children, log) = scripted(vec![
            format!("  100     1  100 {START}\n  200   100  200 {START}\n  201   200  200 {START}\n  202   100  202 {START}\n  300     1  300 {START}\n"),
            format!("  200     1  200 {START}\n  201   200  200 {START}\n  202     1  202 Fri Dec 25 19:00:00 2026\n  300     1  300 {START}\n"),
        ]);
        children.started("a", false);
        advance(500).await;
        children.end(true).await.unwrap();
        assert_eq!(log.all(), ["ps", "ps", "200"]);
    });
}

#[test]
fn finds_the_commands_of_an_engine_that_a_launcher_started_in_its_own_process_group() {
    run_paused(async {
        let (children, log) = scripted(vec![
            format!("  90     1  90 {START}\n  100    90  90 {START}\n  101   100  90 {START}\n  200   101  200 {START}\n  201   200  201 {START}\n"),
            format!("  90     1  90 {START}\n  200     1  200 {START}\n  201   200  201 {START}\n"),
        ]);
        children.started("a", false);
        advance(500).await;
        children.end(true).await.unwrap();
        assert_eq!(log.all(), ["ps", "ps", "200"]);
    });
}

#[test]
fn looks_a_moment_after_a_start_not_for_a_command_that_is_over_by_then_and_again_for_the_next_in_line() {
    run_paused(async {
        let (children, log) = scripted(Vec::new());
        let looks = async |ms: u64| {
            advance(ms).await;
            log.all().len()
        };
        children.started("quick", false);
        children.finished("quick");
        assert_eq!(looks(1_000).await, 0);
        children.started("background", true);
        children.finished("background");
        assert_eq!(looks(1_000).await, 1);
        children.started("first", false);
        children.started("second", false);
        assert_eq!(looks(2_000).await, 3);
        children.finished("first");
        assert_eq!(looks(2_000).await, 4);
        children.finished("second");
        children.end(false).await.unwrap();
        assert_eq!(looks(2_000).await, 4);
    });
}
