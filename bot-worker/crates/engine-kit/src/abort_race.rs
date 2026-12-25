use tb_js::{AbortSignal, Promise, Res};

/// Abort a wait even if the consumer ignores the request's signal. The work
/// itself goes on: it is a promise, not a borrowed future.
pub async fn race_abort<T: Clone + 'static>(work: impl FnOnce() -> Promise<T>, signal: &AbortSignal, aborted: impl FnOnce() -> T) -> Res<T> {
    if signal.is_aborted() {
        return Ok(aborted());
    }
    let work = work();
    tokio::select! {
        // Work that ends because of the same abort loses, as in the original.
        biased;
        _ = signal.cancelled() => Ok(aborted()),
        result = work => result,
    }
}
