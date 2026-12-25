//! Real processes: everything an adapter relies on.
#![cfg(unix)]
mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::{Log, TempDir, alive, run, settle, until};
use tb_engine_kit::child::{ExecOptions, exec, spawn};
use tb_engine_kit::*;
use tb_js::{AbortController, JsError};

fn sh(script: &str) -> ChildProcess {
    spawn("/bin/sh", &["-c", script], SpawnOptions::default()).unwrap()
}

fn collect(pipe: &Pipe) -> Rc<RefCell<Vec<u8>>> {
    let bytes = Rc::new(RefCell::new(Vec::new()));
    let sink = bytes.clone();
    pipe.on_data(move |chunk| sink.borrow_mut().extend_from_slice(chunk));
    bytes
}

fn text(bytes: &Rc<RefCell<Vec<u8>>>) -> String {
    String::from_utf8_lossy(&bytes.borrow()).into_owned()
}

fn watch(child: &ChildProcess) -> Log {
    let log = Log::new();
    let sink = log.clone();
    child.on_spawn(move || sink.add("spawn"));
    let sink = log.clone();
    child.on_error(move |error| sink.add(format!("error {} {:?}", error.message(), error.code())));
    let sink = log.clone();
    child.on_exit(move |exit| sink.add(format!("exit {:?} {:?}", exit.code, exit.signal)));
    let sink = log.clone();
    child.on_close(move |exit| sink.add(format!("close {:?} {:?}", exit.code, exit.signal)));
    log
}

#[test]
fn answers_on_stdout_and_ends_in_order() {
    run(async {
        let child = sh("read line; echo \"got $line\"; echo oops >&2; exit 3");
        let log = watch(&child);
        let (out, err) = (collect(child.stdout()), collect(child.stderr()));
        assert!(child.pid().is_some() && !child.has_exited());
        child.stdin().write("hello\n").await.unwrap();
        // Several waiters, before and after the end.
        let (a, b) = tokio::join!(child.exited(), child.closed());
        assert_eq!((a.unwrap().code, b.unwrap().code), (Some(3), Some(3)));
        assert_eq!(child.exited().await.unwrap(), Exit { code: Some(3), signal: None });
        assert_eq!((text(&out), text(&err)), ("got hello\n".into(), "oops\n".into()));
        assert_eq!(log.all(), ["spawn", "exit Some(3) None", "close Some(3) None"]);
        assert_eq!((child.exit_code(), child.signal_code(), child.killed()), (Some(3), None, false));
        assert!(!child.kill(Signal::SIGTERM) && !child.killed());
    });
}

