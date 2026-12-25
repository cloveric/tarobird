//! Requests between the worker and its own code inside an engine process,
//! over private inherited pipes, separate from logs and model-controlled stdio.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use bytes::Bytes;
use tb_js::abort::ListenerGuard;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Value, json, obj, z};

use crate::child::{Listener, Pipe, later};
use crate::text_decoder::Utf8Decoder;

const MAX_FRAME_BYTES: usize = 1024 * 1024;
const MAX_CALLS: usize = 128;

tb_js::schema! {
    fn frame_schema() = z::tagged("type", [
        z::strict([
            ("v", z::literal(1)), ("type", z::literal("request")), ("id", z::uuid()),
            ("method", z::string().max(64)), ("payload", z::unknown()),
        ]),
        z::strict([
            ("v", z::literal(1)), ("type", z::literal("response")), ("id", z::uuid()),
            ("result", z::unknown().optional()), ("error", z::literal(true).optional()),
        ]),
        z::strict([("v", z::literal(1)), ("type", z::literal("cancel")), ("id", z::uuid())]),
    ]);
}

/// `(method, payload, signal)`. `None` is `undefined`. A failure reaches the
/// other side only as "unavailable".
pub type PipeHandler = Rc<dyn Fn(String, Option<Value>, AbortSignal) -> Promise<Option<Value>>>;

struct Pending {
    done: Deferred<Option<Value>>,
    _abort: Option<ListenerGuard>,
    _timer: Option<Timer>,
}

struct Inner {
    input: Pipe,
    output: Pipe,
    handler: RefCell<Option<PipeHandler>>,
    on_close: RefCell<Option<Box<dyn FnOnce()>>>,
    /// In call order, which is the order they fail in when the pipe closes.
    pending: RefCell<Vec<(String, Pending)>>,
    active: RefCell<HashMap<String, Rc<AbortController>>>,
    decoder: RefCell<Utf8Decoder>,
    buffer: RefCell<String>,
    closed: Cell<bool>,
    receiver: RefCell<Option<Listener>>,
}

/// Closing either side rejects requests and revokes every in-flight call.
#[derive(Clone)]
pub struct NativeAppPipe(Rc<Inner>);

impl NativeAppPipe {
    /// `input` and `output` may be the same socket.
    pub fn new(input: Pipe, output: Pipe, handler: PipeHandler, on_close: Option<Box<dyn FnOnce()>>) -> Self {
        let inner = Rc::new(Inner {
            input: input.clone(),
            output: output.clone(),
            handler: RefCell::new(Some(handler)),
            on_close: RefCell::new(on_close),
            pending: RefCell::default(),
            active: RefCell::default(),
            decoder: RefCell::default(),
            buffer: RefCell::default(),
            closed: Cell::new(false),
            receiver: RefCell::new(None),
        });
        let close = || {
            let inner = inner.clone();
            move || inner.close()
        };
        let _ = input.on_end(close());
        for pipe in [&input, &output] {
            let (failed, gone) = (close(), close());
            let _ = pipe.on_error(move |_| failed());
            let _ = pipe.on_close(move |_| gone());
        }
        let receiver = input.on_data({
            let inner = inner.clone();
            move |chunk| inner.receive(chunk)
        });
        *inner.receiver.borrow_mut() = Some(receiver);
        Self(inner)
    }

    pub fn available(&self) -> bool {
        !self.0.closed.get()
    }

    /// Sends a request now; the promise settles with the answer. After
    /// `timeout_ms` or an abort the other side is told to stop.
    pub fn request(&self, method: &str, payload: Option<Value>, signal: Option<&AbortSignal>, timeout_ms: Option<u64>) -> Promise<Option<Value>> {
        let inner = &self.0;
        if inner.closed.get() || signal.is_some_and(AbortSignal::is_aborted) {
            return Promise::rejected(JsError::new("Native App pipe unavailable"));
        }
        if inner.pending.borrow().len() >= MAX_CALLS {
            return Promise::rejected(JsError::new("Too many pending native App requests"));
        }
        let id = tb_js::hash::uuid();
        let done = Deferred::new();
        let promise = done.promise();
        let cancel = || {
            let (inner, id) = (inner.clone(), id.clone());
            move || {
                let Some(request) = inner.take_pending(&id) else { return };
                request.done.reject(JsError::new("Native App request cancelled or timed out; delivery may have occurred. Check receipts before retrying."));
                inner.write(&obj! { "v": 1, "type": "cancel", "id": id });
            }
        };
        let abort = signal.map(|signal| {
            let cancel = cancel();
            signal.on_abort(move |_| cancel())
        });
        let timer = timeout_ms.map(|ms| set_timeout(ms, cancel()));
        inner.pending.borrow_mut().push((id.clone(), Pending { done, _abort: abort, _timer: timer }));
        if !inner.write(&obj! { "v": 1, "type": "request", "id": id, "method": method, "payload" ?: payload })
            && let Some(request) = inner.take_pending(&id)
        {
            request.done.reject(JsError::new("Native App request exceeds the pipe limit; this request was not dispatched"));
        }
        promise
    }

