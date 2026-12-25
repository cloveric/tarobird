//! `tests/run-update-cadence.test.ts`: when a run card is updated. The cases
//! for Feishu's cadence and its element streaming have no counterpart here,
//! nor do the ones for a timer that fires early and for a corrected wall clock:
//! deadlines are kept on the clock the timers use.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use tb_core::run_card::{FinishOptions, RunCard, RunPhase, create_run_card_controller};
use tb_js::json::json;
use tb_js::{AbortController, JsError};
use tokio::time::Instant;

use crate::common::{Call, Card, Fake, advance, body, card_text, event, input, paused, phase, says, settle, sleep};

/// How one update ends: after a wait, and whether it fails.
type Outcome = (u64, bool);

/// Counts an update when it has reached the App.
struct Fixture {
    card: RunCard,
    fake: Rc<Fake>,
    frames: Rc<RefCell<Vec<Card>>>,
    starts: Rc<RefCell<Vec<u64>>>,
    peak: Rc<Cell<usize>>,
    next: Rc<RefCell<VecDeque<Outcome>>>,
    usual: Rc<Cell<Outcome>>,
    abort: AbortController,
}

impl Fixture {
    async fn new(delay: u64) -> Self {
        let (frames, starts, peak) = (Rc::<RefCell<Vec<Card>>>::default(), Rc::<RefCell<Vec<u64>>>::default(), Rc::new(Cell::new(0)));
        let (next, usual, in_flight) = (Rc::<RefCell<VecDeque<Outcome>>>::default(), Rc::new(Cell::new((delay, false))), Rc::new(Cell::new(0)));
        let (begin, abort) = (Instant::now(), AbortController::new());
        let fake = {
            let (frames, starts, peak, next, usual) = (frames.clone(), starts.clone(), peak.clone(), next.clone(), usual.clone());
            Fake::answering(move |_, call| {
                let Call::Update { card, .. } = call else { return Box::pin(async { Ok(()) }) };
                starts.borrow_mut().push(begin.elapsed().as_millis() as u64);
                in_flight.set(in_flight.get() + 1);
                peak.set(peak.get().max(in_flight.get()));
                let (wait, fails) = next.borrow_mut().pop_front().unwrap_or(usual.get());
                let (card, frames, in_flight) = (card.clone(), frames.clone(), in_flight.clone());
                Box::pin(async move {
                    if wait > 0 {
                        sleep(wait).await;
                    }
                    in_flight.set(in_flight.get() - 1);
                    if fails {
                        return Err(JsError::new("unavailable"));
                    }
                    frames.borrow_mut().push(card);
                    Ok(())
                })
            })
        };
        let mut input = input(fake.clone());
        input.abort_signal = Some(abort.signal());
        let card = create_run_card_controller(input).await.unwrap().unwrap();
        settle().await;
        Self { card, fake, frames, starts, peak, next, usual, abort }
    }
    async fn says(&self, text: &str) {
        self.card.apply(says(text)).await.unwrap();
    }
    async fn reads(&self) {
        self.card.apply(event(&json!({ "type": "tool_use", "toolName": "Read", "toolUseId": "read", "toolInput": { "path": "/report.txt" } }))).await.unwrap();
    }
    async fn finish(&self, text: &str) {
        self.card.finish(text, FinishOptions::default()).await.unwrap();
    }
    fn fail_next(&self, wait: u64) {
        self.next.borrow_mut().push_back((wait, true));
    }
    fn count(&self) -> usize {
        self.frames.borrow().len()
    }
    /// Updates that were tried.
    fn tried(&self) -> usize {
        self.starts.borrow().len()
    }
    fn last(&self) -> Card {
        self.frames.borrow().last().expect("a frame").clone()
    }
    /// Whether the last card or its run says so.
    fn shows(&self, text: &str) -> bool {
        card_text(&self.last(), 0, 0).contains(text)
    }
}

#[test]
fn an_idle_burst_is_shown_promptly_and_its_chunks_together() {
    for kind in ["assistant_text", "thinking"] {
        paused(async move {
            let f = Fixture::new(0).await;
            let chunk = |text: &str| f.card.apply(event(&json!({ "type": kind, "text": text, "delta": true })));
            chunk("first").await.unwrap();
            advance(250).await;
            for index in 0..5 {
                chunk(&format!("chunk{index}")).await.unwrap();
            }
            advance(15).await;
            assert_eq!(f.count(), 1);
            advance(1).await;
            assert_eq!(f.count(), 2);
            assert!(card_text(&f.last(), 0, 0).contains("chunk4"));
            chunk("tail").await.unwrap();
            advance(99).await;
            assert_eq!(f.count(), 2);
            advance(1).await;
            assert_eq!(f.count(), 3);
            f.finish("done").await;
        });
    }
}

