//! The message stream of an ACP agent, read from its stdout.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use tb_js::{JsError, Res, Value, json, string::trim};
use tokio::sync::Notify;

use crate::bounded_jsonl_decoder::BoundedJsonlDecoder;
use crate::child::{Listener, Pipe};

pub type OnFailure = Box<dyn Fn(&JsError)>;

pub struct AcpReadableOptions {
    pub max_frame_bytes: usize,
    pub overflow_message: String,
    pub invalid_json_message: Box<dyn Fn(&str) -> String>,
    /// Called for every chunk, before it is read.
    pub on_activity: Box<dyn Fn()>,
    /// Called once when the reader meets the error, not when it happened.
    pub on_failure: Option<OnFailure>,
}

struct Inner {
    options: AcpReadableOptions,
    queue: RefCell<VecDeque<Value>>,
    /// No more input is taken: failed, ended or cancelled.
    settled: Cell<bool>,
    /// The reader waits for a record.
    awaiting: Cell<bool>,
    failure: RefCell<Option<JsError>>,
    reported: Cell<bool>,
    changed: Notify,
}

/// What `createAcpReadable(...).getReader()` offers. An error is delivered
/// only after the valid records before it.
#[derive(Clone)]
pub struct AcpReadable {
    inner: Rc<Inner>,
    listeners: Rc<[Listener]>,
}

pub fn create_acp_readable(stdout: &Pipe, options: AcpReadableOptions) -> AcpReadable {
    let decoder = RefCell::new(BoundedJsonlDecoder::new(options.max_frame_bytes, {
        let message = options.overflow_message.clone();
        move || JsError::new(message.clone())
    }));
    let decoder = Rc::new(decoder);
    let inner = Rc::new(Inner {
        options,
        queue: RefCell::default(),
        settled: Cell::new(false),
        awaiting: Cell::new(false),
        failure: RefCell::new(None),
        reported: Cell::new(false),
        changed: Notify::new(),
    });
    let on_data = stdout.on_data({
        let (inner, decoder) = (inner.clone(), decoder.clone());
        move |chunk| {
            if inner.settled.get() {
                return;
            }
            (inner.options.on_activity)();
            let (records, result) = decoder.borrow_mut().records(chunk);
            inner.consume(records, result);
        }
    });
    let on_error = stdout.on_error({
        let inner = inner.clone();
        move |error| inner.fail(error.clone())
    });
    let on_end = stdout.on_end({
        let inner = inner.clone();
        move || {
            if inner.settled.get() {
                return;
            }
            let (records, result) = match decoder.borrow_mut().end() {
                Ok(records) => (records, Ok(())),
                Err(error) => (Vec::new(), Err(error)),
            };
            inner.consume(records, result);
            inner.settled.set(true);
            inner.changed.notify_waiters();
        }
    });
    AcpReadable { inner, listeners: [on_data, on_error, on_end].into() }
}

impl Inner {
    fn consume(&self, records: Vec<String>, result: Res) {
        for line in records {
            let trimmed = trim(&line);
            if trimmed.is_empty() {
                continue;
            }
            let Ok(value) = json::parse(trimmed) else {
                self.fail(JsError::new((self.options.invalid_json_message)(trimmed)));
                return;
            };
            self.awaiting.set(false);
            self.queue.borrow_mut().push_back(value);
            self.changed.notify_waiters();
        }
        if let Err(error) = result {
            self.fail(error);
        }
    }

    fn fail(&self, error: JsError) {
        if self.settled.replace(true) {
            return;
        }
        *self.failure.borrow_mut() = Some(error.clone());
        if self.awaiting.get() {
            self.report(&error);
        }
        self.changed.notify_waiters();
    }

    fn report(&self, error: &JsError) {
        if !self.reported.replace(true)
            && let Some(on_failure) = &self.options.on_failure
        {
            on_failure(error);
        }
    }
}

impl AcpReadable {
    /// `reader.read()`: the next message, `None` at the end of the stream.
    pub async fn next(&self) -> Res<Option<Value>> {
        loop {
            let changed = self.inner.changed.notified();
            let value = self.inner.queue.borrow_mut().pop_front();
            if value.is_some() {
                return Ok(value);
            }
            let failure = self.inner.failure.borrow().clone();
            if let Some(error) = failure {
                self.inner.report(&error);
                return Err(error);
            }
            if self.inner.settled.get() {
                return Ok(None);
            }
            self.inner.awaiting.set(true);
            changed.await;
        }
    }

    /// `reader.cancel()`: forgets what was not read and takes no more input.
    pub fn cancel(&self) {
        self.inner.settled.set(true);
        self.inner.queue.borrow_mut().clear();
        *self.inner.failure.borrow_mut() = None;
        self.listeners.iter().for_each(Listener::off);
        self.inner.changed.notify_waiters();
    }
}
