//! The worker's answers to its Hub, over a real channel.
#![cfg(unix)]
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::Duration;

use tb_gateway::control::DrainBlocker;
use tb_gateway::control_channel::{ControlChannel, ControlStreams};
use tb_gateway::supervision::{Admission, Supervision};
use tb_js::promise::LocalFuture;
use tb_js::{Deferred, JsError, Promise, Res, Value, json, obj};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// The Hub's end of the channel.
struct Parent {
    lines: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    output: Option<tokio::net::unix::OwnedWriteHalf>,
}

impl Parent {
    async fn send(&mut self, value: Value) {
        self.output.as_mut().unwrap().write_all(format!("{}\n", json::stringify(&value)).as_bytes()).await.unwrap();
    }
    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line()).await.expect("a message").unwrap().unwrap();
        json::parse(&line).unwrap()
    }
    /// Asks and returns the phase (with blockers) of the answer.
    async fn manual(&mut self, kind: &str, generation: &str) -> (String, Value) {
        self.send(obj! { "type": format!("restart.manual.{kind}"), "generation": generation, "requestId": "ask" }).await;
        let answer = self.next().await;
        assert_eq!((&answer["type"], &answer["generation"], &answer["requestId"]), (&"restart.manual.result".into(), &generation.into(), &"ask".into()));
        (answer["phase"].as_str().unwrap().to_owned(), answer["blockers"].clone())
    }
}

#[derive(Default)]
struct Work {
    log: RefCell<Vec<&'static str>>,
    resume: RefCell<Option<Promise<()>>>,
}

impl Admission for Work {
    fn pause(&self) {
        self.log.borrow_mut().push("pause");
    }
    fn resume_schedules(&self) -> LocalFuture<'static, Res> {
        self.log.borrow_mut().push("schedules");
        let resume = self.resume.borrow().clone();
        Box::pin(async move {
            match resume {
                Some(resume) => resume.await,
                None => Ok(()),
            }
        })
    }
    fn resume_queue(&self) {
        self.log.borrow_mut().push("queue");
    }
    fn disconnect(&self) -> Option<Promise<()>> {
        self.log.borrow_mut().push("disconnect");
        Some(Promise::start(async { Ok(()) }))
    }
}

struct Worker {
    parent: Parent,
    supervision: Supervision,
    work: Rc<Work>,
    busy: Rc<Cell<usize>>,
}

impl Worker {
    async fn start() -> Self {
        let (input, their_output) = UnixStream::pair().unwrap();
        let (their_input, output) = UnixStream::pair().unwrap();
        let file = |stream: UnixStream| std::fs::File::from(OwnedFd::from(stream));
        let listen = |stream: UnixStream| {
            stream.set_nonblocking(true).unwrap();
            tokio::net::UnixStream::from_std(stream).unwrap()
        };
        let supervision = Supervision::new("bot");
        let (heard, gone) = (supervision.clone(), supervision.clone());
        let control =
            ControlChannel::start(ControlStreams { input: file(input), output: file(output) }, move |value| heard.message(&value), move || gone.stop())
                .unwrap();
        supervision.attach_control(control);
        let mut parent = Parent { lines: BufReader::new(listen(their_input).into_split().0).lines(), output: Some(listen(their_output).into_split().1) };
        assert_eq!(parent.next().await, obj! { "type": "restart.manual.capable", "pid": std::process::id() });
        Self { parent, supervision, work: Rc::default(), busy: Rc::default() }
    }

    fn arm(&self) {
        self.supervision.set_admission(self.work.clone());
        let (busy, pending) = (self.busy.clone(), self.supervision.clone());
        self.supervision.arm(move || {
            let mut blockers = Vec::new();
            for (kind, count) in [("transport", pending.pending_receipts()), ("turn", busy.get()), ("worker", busy.get())] {
                if count > 0 {
                    blockers.push(DrainBlocker { bot_id: "bot".into(), conversation_key: None, kind, count });
                }
            }
            blockers
        });
    }

    async fn stopped(&self, within_ms: u64) -> bool {
        tokio::time::timeout(Duration::from_millis(within_ms), self.supervision.wait_stopped()).await.is_ok()
    }

    fn log(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.work.log.borrow_mut())
    }
}

fn run(test: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, test);
}

