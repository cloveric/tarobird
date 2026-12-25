//! What one event of a long run costs. The user watches it live while the same
//! thread serves the other conversations of the Bot.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use tb_core::run_card::{FinishOptions, RunCard, create_run_card_controller};
use tb_engine_api::EngineStreamEvent;
use tb_js::json::json;

use crate::common::*;

/// Counts what the current thread allocates: unlike the time, that is the same
/// in every run.
struct Counting;

thread_local!(static ALLOCATED: Cell<(u64, u64)> = const { Cell::new((0, 0)) });

fn count(bytes: usize) {
    let _ = ALLOCATED.try_with(|allocated| {
        let (calls, total) = allocated.get();
        allocated.set((calls + 1, total + bytes as u64));
    });
}

// SAFETY: every call goes to the allocator of the system unchanged; the counter
// itself allocates nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(size);
        unsafe { System.realloc(pointer, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Per event: allocations, allocated bytes, and the microseconds of the median
/// event; and the updates of the whole window.
#[derive(Debug)]
struct Cost {
    calls: u64,
    bytes: u64,
    median: f64,
    updates: usize,
}

/// A long run that works through files, thinks and compacts.
fn step(number: usize) -> [EngineStreamEvent; 4] {
    let id = format!("call-{number}");
    [
        event(&json!({ "type": "thinking", "text": format!("Looking at part {number}. ") })),
        event(&json!({ "type": "tool_use", "toolName": "Read", "toolUseId": id, "toolInput": { "path": format!("/fixture/{number}.txt") } })),
        event(&json!({ "type": "tool_result", "toolUseId": id, "output": format!("the content of part {number}") })),
        event(&json!({ "type": "context_compaction", "id": format!("compact-{number}"), "status": "completed" })),
    ]
}

/// The events of `steps`, one every 5 ms.
async fn window(channel: &Rc<Fake>, card: &RunCard, steps: std::ops::Range<usize>) -> Cost {
    let events: Vec<_> = steps.flat_map(step).collect();
    let count = events.len() as u64;
    channel.calls.borrow_mut().clear();
    let mut times = Vec::with_capacity(events.len());
    let before = ALLOCATED.get();
    for event in events {
        let started = Instant::now();
        drop(card.apply(event));
        tokio::time::advance(std::time::Duration::from_millis(5)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        times.push(started.elapsed().as_secs_f64() * 1e6);
    }
    let after = ALLOCATED.get();
    times.sort_by(f64::total_cmp);
    Cost { calls: (after.0 - before.0) / count, bytes: (after.1 - before.1) / count, median: times[times.len() / 2], updates: channel.updates().len() }
}

#[test]
fn an_event_costs_the_same_after_ten_thousand_steps_as_at_the_start() {
    paused(async {
        let channel = Fake::new();
        let card = create_run_card_controller(input(channel.clone())).await.unwrap().expect("a card");
        settle().await;
        // Fills the 200 blocks a card shows, which is all that is ever rendered.
        window(&channel, &card, 0..250).await;
        let early = window(&channel, &card, 250..500).await;
        window(&channel, &card, 500..10_000).await;
        let late = window(&channel, &card, 10_000..10_250).await;
        // Shown by `cargo test -- --nocapture cost`.
        tb_js::warn!("per event after 250 steps: {early:?}; after 10,000 steps: {late:?}");
        // The whole card is built ten times a second at most, not per event.
        assert!(early.updates <= 51 && late.updates <= 51, "{early:?} {late:?}");
        assert!(late.calls <= early.calls * 11 / 10 + 5, "{early:?} {late:?}");
        assert!(late.bytes <= early.bytes * 5 / 4 + 2_048, "{early:?} {late:?}");
        assert!(late.median <= early.median * 3.0 + 100.0, "{early:?} {late:?}");

        card.finish("All parts are done.", FinishOptions::default()).await.unwrap();
        settle().await;
        assert_eq!(phase(&channel.last()), "done");
    });
}

#[test]
fn updates_share_the_entries_that_did_not_change() {
    paused(async {
        let channel = Fake::new();
        let card = create_run_card_controller(input(channel.clone())).await.unwrap().expect("a card");
        settle().await;
        window(&channel, &card, 0..500).await;
        let first = channel.last().run.unwrap().entries;
        window(&channel, &card, 500..505).await;
        advance(200).await;
        let next = channel.last().run.unwrap().entries;
        assert!(first.len() >= 1_000 && next.len() > first.len(), "{} {}", first.len(), next.len());
        // The last ones were still open.
        let known = first.len() - 4;
        assert!(first[..known].iter().zip(&next).all(|(before, after)| Rc::ptr_eq(before, after)));
    });
}
