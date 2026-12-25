//! Helpers that look at files, processes or pipes. Ports of
//! tests/thread-writer-lock.test.ts, generated-files, the pipe part of
//! deepseek-app-tools.
#![cfg(unix)]
mod common;

use std::cell::{Cell, RefCell};
use std::os::unix::fs::symlink;
use std::rc::Rc;

use common::{Log, TempDir, alive, run, settle, until};
use tb_engine_api::{EngineTask, EventSink, TaskStatus};
use tb_engine_kit::background_processes::{KillOutcome, ProcessRole, kill_instance_group_orphans, kill_instance_group_process, list_instance_process_group};
use tb_engine_kit::child::{ExecFn, ExecHandle, ExecOutput, Pipe, SpawnOptions, exec, spawn};
use tb_engine_kit::env::Env;
use tb_engine_kit::generated_files::append_saved_artifact_delivery_tags;
use tb_engine_kit::native_app_pipe::{NativeAppPipe, PipeHandler};
use tb_engine_kit::task_input::{bind_engine_task, bind_task_event_sink, engine_task_input, task_event_input};
use tb_engine_kit::thread_writer_lock::{
    describe_lock_holder_app, find_thread_writer_lock_holder, render_thread_writer_lock_diagnosis, resolve_codex_home, resolve_thread_writer_lock_path,
};
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, Value, json};

const CHATGPT_APP: &str = "/Applications/ChatGPT.app/Contents/Resources/codex -c features.code_mode_host=true app-server";

/// `lsof` and `ps` with fixed answers.
fn tools(lsof: Result<&'static str, &'static str>, ps: &'static str) -> Option<ExecFn> {
    Some(Rc::new(move |file, args, options| {
        assert_eq!(options.timeout_ms, Some(3000));
        let output = |stdout: &str| Promise::resolved(ExecOutput { stdout: stdout.to_owned(), stderr: String::new() });
        let result = match (file, lsof) {
            ("lsof", Ok(pids)) => {
                assert_eq!(args, ["-t", "/home/a/.codex/thread-writer-locks/thread-1.lock"]);
                output(pids)
            }
            ("lsof", Err(error)) => Promise::rejected(JsError::new(error)),
            _ => {
                assert_eq!((args[0], args[2], args[3]), ("-p", "-o", "args="));
                output(ps)
            }
        };
        ExecHandle::new(result, || {})
    }))
}

#[test]
fn names_the_holder_of_a_writer_lock() {
    run(async {
        let find = async |lsof, ps| find_thread_writer_lock_holder("/home/a/.codex", "thread-1", Some(999), tools(lsof, ps)).await;
        let desktop = "/Applications/ChatGPT.app/Contents/Resources/codex app-server\n";
        for pids in ["77164\n", "999\n77164\n", "0\n junk\n+77164 x\n"] {
            let holder = find(Ok(pids), desktop).await.unwrap();
            assert_eq!((holder.pid, holder.is_own_child, holder.app_label), (77164, false, Some("ChatGPT 桌面应用")));
            let text = render_thread_writer_lock_diagnosis(Some(&holder));
            assert!(text.contains("ChatGPT 桌面应用") && text.contains("重启本 bot 无效"));
        }
        let own = find(Ok("999\n"), "node /opt/homebrew/bin/codex app-server\n").await.unwrap();
        assert!(own.is_own_child && render_thread_writer_lock_diagnosis(Some(&own)).contains("本 bot 自己的引擎进程"));
        assert_eq!(find(Ok(""), "").await, None);
        assert_eq!(find(Err("spawn lsof ENOENT"), "").await, None);
        assert_eq!(find(Ok("5\n"), " \n").await.unwrap().command, None);
        assert!(render_thread_writer_lock_diagnosis(None).contains("未能查到占用方"));

        assert_eq!(resolve_thread_writer_lock_path("/h/.codex", "t1"), "/h/.codex/thread-writer-locks/t1.lock");
        assert_eq!(resolve_codex_home(Some("/custom"), &Env::new()), "/custom");
        assert_eq!(resolve_codex_home(None, &[("CODEX_HOME", "/env")].into_iter().collect()), "/env");
        assert_eq!(describe_lock_holder_app(CHATGPT_APP), Some("ChatGPT 桌面应用"));
        assert_eq!(describe_lock_holder_app("node /opt/homebrew/bin/codex app-server"), Some("另一个 Codex app-server"));
        assert_eq!(describe_lock_holder_app("/usr/bin/vim notes.txt"), None);

        // The real tools, asked about a lock this process holds open.
        let home = TempDir::new("locks");
        let lock = home.write("thread-writer-locks/mine.lock", "");
        let _open = std::fs::File::open(lock).unwrap();
        if exec("lsof", &["-v"], Default::default()).await.is_ok() {
            let holder = find_thread_writer_lock_holder(&home.text(), "mine", Some(std::process::id()), None).await.unwrap();
            assert!(holder.is_own_child && holder.command.is_some());
            assert_eq!(find_thread_writer_lock_holder(&home.text(), "other", None, None).await, None);
        }
    });
}