#[test]
fn a_manual_restart_waits_for_work_and_can_be_cancelled() {
    run(async {
        let mut worker = Worker::start().await;
        assert_eq!(worker.parent.manual("status", "one").await, ("absent".into(), Value::Null));
        // Asked before startup has finished: it waits, without a reason yet.
        assert_eq!(worker.parent.manual("start", "one").await, ("waiting".into(), Value::Null));
        worker.busy.set(2);
        worker.arm();
        assert_eq!(worker.log(), ["pause"]);
        let blockers = json::parse(r#"[{"type":"turn","count":2},{"type":"native_work","count":2}]"#).unwrap();
        assert_eq!(worker.parent.manual("status", "one").await, ("waiting".into(), blockers));
        assert_eq!(worker.parent.manual("start", "two").await.0, "unavailable");
        assert!(!worker.stopped(600).await);

        assert_eq!(worker.parent.manual("cancel", "one").await.0, "cancelled");
        assert_eq!(worker.log(), ["schedules", "queue"]);
        assert_eq!(worker.parent.manual("status", "one").await.0, "cancelled");
        assert!(!worker.supervision.restarting() && !worker.supervision.admission_paused());
        worker.busy.set(0);
        assert!(!worker.stopped(600).await, "a cancelled restart does not fire");

        assert_eq!(worker.parent.manual("start", "two").await.0, "waiting");
        assert!(worker.stopped(1_000).await && worker.supervision.restarting());
        assert_eq!(worker.parent.manual("cancel", "two").await.0, "retiring");
    });
}

#[test]
fn a_cancellation_that_cannot_resume_keeps_the_restart() {
    run(async {
        let mut worker = Worker::start().await;
        worker.busy.set(1);
        worker.arm();
        assert_eq!(worker.parent.manual("start", "one").await.0, "waiting");
        *worker.work.resume.borrow_mut() = Some(Promise::start(async { Err(JsError::new("cron_resume_failed")) }));
        assert_eq!(worker.parent.manual("cancel", "one").await.0, "unavailable");
        assert_eq!(worker.log(), ["pause", "schedules", "pause"]);

        // While the schedules resume, the worker may not retire; two callers
        // share one cancellation and a newer pause wins.
        let held: Deferred<()> = Deferred::new();
        *worker.work.resume.borrow_mut() = Some(held.promise());
        for id in ["first", "second"] {
            worker.parent.send(obj! { "type": "restart.manual.cancel", "generation": "one", "requestId": id }).await;
        }
        worker.busy.set(0);
        assert!(!worker.stopped(600).await);
        worker.supervision.pause_admission();
        held.resolve(());
        for id in ["first", "second"] {
            let answer = worker.parent.next().await;
            assert_eq!((&answer["requestId"], &answer["phase"]), (&id.into(), &"unavailable".into()));
        }
        assert_eq!(worker.log(), ["schedules", "pause"]);
        assert!(worker.stopped(1_000).await);
    });
}

#[test]
fn a_drain_leaves_only_after_the_commit() {
    run(async {
        let mut worker = Worker::start().await;
        worker.arm();
        worker.parent.send(obj! { "type": "drain.whenIdle", "requestId": "drain" }).await;
        assert_eq!(worker.parent.next().await, obj! { "type": "restart.queued", "requestId": "drain", "pid": std::process::id() });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let status = |drain: &str| obj! { "type": "drain.status", "requestId": "status", "drainId": drain };
        worker.parent.send(status("other")).await;
        assert_eq!(worker.parent.next().await["idle"], false);
        worker.parent.send(status("drain")).await;
        assert_eq!(
            json::stringify(&worker.parent.next().await),
            format!(r#"{{"type":"drain.status.result","requestId":"status","drainId":"drain","pid":{},"idle":true,"blockers":[]}}"#, std::process::id())
        );
        assert!(!worker.stopped(600).await, "prepared, not committed");

        worker.parent.send(obj! { "type": "drain.cancel", "requestId": "undo" }).await;
        assert_eq!(worker.parent.next().await, obj! { "type": "drain.cancelled", "requestId": "undo", "pid": std::process::id(), "ok": true });
        assert_eq!(worker.log(), ["pause", "schedules", "queue"]);
        worker.parent.send(obj! { "type": "drain.commit", "drainId": "drain" }).await;
        assert!(!worker.stopped(600).await, "a late commit changes nothing");

        worker.parent.send(obj! { "type": "drain.whenIdle", "requestId": "again" }).await;
        worker.parent.next().await;
        worker.parent.send(obj! { "type": "drain.commit", "drainId": "again" }).await;
        assert!(worker.stopped(1_000).await && worker.supervision.restarting());
    });
}

#[test]
fn a_cancelled_drain_keeps_a_pending_restart() {
    run(async {
        let mut worker = Worker::start().await;
        worker.busy.set(1);
        worker.arm();
        worker.parent.send(obj! { "type": "restart.whenIdle" }).await;
        worker.parent.send(obj! { "type": "drain.whenIdle", "requestId": "drain" }).await;
        assert_eq!(worker.parent.next().await["type"], "restart.queued");
        assert_eq!(worker.parent.manual("start", "one").await.0, "draining");
        worker.parent.send(obj! { "type": "drain.cancel" }).await;
        assert_eq!(worker.parent.manual("start", "one").await.0, "required");
        assert_eq!(worker.log(), ["pause", "pause"], "the queue stays closed");
        worker.busy.set(0);
        assert!(worker.stopped(1_000).await && worker.supervision.restarting());
    });
}

#[test]
fn stops_when_told_or_when_the_parent_is_gone() {
    run(async {
        for told in [true, false] {
            let mut worker = Worker::start().await;
            worker.busy.set(1);
            if told {
                // Before anything is connected: the connection closes as soon as it exists.
                worker.parent.send(obj! { "type": "shutdown.now" }).await;
                assert!(worker.stopped(1_000).await);
                worker.arm();
            } else {
                worker.arm();
                worker.parent.output = None;
                assert!(worker.stopped(1_000).await);
            }
            assert_eq!(worker.log(), ["pause", "disconnect"]);
            assert!(worker.supervision.stop_requested() && !worker.supervision.restarting());
            worker.supervision.channel_stop().unwrap().await.unwrap();
        }
    });
}

#[test]
fn a_changed_engine_program_hands_over_once() {
    run(async {
        let mut worker = Worker::start().await;
        worker.busy.set(1);
        worker.arm();
        let changed = worker.supervision.clone();
        worker.supervision.set_check_cli(move || {
            changed.require_restart_for_cli("codex");
            false
        });
        assert_eq!(worker.parent.manual("start", "one").await.0, "waiting");
        worker.parent.send(obj! { "type": "restart.manual.cancel", "generation": "one", "requestId": "ask" }).await;
        assert_eq!(worker.parent.next().await, obj! { "type": "worker.cli_not_ready", "pid": std::process::id(), "engine": "codex" });
        assert_eq!(worker.parent.next().await["phase"], "required");
        worker.supervision.require_restart_for_cli("codex");
        worker.busy.set(0);
        assert!(worker.stopped(1_000).await && worker.supervision.restarting());
        worker.supervision.cli_not_ready_notice().unwrap().await.unwrap();
    });
}
