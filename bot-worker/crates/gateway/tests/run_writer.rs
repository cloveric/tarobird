//! tests/gateway-run-writer.test.ts
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use tb_gateway::run_writer::{RunTarget, RunWriter};
use tb_js::{Deferred, JsError, Promise, Value};
use tb_protocol::run::{EntryKind, EntryStatus, RunEntry};

/// `(message, run, [(seq, revision)])` of every request.
type Writes = Rc<RefCell<Vec<(String, String, Vec<(i64, i64)>)>>>;

fn target() -> RunTarget {
    RunTarget { message_id: "message".into(), conversation_id: "conversation".into(), run_id: "run".into() }
}

fn plain(seq: i64, revision: i64) -> RunEntry {
    RunEntry { text: Some("evidence".into()), ..RunEntry::new(seq, revision, EntryKind::Tool, EntryStatus::Done, 1.0) }
}

fn entry(seq: i64, revision: i64) -> Rc<RunEntry> {
    Rc::new(plain(seq, revision))
}

fn of_kind(seq: i64, revision: i64, kind: EntryKind) -> Rc<RunEntry> {
    Rc::new(RunEntry { kind, ..plain(seq, revision) })
}

/// Records writes; the first one waits for `gate`.
fn recording(gate: Option<Deferred<()>>) -> (RunWriter, Writes) {
    let writes: Writes = Rc::default();
    let seen = writes.clone();
    let writer = RunWriter::new(move |input| {
        let entries = input["entries"].as_array().unwrap().iter().map(|entry| (entry["seq"].as_i64().unwrap(), entry["revision"].as_i64().unwrap()));
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        seen.borrow_mut().push((text(&input["messageId"]), text(&input["runId"]), entries.collect()));
        let wait = gate.as_ref().filter(|_| seen.borrow().len() == 1).map(Deferred::promise);
        Box::pin(async move {
            match wait {
                Some(wait) => wait.await,
                None => Ok(()),
            }
        })
    });
    (writer, writes)
}

fn flat(writes: &Writes) -> Vec<(i64, i64)> {
    writes.borrow().iter().flat_map(|(_, _, entries)| entries.clone()).collect()
}

fn run(test: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, test);
}