#[test]
fn tags_saved_files_of_the_workspace_only() {
    run(async {
        let dir = TempDir::new("artifacts");
        let workspace = dir.path("workspace");
        let (image, csv) = (dir.write("workspace/chart.png", "png"), dir.write("workspace/report data.csv", "a,b\n"));
        let text = format!("saved {image}\nSaved image to {image}\nwrote file \"{csv}\"\n结果已保存到：{image}\n报告已生成 {csv}");
        let tagged = append_saved_artifact_delivery_tags(&text, &workspace).await;
        assert_eq!(tagged, format!("{text}\n[send-image:{image}]\n[send-file:{csv}]"));
        assert_eq!(append_saved_artifact_delivery_tags(&tagged, &workspace).await, tagged);

        let outside = dir.write("outside.png", "outside");
        let hidden = dir.write("workspace/.private/secret.png", "hidden");
        let unsupported = dir.write("workspace/state.json", "{}");
        symlink(&outside, dir.path("workspace/escaped.png")).unwrap();
        std::fs::create_dir(dir.path("workspace/folder.png")).unwrap();
        let refused =
            [&outside, &dir.path("workspace/escaped.png"), &hidden, &unsupported, &dir.path("workspace/missing.pdf"), &dir.path("workspace/folder.png")];
        let mut text = refused.map(|file| format!("saved {file}")).join("\n");
        text.push_str(&format!("\ntraceback referenced {image}"));
        assert_eq!(append_saved_artifact_delivery_tags(&text, &workspace).await, text);
        assert_eq!(append_saved_artifact_delivery_tags(&format!("saved {image}"), &dir.path("nowhere")).await, format!("saved {image}"));
    });
}

#[test]
fn work_belongs_to_the_message_that_started_it() {
    let sink = || -> EventSink { Rc::new(|_| Promise::resolved(())) };
    let (first, second) = (bind_task_event_sink(sink(), Some("one")), bind_task_event_sink(sink(), None));
    assert_eq!(task_event_input(Some(&first.clone())).as_deref(), Some("one"));
    assert_eq!((task_event_input(Some(&second)), task_event_input(None)), (None, None));
    assert_eq!(task_event_input(Some(&bind_task_event_sink(first.clone(), Some("two")))).as_deref(), Some("two"));
    drop(first);
    for _ in 0..50 {
        assert_eq!(task_event_input(Some(&sink())), None);
    }
    let task = |id: &str, updated_at: f64| -> EngineTask {
        serde_json::from_value(json!({
            "id": id, "label": "x", "kind": "shell", "mode": "background", "status": TaskStatus::Running, "canStop": false, "updatedAt": updated_at,
        }))
        .unwrap()
    };
    let bound = bind_engine_task(task("a", 1.0), Some("one"));
    assert_eq!(engine_task_input(&bound).as_deref(), Some("one"));
    assert_eq!(engine_task_input(&bound.clone()).as_deref(), Some("one"));
    assert_eq!((engine_task_input(&task("a", 2.0)), engine_task_input(&task("b", 1.0))), (None, None));
}

/// Two ends that talk to each other; the first serves `handler`.
fn paired(handler: PipeHandler, closed: &Log) -> (NativeAppPipe, NativeAppPipe, Pipe) {
    let (ours, theirs) = Pipe::pair();
    let log = closed.clone();
    let host = NativeAppPipe::new(ours.clone(), ours, handler, Some(Box::new(move || log.add("host"))));
    let child = NativeAppPipe::new(theirs.clone(), theirs.clone(), Rc::new(|_, _, _| Promise::resolved(Some(json!({})))), None);
    (host, child, theirs)
}

fn echo() -> PipeHandler {
    Rc::new(|_, payload, _| Promise::resolved(payload))
}

fn message(result: Res<Option<Value>>) -> String {
    result.unwrap_err().message().to_owned()
}

/// Every request has a payload; without one the other side refuses the frame.
const NO_PAYLOAD: Option<Value> = Some(Value::Null);

