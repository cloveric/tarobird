//! The tests of `tests/claude-*.test.ts` that concern this crate.
mod app_mcp;
mod history;
mod native_control;
mod recorded;
mod replay;
mod scoped_events;
mod side_answers;
mod stores;
mod stream_adapter;

use std::future::Future;

/// Runs a test on one thread with a paused clock, like `vi.useFakeTimers()`.
/// Timers that nothing else waits for fire at once.
pub fn run(work: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work);
}

/// The same with the real clock, for work that waits for files.
pub fn run_in_real_time(work: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, work);
}

/// Lets everything that is ready run, without moving the clock.
pub async fn settle() {
    for _ in 0..50 {
        tb_js::next_turn().await;
    }
}