async fn until(check: impl Fn() -> bool) {
    for _ in 0..200 {
        if check() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("never happened");
}

async fn after(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

#[test]
fn holds_evidence_behind_publication_and_releases_it_once() {
    run(async {
        let (writer, writes) = recording(None);
        let held = writer.hold_for_publication(&target(), writer.capture(&target(), &[entry(1, 1)]).unwrap());
        after(5).await;
        assert!(writes.borrow().is_empty() && writer.is_busy() && writer.has_pending(&target()));
        held.release();
        until(|| writes.borrow().len() == 1).await;
        assert_eq!(flat(&writes), [(1, 1)]);
        writer.stop().await.unwrap();
        assert!(!writer.is_busy());
    });
}

#[test]
fn saves_the_latest_held_revision_on_stop() {
    run(async {
        let gate = Deferred::new();
        let (writer, writes) = recording(Some(gate.clone()));
        writer.enqueue(&target(), vec![entry(1, 1)]);
        until(|| writes.borrow().len() == 1).await;
        let held = writer.hold_for_publication(&target(), writer.capture(&target(), &[entry(1, 2), entry(2, 1)]).unwrap());
        let stopping = writer.stop();
        held.release();
        assert_eq!(flat(&writes), [(1, 1), (1, 2), (2, 1)]);
        gate.resolve(());
        stopping.await.unwrap();
        assert!(!writer.is_busy());
    });
}

#[test]
fn body_text_waits_for_a_bounded_time_and_a_flush_does_not() {
    run(async {
        let (writer, writes) = recording(None);
        writer.enqueue(&target(), vec![of_kind(1, 1, EntryKind::Text)]);
        assert!(writer.is_busy());
        after(100).await;
        writer.enqueue(&target(), vec![of_kind(1, 2, EntryKind::Text)]);
        after(60).await;
        assert!(writes.borrow().is_empty());
        after(80).await;
        assert_eq!(flat(&writes), [(1, 2)]);
        let started = std::time::Instant::now();
        assert!(writer.flush(&target(), vec![of_kind(1, 3, EntryKind::Text)]).await);
        assert!(started.elapsed() < Duration::from_millis(100));
        assert_eq!(flat(&writes), [(1, 2), (1, 3)]);
        writer.stop().await.unwrap();
    });
}

#[test]
fn thoughts_tools_and_stop_bypass_the_delay() {
    run(async {
        let (writer, writes) = recording(None);
        writer.enqueue(&target(), vec![of_kind(1, 1, EntryKind::Text)]);
        writer.enqueue(&target(), vec![entry(2, 1)]);
        until(|| flat(&writes) == [(1, 1), (2, 1)]).await;
        writer.enqueue(&target(), vec![of_kind(3, 1, EntryKind::Thinking)]);
        until(|| flat(&writes).len() == 3).await;
        writer.enqueue(&target(), vec![of_kind(4, 1, EntryKind::Text)]);
        writer.stop().await.unwrap();
        assert_eq!(flat(&writes), [(1, 1), (2, 1), (3, 1), (4, 1)]);
        after(300).await;
        assert_eq!(writes.borrow().len(), 3);
    });
}

#[test]
fn coalesces_revisions_behind_one_request() {
    run(async {
        let gate = Deferred::new();
        let (writer, writes) = recording(Some(gate.clone()));
        writer.enqueue(&target(), vec![entry(1, 1), entry(2, 1)]);
        until(|| writes.borrow().len() == 1).await;
        for revision in 2..=40 {
            writer.enqueue(&target(), vec![entry(1, revision), entry(3, revision)]);
        }
        assert!(writes.borrow().len() == 1 && writer.is_busy());
        let target = target();
        let (ok, _) = tokio::join!(writer.flush(&target, vec![entry(1, 41), entry(4, 1)]), async { gate.resolve(()) });
        assert!(ok);
        assert_eq!(flat(&writes), [(1, 1), (2, 1), (3, 40), (4, 1), (1, 41)]);
        assert!(writer.flush(&target, vec![entry(1, 40)]).await);
        assert_eq!(writes.borrow().len(), 2);
        writer.stop().await.unwrap();
    });
}

#[test]
fn bounds_batches_and_takes_turns_between_runs() {
    run(async {
        let gate = Deferred::new();
        let (writer, writes) = recording(Some(gate.clone()));
        let large = |seq| Rc::new(RunEntry { text: Some("字".repeat(32768)), output: Some("字".repeat(32768)), ..plain(seq, 1) });
        let other = RunTarget { message_id: "other".into(), ..target() };
        let other_run = RunTarget { run_id: "other_run".into(), ..target() };
        let target = target();
        let results = tokio::join!(writer.flush(&target, (1..=10).map(large).collect()), async {
            until(|| writes.borrow().len() == 1).await;
            let both = futures_util::future::join(writer.flush(&other, vec![entry(1, 2)]), writer.flush(&other_run, vec![entry(1, 3)]));
            gate.resolve(());
            both.await
        });
        assert_eq!(results, (true, (true, true)));
        writer.stop().await.unwrap();
        let writes = writes.borrow();
        assert_eq!((writes[1].0.as_str(), writes[2].1.as_str()), ("other", "other_run"));
        assert!(writes.iter().filter(|write| write.0 == "message" && write.1 == "run").all(|write| write.2.len() == 1));
    });
}

/// Fails with the text in `failure`, if any, and counts the calls.
fn failing(message: &'static str) -> (RunWriter, Rc<Cell<bool>>, Rc<Cell<usize>>) {
    let (fail, calls) = (Rc::new(Cell::new(true)), Rc::new(Cell::new(0)));
    let (failing, counted) = (fail.clone(), calls.clone());
    let writer = RunWriter::new(move |_| {
        counted.set(counted.get() + 1);
        let fail = failing.get();
        Box::pin(async move { if fail { Err(JsError::new(message)) } else { Ok(()) } })
    });
    (writer, fail, calls)
}

#[test]
fn a_failure_is_reported_and_retried_later() {
    run(async {
        let (writer, fail, calls) = failing("disk failure");
        assert!(!writer.flush(&target(), vec![entry(1, 1)]).await);
        after(5).await;
        assert!(calls.get() == 1 && writer.unavailable(&target()));
        fail.set(false);
        assert!(writer.flush(&target(), vec![entry(2, 1)]).await);
        assert!(calls.get() == 2 && !writer.unavailable(&target()));
        writer.stop().await.unwrap();
    });
}

#[test]
fn rejected_runs_are_not_sent_again() {
    run(async {
        let (writer, _, calls) = failing("run_limit");
        assert!(!writer.flush(&target(), vec![entry(1, 1)]).await);
        for revision in 2..100 {
            assert!(writer.capture(&target(), &[entry(1, revision)]).unwrap().is_empty());
            writer.enqueue(&target(), vec![entry(1, revision)]);
        }
        assert!(!writer.flush(&target(), vec![]).await);
        assert_eq!(calls.get(), 1);
        writer.stop().await.unwrap();
    });
}

#[test]
fn stop_settles_waiters_and_hands_over_unsent_batches() {
    run(async {
        let gate: Deferred<()> = Deferred::new();
        let calls = Rc::new(Cell::new(0));
        let (blocked, counted) = (gate.clone(), calls.clone());
        let writer = RunWriter::new(move |_| {
            counted.set(counted.get() + 1);
            let blocked = blocked.promise();
            Box::pin(async move {
                blocked.await?;
                Err(JsError::new("gateway_stopped"))
            })
        });
        let flushing = writer.clone();
        let flushed = Promise::start(async move { Ok(flushing.flush(&target(), (1..=10).map(|seq| entry(seq, 1)).collect()).await) });
        until(|| calls.get() == 1).await;
        let stopping = writer.stop();
        assert!(!flushed.await.unwrap());
        assert!(writer.stop().same(&stopping));
        gate.resolve(());
        stopping.await.unwrap();
        assert!(calls.get() == 3 && !writer.is_busy());
    });
}

#[test]
fn captures_only_news_and_prefers_a_finished_run() {
    run(async {
        let gate = Deferred::new();
        let (writer, writes) = recording(Some(gate.clone()));
        let entries: Vec<_> = (1..=2000).map(|seq| entry(seq, 1)).collect();
        writer.enqueue(&target(), writer.capture(&target(), &entries).unwrap());
        assert!(writer.capture(&target(), &entries).unwrap().is_empty());
        until(|| writes.borrow().len() == 1).await;
        let next = writer.capture(&target(), &[entry(1, 2)]).unwrap();
        assert_eq!(next.len(), 1);
        writer.enqueue(&target(), next);
        let terminal = RunTarget { message_id: "terminal".into(), ..target() };
        let (ok, _) = tokio::join!(writer.flush(&terminal, vec![entry(1, 1)]), async { gate.resolve(()) });
        assert!(ok);
        assert_eq!(writes.borrow()[1].0, "terminal");
        // Invalid evidence is refused, not stored.
        assert!(writer.capture(&terminal, &[Rc::new(RunEntry { text: Some("x".repeat(40_000)), ..plain(9, 1) })]).is_err());
        writer.stop().await.unwrap();
    });
}
