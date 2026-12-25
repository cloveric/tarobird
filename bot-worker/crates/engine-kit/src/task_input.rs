//! Which user message a running task belongs to. This ownership evidence stays
//! in the worker; an App task snapshot is display-only.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::{Rc, Weak};

use tb_engine_api::{EngineStreamEvent, EngineTask, EventSink};
use tb_js::Promise;

type WeakSink = Weak<dyn Fn(EngineStreamEvent) -> Promise<()>>;

const MAX_TASKS: usize = 4096;

thread_local! {
    static INPUT_BY_SINK: RefCell<Vec<(WeakSink, String)>> = const { RefCell::new(Vec::new()) };
    static INPUT_BY_TASK: RefCell<VecDeque<(u64, String)>> = const { RefCell::new(VecDeque::new()) };
}

/// Marks `sink` (and every clone of it) as belonging to `message_id`.
pub fn bind_task_event_sink(sink: EventSink, message_id: Option<&str>) -> EventSink {
    if let Some(message_id) = message_id.filter(|id| !id.is_empty()) {
        INPUT_BY_SINK.with_borrow_mut(|inputs| {
            inputs.retain(|(known, _)| known.strong_count() > 0 && !std::ptr::addr_eq(known.as_ptr(), Rc::as_ptr(&sink)));
            inputs.push((Rc::downgrade(&sink), message_id.to_owned()));
        });
    }
    sink
}

pub fn task_event_input(sink: Option<&EventSink>) -> Option<String> {
    let sink = Rc::as_ptr(sink?);
    INPUT_BY_SINK.with_borrow(|inputs| {
        inputs.iter().find(|(known, _)| known.strong_count() > 0 && std::ptr::addr_eq(known.as_ptr(), sink)).map(|(_, input)| input.clone())
    })
}

/// The original binds the task object itself. `EngineTask` has no identity, so
/// the binding holds for tasks equal to this one: a changed copy has none, as
/// in the original.
fn fingerprint(task: &EngineTask) -> u64 {
    let mut hasher = DefaultHasher::new();
    tb_js::json::stringify(task).hash(&mut hasher);
    hasher.finish()
}

pub fn bind_engine_task(task: EngineTask, message_id: Option<&str>) -> EngineTask {
    let key = fingerprint(&task);
    INPUT_BY_TASK.with_borrow_mut(|inputs| {
        inputs.retain(|(known, _)| *known != key);
        if let Some(message_id) = message_id.filter(|id| !id.is_empty()) {
            if inputs.len() >= MAX_TASKS {
                inputs.pop_front();
            }
            inputs.push_back((key, message_id.to_owned()));
        }
    });
    task
}

pub fn engine_task_input(task: &EngineTask) -> Option<String> {
    let key = fingerprint(task);
    INPUT_BY_TASK.with_borrow(|inputs| inputs.iter().find(|(known, _)| *known == key).map(|(_, input)| input.clone()))
}
