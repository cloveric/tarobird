//! `Date.now()`, which follows tokio's paused clock in a test that asks for it.

#[cfg(not(test))]
pub use tb_js::time::now_ms;

#[cfg(test)]
pub use virtual_time::{now_ms, start};

#[cfg(test)]
mod virtual_time {
    use std::cell::Cell;
    use tokio::time::Instant;

    thread_local! {
        static START: Cell<Option<(Instant, i64)>> = const { Cell::new(None) };
    }

    /// From now on it is `now` plus the time tokio's clock has moved.
    pub fn start(now: i64) {
        START.set(Some((Instant::now(), now)));
    }

    pub fn now_ms() -> i64 {
        match START.get() {
            Some((start, now)) => now + start.elapsed().as_millis() as i64,
            None => tb_js::time::now_ms(),
        }
    }
}