/// Same texts, codes and order as recorded with Node 24.
#[test]
fn reports_a_program_that_cannot_start() {
    run(async {
        let dir = TempDir::new("start");
        let plain = dir.write("plain.txt", "x");
        for (file, cwd, code, number) in [
            ("/nonexistent/prog", None, "ENOENT", -2),
            ("nonexistentprog", None, "ENOENT", -2),
            ("/bin/echo", Some("/nonexistent"), "ENOENT", -2),
            (plain.as_str(), None, "EACCES", -13),
            ("/etc", None, "EACCES", -13),
        ] {
            let options = SpawnOptions { cwd: cwd.map(str::to_owned), ..SpawnOptions::default() };
            let child = spawn(file, &["x", "y"], options).unwrap();
            let log = watch(&child);
            assert_eq!(child.pid(), None);
            assert!(!child.kill(Signal::SIGTERM));
            // The child tells why it is not there before its streams fail.
            let end = log.clone();
            child.stdout().on_end(move || end.add("stdout end"));
            child.stdout().resume();
            let (lost, sink) = (child.stdin().write("hello"), log.clone());
            assert!(lost.peek().is_none());
            let refused = lost.clone();
            tb_js::spawn(async move { sink.add(format!("write {}", refused.await.unwrap_err().message())) });
            let (exited, sink) = (child.exited(), log.clone());
            tb_js::spawn(async move { sink.add(format!("seen {}", exited.await.is_err())) });
            let error = child.exited().await.unwrap_err();
            assert_eq!(error.message(), format!("spawn {file} {code}"));
            assert_eq!(error.code(), Some(code));
            assert_eq!(error.get("errno"), Some(number.into()));
            assert_eq!(error.get("spawnargs"), Some(tb_js::json!(["x", "y"])));
            assert_eq!(child.closed().await.unwrap(), Exit { code: Some(number), signal: None });
            assert!(lost.await.is_err());
            assert_eq!(child.spawned().await.unwrap_err().code(), Some(code));
            let expected = [
                format!("error spawn {file} {code} Some(\"{code}\")"),
                "seen true".to_owned(),
                "write write EPIPE".to_owned(),
                "stdout end".to_owned(),
                format!("close Some({number}) None"),
            ];
            assert_eq!(log.all(), expected);
        }
        let huge = "x".repeat(3_000_000);
        let error = spawn("/bin/echo", &[huge.as_str()], SpawnOptions::default()).unwrap_err();
        assert_eq!((error.message(), error.code()), ("spawn E2BIG", Some("E2BIG")));
        for (file, arg, message) in [
            ("", "x", "The argument 'file' cannot be empty. Received ''"),
            ("a\0b", "x", "The argument 'file' must be a string without null bytes. Received 'a\\x00b'"),
            ("/bin/echo", "a\0b", "The argument 'args[0]' must be a string without null bytes. Received 'a\\x00b'"),
        ] {
            let error = spawn(file, &[arg], SpawnOptions::default()).unwrap_err();
            assert!(error.is("TypeError") && error.has_code("ERR_INVALID_ARG_VALUE"));
            assert_eq!(error.message(), message);
        }
    });
}

#[test]
fn the_shell_runs_a_script_without_an_interpreter() {
    run(async {
        let dir = TempDir::new("script");
        let script = dir.script("plain-script", "echo \"$1|$2|$3\"\n");
        for detached in [false, true] {
            let child = spawn(&script, &["a b", "", "c"], SpawnOptions { detached, ..SpawnOptions::default() }).unwrap();
            let out = collect(child.stdout());
            assert_eq!(child.closed().await.unwrap().code, Some(0));
            assert_eq!(text(&out), "a b||c\n");
        }
    });
}

#[test]
fn looks_the_program_up_in_the_childs_path_and_passes_exact_surroundings() {
    run(async {
        let dir = TempDir::new("path");
        dir.script("bin/tool", "#!/bin/sh\necho \"$0|$1|$2|$(pwd)\"\n/usr/bin/env\n");
        dir.write("denied/tool", "not executable");
        std::fs::create_dir_all(dir.path("work")).unwrap();
        let path = format!("{}:/none:{}", dir.path("denied"), dir.path("bin"));
        let env = Env::from_iter([("PATH", path.as_str()), ("ONLY", "this one"), ("EMPTY", "")]);
        let options = SpawnOptions { cwd: Some(dir.path("work")), env: Some(env), ..SpawnOptions::default() };
        let child = spawn("tool", &["a b", ""], options).unwrap();
        let out = collect(child.stdout());
        assert!(child.closed().await.unwrap().code == Some(0));
        let out = text(&out);
        assert!(out.starts_with(&format!("{}|a b||{}\n", dir.path("bin/tool"), dir.path("work"))), "{out}");
        assert!(out.contains("ONLY=this one\n") && out.contains("EMPTY=\n") && !out.contains("HOME="), "{out}");

        let env = Env::from_iter([("PATH", dir.path("denied"))]);
        let child = spawn("tool", &[""; 0], SpawnOptions { env: Some(env), ..SpawnOptions::default() }).unwrap();
        assert_eq!(child.exited().await.unwrap_err().message(), "spawn tool EACCES");
    });
}

#[test]
fn reports_signals_by_name() {
    run(async {
        let child = sh("sleep 30");
        child.spawned().await.unwrap();
        assert!(child.kill(Signal::SIGKILL) && child.killed());
        assert_eq!(child.closed().await.unwrap(), Exit { code: None, signal: Some(Signal::SIGKILL) });
        assert_eq!(child.signal_code().map(Signal::name), Some("SIGKILL"));
        assert_eq!(child.exit_code(), None);
        let child = sh("kill -HUP $$");
        assert_eq!(child.exited().await.unwrap().signal, Some(Signal::SIGHUP));
    });
}

