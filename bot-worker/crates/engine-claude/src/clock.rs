//! `Date.now()`. Tests run on tokio's paused clock, and the adapter compares
//! wall time with timers, so there both must be the same clock.
#[cfg(not(test))]
pub use tb_js::time::now_ms;

#[cfg(test)]
thread_local!(static START: std::cell::Cell<Option<(tokio::time::Instant, i64)>> = const { std::cell::Cell::new(None) });

#[cfg(test)]
pub fn now_ms() -> i64 {
    let (instant, wall) = START.get().unwrap_or_else(|| {
        let start = (tokio::time::Instant::now(), tb_js::time::now_ms());
        START.set(Some(start));
        start
    });
    wall + instant.elapsed().as_millis() as i64
}

/// `vi.setSystemTime(ms)`
#[cfg(test)]
pub fn set_now(ms: i64) {
    START.set(Some((tokio::time::Instant::now(), ms)));
}
