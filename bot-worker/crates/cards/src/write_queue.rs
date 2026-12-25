//! `private static readonly writeQueues`: writes of one file in this process
//! run in the order of the calls, whichever store object they come from.
use std::cell::RefCell;
use std::collections::HashMap;

use tb_js::promise::Chain;
use tb_js::{Promise, Res};

/// A process has one or two of these files, so finished queues stay. The
/// original keeps a map for each kind of store; no two kinds share a file.
pub(crate) fn enqueue_write(file_path: &str, operation: impl Future<Output = Res> + 'static) -> Promise<()> {
    thread_local!(static QUEUES: RefCell<HashMap<String, Chain>> = RefCell::default());
    let queue = QUEUES.with_borrow_mut(|queues| queues.entry(file_path.to_owned()).or_default().clone());
    queue.push(operation)
}