#[test]
fn the_rate_holds_when_a_waiting_update_starts_after_its_timer() {
    paused(async {
        let f = Fixture::new(0).await;
        f.next.borrow_mut().push_back((180, false));
        f.says("first").await;
        advance(0).await;
        f.says(" queued").await;
        advance(170).await;
        f.says(" caught up").await;
        advance(15).await;
        assert_eq!(f.count(), 2);
        f.says(" latest").await;
        advance(95).await;
        assert_eq!(f.count(), 3);
        assert!(f.shows("latest"));
        assert_eq!(*f.starts.borrow(), [0, 180, 280]);
        f.finish("done").await;
    });
}

#[test]
fn a_stream_is_shown_ten_times_a_second() {
    paused(async {
        let f = Fixture::new(0).await;
        f.says("first").await;
        advance(0).await;
        assert_eq!(f.count(), 1);
        for index in 0..30 {
            f.says(&format!("delta{index}")).await;
        }
        advance(99).await;
        assert_eq!(f.count(), 1);
        advance(1).await;
        assert_eq!(f.count(), 2);
        assert!(f.shows("delta29"));
        f.finish("final answer").await;
        advance(1000).await;
        assert_eq!(f.count(), 3);
        assert!(f.shows("final answer"));
    });
}

#[test]
fn a_slow_receiver_gets_the_last_frame_without_the_obsolete_ones() {
    paused(async {
        let f = Fixture::new(1000).await;
        f.says("start").await;
        advance(0).await;
        for index in 0..9 {
            f.says(&format!("delta{index}")).await;
            advance(100).await;
        }
        let card = f.card.clone();
        let finished = tokio::task::spawn_local(async move { card.finish("terminal answer", FinishOptions::default()).await });
        advance(1100).await;
        finished.await.unwrap().unwrap();
        assert_eq!((f.peak.get(), f.count()), (1, 2));
        assert!(f.shows("terminal answer"));
        f.says("late event").await;
        advance(2000).await;
        assert_eq!(f.count(), 2);
    });
}

#[test]
fn the_latest_delta_follows_a_slow_update_without_a_new_event() {
    paused(async {
        let f = Fixture::new(600).await;
        f.says("start").await;
        advance(0).await;
        f.says("latest delta").await;
        advance(1200).await;
        assert_eq!(f.count(), 2);
        assert!(f.shows("latest delta"));
        f.finish("done").await;
        assert_eq!(f.peak.get(), 1);
    });
}

#[test]
fn a_failed_last_delta_is_sent_again_without_a_new_event() {
    paused(async {
        let f = Fixture::new(0).await;
        f.says("start").await;
        advance(0).await;
        f.fail_next(0);
        f.says(" tail").await;
        advance(100).await;
        assert_eq!(f.count(), 1);
        advance(250).await;
        assert_eq!(f.count(), 2);
        assert!(f.shows("tail"));
        f.finish("start tail").await;
    });
}

#[test]
fn retries_end_and_a_later_event_brings_the_whole_card() {
    paused(async {
        let f = Fixture::new(0).await;
        f.usual.set((0, true));
        f.reads().await;
        advance(10_000).await;
        assert_eq!(f.tried(), 4, "the first attempt and three automatic retries");
        f.usual.set((0, false));
        f.says("Recovered").await;
        advance(100).await;
        assert!(f.shows("/report.txt") && f.shows("Recovered"));
        f.finish("Recovered").await;
    });
}

#[test]
fn frequent_events_do_not_bypass_the_backoff() {
    paused(async {
        let f = Fixture::new(0).await;
        f.usual.set((0, true));
        for index in 0..20 {
            f.says(&format!("{index} ")).await;
            advance(50).await;
        }
        assert_eq!(*f.starts.borrow(), [0, 250, 750]);
        f.usual.set((0, false));
        f.finish("terminal").await;
        let tried = f.tried();
        advance(10_000).await;
        assert_eq!(f.tried(), tried);
    });
}