#[test]
fn keeps_the_order_of_writes_the_child_reads_slowly() {
    run(async {
        let child = sh("sleep 0.2; cat");
        let out = collect(child.stdout());
        let mut expected = Vec::new();
        let mut last = None;
        for index in 0..3000usize {
            let line = format!("{index}:{}\n", "x".repeat(index % 700));
            expected.extend_from_slice(line.as_bytes());
            last = Some(child.stdin().write(line));
        }
        assert!(child.stdin().pending_write_bytes() > 500_000);
        assert!(!last.as_ref().unwrap().is_settled());
        let ended = child.stdin().end();
        assert!(!child.stdin().is_writable());
        last.unwrap().await.unwrap();
        ended.await.unwrap();
        assert_eq!(child.stdin().pending_write_bytes(), 0);
        child.closed().await.unwrap();
        assert!(*out.borrow() == expected);
    });
}

#[test]
fn writes_fail_with_the_codes_of_node() {
    run(async {
        // The child closed its stdin but lives on.
        let child = sh("exec 0<&-; echo closed; sleep 0.5");
        let ready = collect(child.stdout());
        assert!(until(|| !ready.borrow().is_empty(), 5000).await);
        let log = Log::new();
        let sink = log.clone();
        child.stdin().on_error(move |error| sink.add(format!("error {}", error.message())));
        let sink = log.clone();
        child.stdin().on_close(move |failed| sink.add(format!("close {failed}")));
        let error = child.stdin().write("x").await.unwrap_err();
        assert_eq!((error.message(), error.code()), ("write EPIPE", Some("EPIPE")));
        child.stdin().closed().await.unwrap();
        assert_eq!(log.all(), ["error write EPIPE", "close true"]);
        assert!(child.stdin().failure().unwrap().same(&error));

        // After the exit.
        child.closed().await.unwrap();
        let error = child.stdin().write("x").await.unwrap_err();
        assert_eq!(error.message(), "Cannot call write after a stream was destroyed");
        assert_eq!(error.code(), Some("ERR_STREAM_DESTROYED"));

        // After `end`.
        let child = sh("cat");
        child.stdin().end_with("q");
        let error = child.stdin().write("x").await.unwrap_err();
        assert_eq!((error.message(), error.code()), ("write after end", Some("ERR_STREAM_WRITE_AFTER_END")));

        // Everything that waits fails when the child goes away or on destroy.
        let child = sh("sleep 0.2");
        let (a, b) = (child.stdin().write("x".repeat(5_000_000)), child.stdin().write("y"));
        assert_eq!(a.await.unwrap_err().code(), Some("EPIPE"));
        assert_eq!(b.await.unwrap_err().code(), Some("EPIPE"));
        let child = sh("sleep 0.2");
        let (a, b) = (child.stdin().write("x".repeat(5_000_000)), child.stdin().write("y"));
        child.stdin().destroy();
        assert_eq!(a.await.unwrap_err().message(), "write ECANCELED");
        assert_eq!(b.await.unwrap_err().code(), Some("ECANCELED"));
    });
}

#[test]
fn a_paused_reader_holds_the_child_back_and_loses_nothing() {
    run(async {
        let child = sh("i=0; while [ $i -lt 3000 ]; do printf '%0999d\\n' $i; i=$((i+1)); done; echo done >&2");
        let errors = collect(child.stderr());
        let total = Rc::new(Cell::new(0usize));
        let out = Rc::new(RefCell::new(Vec::new()));
        let (count, sink, pipe) = (total.clone(), out.clone(), child.stdout().clone());
        let paused = Cell::new(false);
        child.stdout().on_data(move |chunk| {
            count.set(count.get() + chunk.len());
            sink.borrow_mut().extend_from_slice(chunk);
            if count.get() > 100_000 && !paused.replace(true) {
                pipe.pause();
            }
        });
        assert!(until(|| child.stdout().is_paused(), 5000).await);
        tokio::time::sleep(Duration::from_millis(400)).await;
        // One chunk may have been on its way.
        assert!(total.get() < 300_000, "{}", total.get());
        assert!(errors.borrow().is_empty() && !child.has_exited());
        child.stdout().resume();
        child.closed().await.unwrap();
        let expected: String = (0..3000).map(|index| format!("{index:0999}\n")).collect();
        assert!(*out.borrow() == expected.as_bytes());
        assert_eq!(text(&errors), "done\n");
    });
}