#[test]
fn a_private_pipe_matches_answers_and_carries_cancels() {
    run(async {
        let running = Rc::new(RefCell::new(None::<AbortSignal>));
        let seen = running.clone();
        let handler: PipeHandler = Rc::new(move |method, payload, signal| match method.as_str() {
            "echo" => Promise::resolved(payload),
            "nothing" => Promise::resolved(None),
            "fail" => Promise::rejected(JsError::new("private-secret")),
            _ => {
                *seen.borrow_mut() = Some(signal.clone());
                Promise::start(async move {
                    signal.cancelled().await;
                    Ok(Some(json!("stopped")))
                })
            }
        });
        let closed = Log::new();
        let (host, child, _) = paired(handler, &closed);
        let answers = [json!("one"), json!("中文"), Value::Null].map(|payload| (child.request("echo", Some(payload.clone()), None, None), payload));
        for (answer, expected) in answers {
            assert_eq!(answer.await.unwrap(), Some(expected));
        }
        assert_eq!(child.request("nothing", NO_PAYLOAD, None, None).await.unwrap(), None);
        let failed = message(child.request("fail", NO_PAYLOAD, None, None).await);
        assert!(failed.contains("delivery may have occurred") && !failed.contains("secret"));

        let abort = AbortController::new();
        let slow = child.request("slow", NO_PAYLOAD, Some(&abort.signal()), None);
        assert!(until(|| running.borrow().is_some(), 1000).await);
        abort.abort();
        assert!(message(slow.await).contains("cancelled"));
        assert!(until(|| running.borrow().as_ref().is_some_and(AbortSignal::is_aborted), 1000).await);
        assert!(message(child.request("slow", NO_PAYLOAD, Some(&abort.signal()), None).await).contains("unavailable"));
        running.take();
        let slow = child.request("slow", NO_PAYLOAD, None, Some(30));
        assert!(message(slow.await).contains("timed out"));
        assert!(until(|| running.borrow().as_ref().is_some_and(AbortSignal::is_aborted), 1000).await);

        // Closing one side ends the other, and every request.
        let slow = child.request("slow", NO_PAYLOAD, None, None);
        settle().await;
        host.close();
        host.close();
        assert!(message(slow.await).contains("closed"));
        assert!(!host.available() && !child.available());
        assert_eq!(closed.all(), ["host"]);
        assert!(message(child.request("echo", NO_PAYLOAD, None, None).await).contains("unavailable"));
    });
}

#[test]
fn a_private_pipe_refuses_what_is_too_large_or_malformed() {
    run(async {
        let large = "x".repeat(1024 * 1024 + 1);
        let id = "9b2f7a52-6c0e-4b57-9a3a-0c1f5f1f2a11";
        for invalid in [
            "not-json\n".to_owned(),
            large.clone(),
            format!("{{\"v\":1,\"type\":\"cancel\",\"id\":\"{id}\",\"extra\":1}}\n"),
            format!("{{\"v\":2,\"type\":\"cancel\",\"id\":\"{id}\"}}\n"),
            "{\"v\":1,\"type\":\"cancel\",\"id\":\"no\"}\n".to_owned(),
            // The same request twice.
            format!("{{\"v\":1,\"type\":\"request\",\"id\":\"{id}\",\"method\":\"wait\",\"payload\":1}}\n").repeat(2),
        ] {
            let closed = Log::new();
            let (host, child, raw) = paired(Rc::new(|_, _, _| Promise::start(std::future::pending())), &closed);
            let pending = child.request("work", NO_PAYLOAD, None, None);
            drop(raw.write(invalid));
            assert!(message(pending.await).contains("closed"));
            assert!(until(|| !host.available(), 1000).await);
            assert_eq!(closed.all(), ["host"]);
        }
        let oversized = large.clone();
        let handler: PipeHandler = Rc::new(move |method, payload, _| Promise::resolved(if method == "large" { Some(json!(oversized)) } else { payload }));
        let (_host, child, _) = paired(handler, &Log::new());
        assert!(message(child.request("echo", Some(json!(large)), None, None).await).contains("not dispatched"));
        assert_eq!(child.request("echo", Some(json!("still available")), None, None).await.unwrap(), Some(json!("still available")));
        assert!(message(child.request("large", NO_PAYLOAD, None, None).await).contains("delivery may have occurred"));
        assert_eq!(child.request("echo", Some(json!("after")), None, None).await.unwrap(), Some(json!("after")));

        // 128 requests at once and no more.
        let (_host, child, _) = paired(Rc::new(|_, _, _| Promise::start(std::future::pending())), &Log::new());
        let waiting: Vec<_> = (0..128).map(|_| child.request("wait", NO_PAYLOAD, None, None)).collect();
        assert!(message(child.request("wait", NO_PAYLOAD, None, None).await).contains("Too many"));
        settle().await;
        assert!(waiting.iter().all(|request| !request.is_settled()));
        child.close();
        for request in waiting {
            assert!(message(request.await).contains("closed"));
        }

        // The handler may answer in any order.
        let turn = Rc::new(Cell::new(0));
        let handler: PipeHandler = Rc::new(move |_, payload, _| {
            let delay = 40 - 10 * turn.replace(turn.get() + 1);
            Promise::start(async move {
                tb_js::time::sleep(delay).await;
                Ok(payload)
            })
        });
        let (_host, child, _) = paired(handler, &Log::new());
        let answers: Vec<_> = (0..4).map(|number| child.request("echo", Some(json!(number)), None, None)).collect();
        for (number, answer) in answers.into_iter().enumerate() {
            assert_eq!(answer.await.unwrap(), Some(json!(number)));
        }
        let (_host, child, _) = paired(echo(), &Log::new());
        assert_eq!(
            child.request("echo", Some(json!({ "b": [1, 2.5, null], "a": "\n" })), None, None).await.unwrap(),
            Some(json!({ "b": [1, 2.5, null], "a": "\n" }))
        );
    });
}