    pub fn close(&self) {
        self.0.close();
    }
}

impl Inner {
    fn take_pending(&self, id: &str) -> Option<Pending> {
        let mut pending = self.pending.borrow_mut();
        let index = pending.iter().position(|(known, _)| known == id)?;
        Some(pending.remove(index).1)
    }

    fn write(self: &Rc<Self>, frame: &Value) -> bool {
        if self.closed.get() {
            return false;
        }
        let mut line = json::stringify(frame);
        line.push('\n');
        if line.len() > MAX_FRAME_BYTES {
            return false;
        }
        let written = self.output.write(line);
        let inner = self.clone();
        tb_js::spawn(async move {
            if written.await.is_err() {
                inner.close();
            }
        });
        true
    }

    fn receive(self: &Rc<Self>, chunk: &Bytes) {
        let text = self.decoder.borrow_mut().write(chunk);
        self.buffer.borrow_mut().push_str(&text);
        loop {
            let line = {
                let mut buffer = self.buffer.borrow_mut();
                let Some(index) = buffer.find('\n') else { break };
                let rest = buffer.split_off(index + 1);
                let mut line = std::mem::replace(&mut *buffer, rest);
                line.pop();
                line
            };
            if line.len() > MAX_FRAME_BYTES {
                return self.close();
            }
            let Some(frame) = json::parse(&line).ok().and_then(|value| frame_schema().ok(&value)) else {
                return self.close();
            };
            self.handle(frame);
            if self.closed.get() {
                return;
            }
        }
        if self.buffer.borrow().len() > MAX_FRAME_BYTES {
            self.close();
        }
    }

    fn handle(self: &Rc<Self>, frame: Value) {
        let Value::Object(mut frame) = frame else { return self.close() };
        let text = |key: &str| match frame.get(key) {
            Some(Value::String(text)) => text.clone(),
            _ => String::new(),
        };
        let (kind, id, method) = (text("type"), text("id"), text("method"));
        match kind.as_str() {
            "response" => {
                let Some(pending) = self.take_pending(&id) else { return };
                if frame.contains_key("error") {
                    pending.done.reject(JsError::new("Native App result unavailable; delivery may have occurred. Check receipts before retrying."));
                } else {
                    pending.done.resolve(frame.shift_remove("result"));
                }
            }
            "cancel" => {
                let active = self.active.borrow().get(&id).cloned();
                if let Some(controller) = active {
                    controller.abort();
                }
            }
            _ => self.serve(id, method, frame.shift_remove("payload")),
        }
    }

    fn serve(self: &Rc<Self>, id: String, method: String, payload: Option<Value>) {
        if self.active.borrow().contains_key(&id) {
            return self.close();
        }
        if self.active.borrow().len() >= MAX_CALLS {
            self.write(&failure(&id));
            return;
        }
        let controller = AbortController::new();
        let signal = controller.signal();
        self.active.borrow_mut().insert(id.clone(), Rc::new(controller));
        let inner = self.clone();
        later(async move {
            let handler = inner.handler.borrow().clone();
            let result = match handler {
                Some(handler) if !signal.is_aborted() => handler(method, payload, signal.clone()).await,
                _ => Err(JsError::aborted()),
            };
            if !signal.is_aborted() {
                let sent = match result {
                    Ok(result) => inner.write(&obj! { "v": 1, "type": "response", "id": id, "result" ?: result }),
                    Err(_) => false,
                };
                if !sent {
                    inner.write(&failure(&id));
                }
            }
            inner.active.borrow_mut().remove(&id);
        });
    }

    fn close(&self) {
        if self.closed.replace(true) {
            return;
        }
        *self.buffer.borrow_mut() = String::new();
        if let Some(receiver) = self.receiver.borrow_mut().take() {
            receiver.off();
        }
        let pending = std::mem::take(&mut *self.pending.borrow_mut());
        for (_, request) in pending {
            request.done.reject(JsError::new("Native App pipe closed; delivery may have occurred. Check receipts before retrying."));
        }
        let active = std::mem::take(&mut *self.active.borrow_mut());
        for (_, controller) in active {
            controller.abort();
        }
        self.input.destroy();
        self.output.destroy();
        drop(self.handler.borrow_mut().take());
        let on_close = self.on_close.borrow_mut().take();
        if let Some(on_close) = on_close {
            on_close();
        }
    }
}

fn failure(id: &str) -> Value {
    obj! { "v": 1, "type": "response", "id": id, "error": true }
}