#[test]
fn output_waits_for_a_late_listener_and_unread_output_never_blocks_the_end() {
    run(async {
        let child = sh("echo early; exec sleep 0.4");
        tokio::time::sleep(Duration::from_millis(200)).await;
        let out = collect(child.stdout());
        let ended = Log::new();
        let sink = ended.clone();
        child.stdout().on_end(move || sink.add("end"));
        child.closed().await.unwrap();
        assert_eq!((text(&out).as_str(), ended.all()), ("early\n", vec!["end".to_owned()]));
        // More than the read-ahead and the system buffer, nobody listens.
        let child = sh("head -c 60000 /dev/zero");
        assert_eq!(child.closed().await.unwrap().code, Some(0));
        // A paused stream is resumed after the exit, as in Node.
        let child = sh("echo x");
        child.stdout().pause();
        let out = collect(child.stdout());
        child.closed().await.unwrap();
        assert_eq!(text(&out), "x\n");
    });
}

#[test]
fn close_waits_for_a_grandchild_that_holds_stdout() {
    run(async {
        let child = sh("(sleep 0.5; echo late) & echo now; exit 0");
        let out = collect(child.stdout());
        let log = watch(&child);
        child.exited().await.unwrap();
        settle().await;
        assert!(!child.closed().is_settled() && child.stdin().is_destroyed());
        child.closed().await.unwrap();
        assert_eq!(text(&out), "now\nlate\n");
        assert_eq!(log.all(), ["spawn", "exit Some(0) None", "close Some(0) None"]);
    });
}

#[test]
fn a_dropped_handle_leaves_the_process_alone() {
    run(async {
        let dir = TempDir::new("drop");
        let done = dir.path("done");
        let child = sh(&format!("sleep 0.3; echo ok > '{done}'"));
        let pid = child.pid().unwrap();
        drop(child);
        settle().await;
        assert!(alive(pid));
        assert!(until(|| std::fs::read_to_string(&done).is_ok_and(|text| text == "ok\n"), 5000).await);
        // It is still waited for: no zombie stays behind.
        assert!(until(|| !alive(pid), 2000).await);
    });
}

#[test]
fn extra_streams_work_in_both_directions() {
    run(async {
        let dir = TempDir::new("extra");
        // Reads requests on fd 4, answers on fd 3, and the other way round.
        let script = dir.write(
            "peer.js",
            r#"
            const net = require("node:net");
            const three = new net.Socket({ fd: 3 }), four = new net.Socket({ fd: 4 });
            three.on("data", data => three.write("three:" + data));
            four.on("data", data => four.write("four:" + data));
            four.on("end", () => { console.log("four ended"); process.exit(0); });
            four.write("hello from 4\n");
            console.log("ready " + require("node:fs").readdirSync("/dev/fd").filter(fd => fd > 4 && fd < 8).length);
            "#,
        );
        let options = SpawnOptions { stdio: vec![Stdio::Ignore, Stdio::Pipe, Stdio::Pipe, Stdio::Pipe, Stdio::Pipe], ..SpawnOptions::default() };
        let child = spawn("node", &[script.as_str()], options).unwrap();
        let (three, four) = (child.stdio(3).unwrap().clone(), child.stdio(4).unwrap().clone());
        let (out, from_three, from_four) = (collect(child.stdout()), collect(&three), collect(&four));
        assert!(child.stdio(0).is_none() && child.stdin().is_destroyed() && child.stdio(9).is_none());
        three.write("one\n").await.unwrap();
        four.write("two\n").await.unwrap();
        assert!(until(|| text(&from_four).contains("two") && text(&from_three).contains("one"), 10_000).await);
        assert_eq!(text(&from_three), "three:one\n");
        assert_eq!(text(&from_four), "hello from 4\nfour:two\n");
        four.end();
        assert_eq!(child.closed().await.unwrap().code, Some(0));
        assert!(text(&out).ends_with("four ended\n"), "{}", text(&out));
        assert!(three.is_destroyed() && four.is_destroyed());
        assert!(three.write("x").await.is_err());
    });
}