const OWN_GROUP: &str = "TB_KIT_OWN_GROUP";

/// Runs `lists_and_ends_only_its_own_group` in a process group of its own, so
/// that it can never see what belongs to somebody else.
#[test]
fn background_work_is_found_in_the_own_group() {
    run(async {
        let mut env = Env::current();
        env.set(OWN_GROUP, "1");
        let options = SpawnOptions { detached: true, env: Some(env), ..SpawnOptions::default() };
        let program = std::env::current_exe().unwrap();
        let child = spawn(program.to_str().unwrap(), &["--exact", "lists_and_ends_only_its_own_group", "--nocapture"], options).unwrap();
        let output = Log::new();
        for stream in [child.stdout(), child.stderr()] {
            let output = output.clone();
            stream.on_data(move |chunk| output.add(String::from_utf8_lossy(chunk)));
        }
        let exit = child.closed().await.unwrap();
        assert_eq!(exit.code, Some(0), "{}", output.all().concat());
        assert!(output.all().concat().contains("1 passed"));
    });
}

#[test]
fn lists_and_ends_only_its_own_group() {
    if std::env::var(OWN_GROUP).is_err() {
        return;
    }
    run(async {
        let engine = spawn("/bin/sh", &["-c", "sleep 31 & wait"], SpawnOptions::default()).unwrap();
        let foreign = spawn("/bin/sleep", &["32"], SpawnOptions { detached: true, ..SpawnOptions::default() }).unwrap();
        // Its shell ends at once, so the sleep belongs to pid 1.
        let left = exec("/bin/sh", &["-c", "sleep 33 >/dev/null 2>&1 & echo $!"], Default::default()).await.unwrap();
        let orphan: u32 = left.stdout.trim().parse().unwrap();
        let (engine_pid, foreign_pid) = (engine.pid().unwrap(), foreign.pid().unwrap());
        let mut group = Vec::new();
        for _ in 0..100 {
            group = list_instance_process_group().await.unwrap().unwrap();
            group.retain(|row| !row.command.starts_with("ps ") && !row.command.starts_with('('));
            if group.len() == 3 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let role = |pid: u32| group.iter().find(|row| row.pid == pid).map(|row| row.role);
        assert_eq!((role(engine_pid), role(orphan), role(foreign_pid)), (Some(ProcessRole::Engine), Some(ProcessRole::Orphan), None), "{group:?}");
        let tool = group.iter().find(|row| row.role == ProcessRole::Child).unwrap();
        assert_eq!((tool.ppid, tool.command.as_str()), (engine_pid, "sleep 31"));

        assert_eq!(kill_instance_group_process(std::process::id()).await.unwrap(), KillOutcome::IsService);
        assert_eq!(kill_instance_group_process(foreign_pid).await.unwrap(), KillOutcome::NotInGroup);
        assert_eq!(kill_instance_group_orphans().await.unwrap(), Some(vec![orphan]));
        assert!(until(|| !alive(orphan), 3000).await);
        assert!(alive(engine_pid) && alive(tool.pid) && alive(foreign_pid));
        assert_eq!(kill_instance_group_process(engine_pid).await.unwrap(), KillOutcome::Killed);
        assert!(until(|| !alive(engine_pid) && !alive(tool.pid), 3000).await);
        assert!(foreign.kill(tb_engine_kit::child::Signal::SIGKILL));
        foreign.exited().await.unwrap();
    });
}