#[test]
fn a_full_final_card_follows_a_failure_during_the_delivery() {
    paused(async {
        let f = Fixture::new(0).await;
        f.reads().await;
        f.card.apply(event(&json!({ "type": "tool_result", "toolUseId": "read", "output": "Full process evidence" }))).await.unwrap();
        advance(0).await;
        f.fail_next(0);
        let answer = "The complete answer. ".repeat(1000) + "FINAL_TAIL";
        let has_process = |card: &Card| body(card).contains("collapsible_panel");
        f.card.begin_delivery(&answer).await.unwrap();
        assert_eq!(phase(&f.last()), "delivering");
        assert!(f.shows(&answer) && !has_process(&f.last()));
        f.finish(&answer).await;
        assert_eq!(phase(&f.last()), "done");
        assert!(has_process(&f.last()));
    });
}

#[test]
fn the_compact_card_keeps_the_whole_answer() {
    paused(async {
        let (f, answer) = (Fixture::new(0).await, "完整答案".repeat(5000) + "FINAL_TAIL");
        f.fail_next(0);
        assert!(f.card.finish(&answer, FinishOptions::default()).await.unwrap().shown);
        assert!(f.shows(&answer));
    });
}

#[test]
fn every_end_cancels_the_retry_timer() {
    for end in ["finish", "interrupt", "idle", "fail"] {
        paused(async move {
            let f = Fixture::new(0).await;
            f.fail_next(0);
            f.says("start").await;
            advance(0).await;
            match end {
                "finish" => f.finish("done").await,
                "interrupt" => f.card.interrupt(None).await.unwrap(),
                "idle" => f.card.idle_timeout(5.0).await.unwrap(),
                _ => assert!(f.card.fail("failed").await.unwrap()),
            }
            assert_eq!(f.count(), 1, "{end}");
            advance(10_000).await;
            assert_eq!(f.count(), 1, "{end}");
        });
    }
}

#[test]
fn an_update_that_fails_after_the_end_is_not_sent_again() {
    paused(async {
        let f = Fixture::new(0).await;
        f.fail_next(300);
        f.says("start").await;
        advance(0).await;
        f.finish("done").await;
        advance(10_000).await;
        assert_eq!((f.tried(), f.count()), (2, 1));
        assert!(f.shows("done"));
    });
}

#[test]
fn a_stop_is_shown_while_a_retry_is_due_and_ends_only_when_confirmed() {
    paused(async {
        let f = Fixture::new(0).await;
        f.fail_next(0);
        f.reads().await;
        advance(0).await;
        f.abort.abort();
        advance(250).await;
        assert_eq!(phase(&f.last()), "stopping");
        f.card.interrupt(None).await.unwrap();
        assert_eq!(phase(&f.last()), "stopped");
        let count = f.count();
        advance(10_000).await;
        assert_eq!(f.count(), count);
    });
}

#[test]
fn an_unchanged_card_is_not_sent_again() {
    paused(async {
        let f = Fixture::new(150).await;
        f.says("first").await;
        advance(0).await;
        f.says(" second").await;
        advance(125).await;
        f.says(" latest").await;
        advance(500).await;
        assert_eq!(f.count(), 2);
        assert!(f.shows("latest"));
        f.finish("done").await;
    });
}

#[test]
fn long_answers_keep_the_cadence_and_an_urgent_phase_its_first_deadline() {
    for text in ["x".repeat(64 * 1024), "完整正文".repeat(16_000)] {
        paused(async move {
            let f = Fixture::new(0).await;
            f.says(&text).await;
            advance(0).await;
            f.says("末尾增量").await;
            advance(99).await;
            assert_eq!(f.count(), 1);
            advance(1).await;
            assert_eq!(f.count(), 2);
            assert!(f.shows("末尾增量"));
            f.says("更多").await;
            advance(50).await;
            f.card.set_phase(RunPhase::WaitingAnswer);
            advance(25).await;
            // Repeated urgency cannot postpone the first deadline.
            f.card.set_phase(RunPhase::WaitingAnswer);
            advance(24).await;
            assert_eq!(f.count(), 2);
            advance(1).await;
            assert_eq!(f.count(), 3);
            assert_eq!(phase(&f.last()), "waiting_answer");
            let answer = text + "末尾增量更多";
            f.finish(&answer).await;
            assert!(f.shows(&answer));
            let count = f.count();
            advance(1000).await;
            assert_eq!(f.count(), count);
            assert_eq!(f.fake.sent_cards().len(), 1);
        });
    }
}