#[test]
fn a_failed_start_with_extra_streams_is_reported() {
    run(async {
        let options = SpawnOptions { stdio: vec![Stdio::Pipe; 5], ..SpawnOptions::default() };
        let child = spawn("/nonexistent/prog", &[""; 0], options.clone()).unwrap();
        assert_eq!(child.exited().await.unwrap_err().code(), Some("ENOENT"));
        assert_eq!(child.closed().await.unwrap().code, Some(-2));
        // Peer closing an extra stream ends it on this side.
        let child = spawn("/bin/sh", &["-c", "exec 3<&-; read x; exit 0"], options).unwrap();
        child.stdio(3).unwrap().closed().await.unwrap();
        assert!(!child.has_exited());
        child.stdin().end();
        child.closed().await.unwrap();
    });
}

#[test]
fn only_a_detached_child_leaves_the_process_group() {
    run(async {
        let group = async |detached: bool| {
            let options = SpawnOptions { detached, ..SpawnOptions::default() };
            let child = spawn("/bin/sh", &["-c", "ps -o pgid= -p $$; echo $$"], options).unwrap();
            let out = collect(child.stdout());
            child.closed().await.unwrap();
            let numbers: Vec<i32> = text(&out).split_whitespace().map(|value| value.parse().unwrap()).collect();
            (numbers[0], numbers[1])
        };
        // SAFETY: getpgrp has no preconditions.
        let own = unsafe { libc::getpgrp() };
        assert_eq!(group(false).await.0, own);
        let (pgid, pid) = group(true).await;
        assert_eq!(pgid, pid);
    });
}

#[test]
fn stops_on_timeout_and_on_abort() {
    run(async {
        let started = Instant::now();
        let options = SpawnOptions { timeout_ms: Some(150), kill_signal: Signal::SIGKILL, ..SpawnOptions::default() };
        let child = spawn("/bin/sleep", &["30"], options).unwrap();
        assert_eq!(child.exited().await.unwrap().signal, Some(Signal::SIGKILL));
        assert!(started.elapsed() < Duration::from_secs(5));

        let controller = AbortController::new();
        let options = SpawnOptions { signal: Some(controller.signal()), ..SpawnOptions::default() };
        let child = spawn("/bin/sleep", &["30"], options.clone()).unwrap();
        let log = watch(&child);
        child.spawned().await.unwrap();
        controller.abort();
        child.closed().await.unwrap();
        assert_eq!(log.all()[1..], ["error The operation was aborted Some(\"ABORT_ERR\")", "exit None Some(SIGTERM)", "close None Some(SIGTERM)"]);
        let child = spawn("/bin/sleep", &["30"], options).unwrap();
        assert_eq!(child.exited().await.unwrap().signal, Some(Signal::SIGTERM));
    });
}

#[test]
fn carries_a_huge_line_in_pieces() {
    run(async {
        let child = spawn("node", &["-e", "process.stdout.write('é'.repeat(8000000) + '\\nshort\\n')"], SpawnOptions::default()).unwrap();
        let mut decoder = Utf8Decoder::new();
        let out = Rc::new(RefCell::new(String::new()));
        let sink = out.clone();
        let state = RefCell::new(std::mem::take(&mut decoder));
        child.stdout().on_data(move |chunk| sink.borrow_mut().push_str(&state.borrow_mut().write(chunk)));
        child.closed().await.unwrap();
        let out = out.borrow();
        let (line, rest) = out.split_once('\n').unwrap();
        assert!(line.len() == 16_000_000 && line.chars().all(|ch| ch == 'é'));
        assert_eq!(rest, "short\n");
    });
}

