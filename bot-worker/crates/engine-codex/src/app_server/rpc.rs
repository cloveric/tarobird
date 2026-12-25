//! JSON-RPC over the child's stdin: our requests and our answers to its own.
use std::cell::RefCell;

use tb_js::abort::ListenerGuard;
use tb_js::json::{ValueExt, stringify};
use tb_js::timer::{Timer, set_timeout};
use tb_js::{AbortSignal, Deferred, JsError, Promise, Res, Value, json, time};

use super::diagnostics::ProtocolDiagnostic;
use super::process::rounded;
use super::{CodexAppServerAdapter, errors, next_turn};

#[derive(Clone, Default)]
pub(super) struct RequestOptions {
    /// `idleBlocking: false`: the child counts as idle while this waits.
    pub non_blocking: bool,
    pub timeout_ms: Option<u64>,
    pub timeout_message: Option<String>,
    pub destroy_on_timeout: bool,
    pub signal: Option<AbortSignal>,
}

impl RequestOptions {
    pub fn within(timeout_ms: u64) -> Self {
        Self { timeout_ms: Some(timeout_ms), ..Self::default() }
    }

    /// A timeout that names the operation and its limit in seconds.
    pub fn named(method: &str, timeout_ms: u64) -> Self {
        Self::within(timeout_ms).message(format!("Codex app-server {method} timed out after {} seconds", rounded(timeout_ms, 1000)))
    }

    pub fn message(mut self, message: String) -> Self {
        self.timeout_message = Some(message);
        self
    }

    pub fn non_blocking(mut self) -> Self {
        self.non_blocking = true;
        self
    }

    pub fn destroy_on_timeout(mut self) -> Self {
        self.destroy_on_timeout = true;
        self
    }

    pub fn signal(mut self, signal: Option<AbortSignal>) -> Self {
        self.signal = signal;
        self
    }
}

pub(super) struct PendingRequest {
    pub method: String,
    pub thread_id: Option<String>,
    pub created_at: i64,
    pub child_generation: u64,
    pub idle_blocking: bool,
    answer: Deferred<Value>,
    timeout: RefCell<Option<Timer>>,
    abort: RefCell<Option<ListenerGuard>>,
}

impl PendingRequest {
    fn release(&self) {
        let (timeout, abort) = (self.timeout.borrow_mut().take(), self.abort.borrow_mut().take());
        drop((timeout, abort));
    }

    pub fn resolve(&self, result: Value) {
        self.release();
        self.answer.resolve(result);
    }
}

/// `new Error("Request aborted")` stands in when the signal has no reason.
fn abort_reason(signal: &AbortSignal) -> JsError {
    signal.reason().unwrap_or_else(|| JsError::new("Request aborted"))
}

impl CodexAppServerAdapter {
    /// Writes the request before it returns.
    pub(super) fn request(&self, method: &str, params: Value, options: RequestOptions) -> Promise<Value> {
        let child = self.child.borrow().clone();
        let Some(child) = child else {
            return Promise::rejected(JsError::new("codex app-server is not running"));
        };
        let id = self.next_request_id.get();
        self.next_request_id.set(id + 1);
        let generation = self.child_generation.get();
        let thread_id = params.str_prop("threadId").map(str::to_owned);
        let created_at = time::now_ms();
        *self.last_request.borrow_mut() = Some(ProtocolDiagnostic {
            at: created_at,
            id: Some(id),
            method: method.to_owned(),
            thread_id: thread_id.clone(),
            child_generation: generation,
            status: None,
        });
        let answer = Deferred::new();
        let promise = answer.promise();
        let pending = std::rc::Rc::new(PendingRequest {
            method: method.to_owned(),
            thread_id,
            created_at,
            child_generation: generation,
            idle_blocking: !options.non_blocking,
            answer,
            timeout: RefCell::default(),
            abort: RefCell::default(),
        });
        self.pending_requests.borrow_mut().insert(id, pending.clone());
        if let Some(signal) = &options.signal {
            if signal.is_aborted() {
                self.reject_request(id, abort_reason(signal));
                return promise;
            }
            let (this, reason) = (self.clone(), signal.clone());
            let guard = signal.on_abort(move |_| this.reject_request(id, abort_reason(&reason)));
            *pending.abort.borrow_mut() = Some(guard);
        }
        if let Some(timeout_ms) = options.timeout_ms.filter(|ms| *ms > 0) {
            let (this, method) = (self.clone(), method.to_owned());
            let timer = set_timeout(timeout_ms, move || {
                let message = options.timeout_message.unwrap_or_else(|| format!("codex app-server {method} timed out after {timeout_ms}ms"));
                this.reject_request(id, this.create_request_timeout_error(&method, &message, generation));
                if options.destroy_on_timeout {
                    tb_js::spawn(async move {
                        next_turn().await;
                        // Carry the timeout as the destroy reason: turns swept up by this
                        // respawn otherwise surface a bare "Adapter destroyed" instead of
                        // the request timeout that actually caused it.
                        drop(this.shut_down(Some(generation), Some(&message)));
                    });
                }
            });
            *pending.timeout.borrow_mut() = Some(timer);
        }
        if let Err(error) = self.may_write(Some(method)) {
            self.reject_request(id, error);
            return promise;
        }
        let line = stringify(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })) + "\n";
        let written = child.stdin().write(line);
        if !matches!(written.peek(), Some(Ok(()))) {
            let this = self.clone();
            tb_js::spawn(async move {
                next_turn().await;
                if let Err(error) = written.await {
                    this.reject_request(id, error);
                }
            });
        }
        promise
    }

    fn may_write(&self, method: Option<&str>) -> Res {
        self.write_guard.as_ref().map_or(Ok(()), |guard| guard(method))
    }

    /// Fails a request that still waits.
    pub(super) fn reject_request(&self, id: u64, error: JsError) {
        let pending = self.pending_requests.borrow_mut().remove(&id);
        let Some(pending) = pending else { return };
        pending.release();
        self.notify_idle_waiters_if_idle();
        pending.answer.reject(error);
    }

    fn create_request_timeout_error(&self, method: &str, message: &str, child_generation: u64) -> JsError {
        let message = self.with_diagnostics(&self.with_app_server_state(message, None), None).message().to_owned();
        if matches!(method, "thread/start" | "thread/resume") {
            return errors::thread_read_timeout(message, child_generation);
        }
        errors::request_timeout(message, child_generation)
    }

    pub(super) fn respond_to_server_request(&self, id: &Value, result: Value) {
        self.write_json_rpc(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    pub(super) fn reject_server_request(&self, id: &Value, message: &str) {
        self.write_json_rpc(&json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": message } }));
    }

    /// The existing turn timeout/error path will surface a closed child.
    fn write_json_rpc(&self, payload: &Value) {
        let child = self.child.borrow().clone();
        if let Some(child) = child.filter(|_| self.may_write(None).is_ok()) {
            drop(child.stdin().write(stringify(payload) + "\n"));
        }
    }
}