#[test]
fn leaves_no_descriptor_behind() {
    fn open() -> usize {
        std::fs::read_dir("/dev/fd").unwrap().count()
    }
    run(async {
        sh("true").closed().await.unwrap();
        settle().await;
        let before = open();
        for index in 0..30 {
            let stdio = vec![Stdio::Pipe; if index % 2 == 0 { 3 } else { 5 }];
            let child = spawn("/bin/echo", &["x"], SpawnOptions { stdio, ..SpawnOptions::default() }).unwrap();
            let missing = spawn("/nonexistent", &["x"], SpawnOptions::default()).unwrap();
            child.closed().await.unwrap();
            missing.closed().await.unwrap();
        }
        settle().await;
        // Other tests of this process open and close files at the same time.
        assert!(until(|| open() <= before + 10, 5000).await, "{before} -> {}", open());
    });
}

#[test]
fn listeners_can_be_removed_and_are_released_at_the_end() {
    run(async {
        let child = sh("echo a; read x; echo b; exit 0");
        let log = Log::new();
        let sink = log.clone();
        let first = child.stdout().on_data(move |_| sink.add("removed"));
        let held = Rc::new(());
        let (sink, keep) = (log.clone(), held.clone());
        child.on_close(move |_| {
            let _ = &keep;
            sink.add("close");
        });
        {
            let sink = log.clone();
            let _scope = child.stdout().on_data(move |_| sink.add("scoped")).until_drop();
            assert!(until(|| log.all().len() == 2, 5000).await);
        }
        first.off();
        child.stdin().write("\n").await.unwrap();
        child.closed().await.unwrap();
        settle().await;
        assert_eq!(log.all(), ["removed", "scoped", "close"]);
        assert_eq!(Rc::strong_count(&held), 1);
    });
}

#[test]
fn collects_tool_output_like_exec_file() {
    run(async {
        let run = |script: &'static str, options: ExecOptions| exec("/bin/sh", &["-c", script], options);
        let output = run("echo out; echo err >&2", ExecOptions::default()).await.unwrap();
        assert_eq!((output.stdout.as_str(), output.stderr.as_str()), ("out\n", "err\n"));

        let error = run("echo part; echo why >&2; exit 7", ExecOptions::default()).await.unwrap_err();
        assert_eq!(error.message(), "Command failed: /bin/sh -c echo part; echo why >&2; exit 7\nwhy\n");
        assert_eq!((error.get("code"), error.code()), (Some(7.into()), None));
        assert_eq!((error.get_str("stdout").as_deref(), error.get_str("stderr").as_deref()), (Some("part\n"), Some("why\n")));
        assert_eq!((error.get("killed"), error.get("signal")), (Some(false.into()), Some(tb_js::Value::Null)));

        let options = ExecOptions { timeout_ms: Some(100), ..ExecOptions::default() };
        let error = run("echo part; exec sleep 30", options).await.unwrap_err();
        assert_eq!((error.get("killed"), error.get_str("signal").as_deref()), (Some(true.into()), Some("SIGTERM")));

        let options = ExecOptions { max_buffer: 10, ..ExecOptions::default() };
        let error = run("echo 0123456789abc; exec sleep 30", options).await.unwrap_err();
        assert_eq!((error.message(), error.name()), ("stdout maxBuffer length exceeded", "RangeError"));
        assert_eq!(error.code(), Some("ERR_CHILD_PROCESS_STDIO_MAXBUFFER"));
        assert_eq!(error.get_str("stdout").as_deref(), Some("0123456789"));

        let error: JsError = exec("/nonexistent/tool", &["a"], ExecOptions::default()).await.unwrap_err();
        assert_eq!((error.code(), error.get_str("cmd").as_deref()), (Some("ENOENT"), Some("/nonexistent/tool a")));
    });
}

#[test]
fn the_open_file_limit_reaches_the_child() {
    run(async {
        child::raise_open_file_limit();
        let child = sh("ulimit -n");
        let out = collect(child.stdout());
        child.closed().await.unwrap();
        let limit = text(&out).trim().parse::<u64>().unwrap_or(u64::MAX);
        assert!(limit >= 4096, "{limit}");
    });
}
