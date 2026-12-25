//! Side questions through OMP's native `/btw`, next to a running turn.
use std::cell::{Cell, RefCell};

use async_trait::async_trait;
use tb_engine_api::{AdapterResponse, EngineStreamEvent, OpenSideInput, SideMessage, SideSession, TextEvent};
use tb_js::json::ValueExt;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Res, Value};

use super::types::{BtwWaiter, Worker};
use super::wire::filled;
use super::*;

const SIDE_QUESTION_ABORTED: &str = "Side question aborted";
/// Early deltas and finished records of questions nobody asked for here.
const BTW_BUFFER_LIMIT: usize = 32;

#[derive(Clone, Default)]
pub struct OmpAsideOptions {
    pub record_id: Option<String>,
    pub on_delta: Option<Rc<dyn Fn(&str)>>,
    pub signal: Option<AbortSignal>,
    pub workspace_override: Option<String>,
}

/// The newest question of an `OmpBtwRecord`: its last follow-up or itself.
fn latest_question(record: &Value) -> &Value {
    record.arr_prop("followUps").and_then(|follow_ups| follow_ups.last()).unwrap_or(record)
}

/// The record with the streamed text as its answer, when it carries none.
fn with_streamed_answer(mut record: Value, streamed: &str) -> Value {
    if !streamed.is_empty() && filled(latest_question(&record), "answer").is_none() {
        let has_follow_ups = record.arr_prop("followUps").is_some_and(|follow_ups| !follow_ups.is_empty());
        let latest = if has_follow_ups { record["followUps"].as_array_mut().and_then(|follow_ups| follow_ups.last_mut()) } else { Some(&mut record) };
        if let Some(Value::Object(latest)) = latest {
            latest.insert("answer".to_owned(), Value::from(streamed));
        }
    }
    record
}

/// `Side question <status>`, or the reason OMP gives.
fn question_error(question: &Value, message: &str) -> JsError {
    JsError::new(filled(question, "error").unwrap_or(message))
}

struct AsideInFlight(Worker);

impl AsideInFlight {
    fn begin(worker: &Worker) -> Self {
        worker.pending_btw_operations.set(worker.pending_btw_operations.get() + 1);
        Self(worker.clone())
    }
}

impl Drop for AsideInFlight {
    fn drop(&mut self) {
        self.0.pending_btw_operations.set(self.0.pending_btw_operations.get() - 1);
    }
}

impl OmpRpcAdapter {
    /// Queue 3: Ask an ephemeral side question (`aside` via OMP's native `/btw` command).
    /// Returns the `OmpBtwRecord`.
    pub async fn ask_aside(&self, session_id: &str, question: &str, options: OmpAsideOptions) -> Res<Value> {
        let signal = options.signal.clone();
        throw_if_aborted_with(signal.as_ref(), SIDE_QUESTION_ABORTED)?;
        let (adapter, session_id, workspace, stop) = (self.clone(), session_id.to_owned(), options.workspace_override.clone(), signal.clone());
        let worker = Promise::start(async move { adapter.ensure_worker_for_existing_session(&session_id, workspace.as_deref(), stop.as_ref()).await });
        let worker = worker.await?;
        throw_if_aborted_with(signal.as_ref(), SIDE_QUESTION_ABORTED)?;
        let worker = worker.ok_or_else(|| JsError::new("no_main_session"))?;

        let question = question.to_owned();
        let asked = AsideInFlight::begin(&worker);
        let result = Promise::start(async move {
            let _asked = asked;
            track_aside(&worker, &question, options).await
        });
        let Some(signal) = signal else { return result.await };
        // The caller can stop waiting before OMP has issued the record ID. The
        // native operation still owns a busy slot and is cancelled by ID once known.
        tokio::select! {
            biased;
            answer = result => answer,
            _ = signal.cancelled() => Err(abort_error(SIDE_QUESTION_ABORTED)),
        }
    }

    pub(super) async fn open_aside(self, input: OpenSideInput) -> Res<Rc<dyn SideSession>> {
        let session_key = input.source_session_id;
        if self.ensure_worker_for_existing_session(&session_key, input.workspace_override.as_deref(), input.abort_signal.as_ref()).await?.is_none() {
            return Err(JsError::new("no_main_session"));
        }
        Ok(Rc::new(OmpSideSession(Rc::new(SideState {
            adapter: self,
            session_key,
            workspace_override: input.workspace_override,
            native_id: format!("omp_btw_{}", uuid()),
            record_id: RefCell::default(),
            pending_sends: Cell::new(0),
            disposed: AbortController::new(),
        }))))
    }

    /// `frame` is an `OmpBtwDeltaFrame`.
    pub(super) fn handle_btw_delta(&self, worker: &Worker, frame: &Value) {
        let Some((record_id, delta)) = frame.str_prop("recordId").zip(frame.str_prop("delta")) else { return };
        let waiter = worker.active_btw.borrow().get(record_id).map(|waiter| waiter.on_delta.clone());
        if let Some(on_delta) = waiter {
            return on_delta(delta);
        }
        let mut buffered = worker.buffered_btw_deltas.borrow_mut();
        if !buffered.contains_key(record_id) && buffered.len() > BTW_BUFFER_LIMIT {
            buffered.shift_remove_index(0);
        }
        buffered.entry(record_id.to_owned()).or_default().push(delta.to_owned());
    }

    /// `frame` is an `OmpBtwRecordFrame`.
    pub(super) fn handle_btw_record(&self, worker: &Worker, frame: &Value) {
        let Some(record) = frame.prop("record").filter(|record| record.is_object()) else { return };
        let id = record.str_prop("id").unwrap_or_default();
        let latest = latest_question(record);
        let status = latest.str_prop("status").unwrap_or_default();
        if status != "running" {
            let mut completed = worker.completed_btw.borrow_mut();
            completed.insert(id.to_owned(), record.clone());
            if completed.len() > BTW_BUFFER_LIMIT {
                completed.shift_remove_index(0);
            }
        }
        if !matches!(status, "complete" | "cancelled" | "error" | "interrupted") {
            return;
        }
        let waiter = worker.active_btw.borrow_mut().shift_remove(id);
        let Some(waiter) = waiter else { return };
        worker.completed_btw.borrow_mut().shift_remove(id);
        worker.buffered_btw_deltas.borrow_mut().shift_remove(id);
        waiter.done.settle(match status {
            "complete" => Ok(record.clone()),
            _ => Err(question_error(latest, &format!("Side question {status}"))),
        });
    }
}

async fn track_aside(worker: &Worker, question: &str, options: OmpAsideOptions) -> Res<Value> {
    let OmpAsideOptions { record_id, on_delta, signal, .. } = options;
    let answer = worker.client.btw(question, record_id.as_deref()).await?;
    let record = answer.prop("record").filter(|record| record.is_object());
    let record = record.ok_or_else(|| JsError::type_error("Cannot read properties of undefined (reading 'id')"))?;
    let id = record.str_prop("id").unwrap_or_default().to_owned();
    worker.touch();

    let streamed = Rc::new(RefCell::new(String::new()));
    let (written, stop) = (streamed.clone(), signal.clone());
    let receive: Rc<dyn Fn(&str)> = Rc::new(move |delta| {
        if !is_aborted(stop.as_ref())
            && let Some(on_delta) = &on_delta
        {
            on_delta(delta);
        }
        written.borrow_mut().push_str(delta);
    });
    // Flush any early btw_delta chunks that arrived while `btw` response was in flight.
    let early = worker.buffered_btw_deltas.borrow_mut().shift_remove(&id);
    early.into_iter().flatten().for_each(|delta| receive(&delta));

    let settled = worker.completed_btw.borrow().get(&id).cloned().unwrap_or_else(|| record.clone());
    let latest = latest_question(&settled);
    let failure = match latest.str_prop("status").unwrap_or_default() {
        "complete" => None,
        "cancelled" => Some(JsError::new("Side question cancelled")),
        "error" => Some(question_error(latest, "Side question failed")),
        "interrupted" => Some(question_error(latest, "Side question interrupted")),
        _ => return wait_for_answer(worker, id, signal, receive, &streamed).await,
    };
    worker.completed_btw.borrow_mut().shift_remove(&id);
    match failure {
        Some(error) => Err(error),
        None => Ok(with_streamed_answer(settled, &streamed.borrow())),
    }
}

async fn wait_for_answer(worker: &Worker, id: String, signal: Option<AbortSignal>, on_delta: Rc<dyn Fn(&str)>, streamed: &RefCell<String>) -> Res<Value> {
    let done = Deferred::new();
    worker.active_btw.borrow_mut().insert(id.clone(), BtwWaiter { done: done.clone(), on_delta });
    let client = worker.client.clone();
    let cancel = move || {
        let cancelled = client.btw_cancel(Some(&id));
        tb_js::promise::spawn_quiet(cancelled);
    };
    let _listener = match signal {
        Some(signal) if signal.is_aborted() => {
            cancel();
            None
        }
        Some(signal) => Some(signal.on_abort(move |_| cancel())),
        None => None,
    };
    let record = done.promise().await?;
    Ok(with_streamed_answer(record, &streamed.borrow()))
}

struct SideState {
    adapter: OmpRpcAdapter,
    session_key: String,
    workspace_override: Option<String>,
    native_id: String,
    record_id: RefCell<Option<String>>,
    pending_sends: Cell<u32>,
    disposed: AbortController,
}

struct OmpSideSession(Rc<SideState>);

struct PendingSend(Rc<SideState>);

impl Drop for PendingSend {
    fn drop(&mut self) {
        self.0.pending_sends.set(self.0.pending_sends.get() - 1);
    }
}

impl SideState {
    async fn ask(self: Rc<Self>, message: SideMessage) -> Res<AdapterResponse> {
        self.pending_sends.set(self.pending_sends.get() + 1);
        let _sending = PendingSend(self.clone());
        let emit = message.on_engine_event;
        let options = OmpAsideOptions {
            record_id: self.record_id.borrow().clone(),
            workspace_override: self.workspace_override.clone(),
            signal: Some(AbortSignal::any([message.abort_signal, self.disposed.signal()])),
            on_delta: Some(Rc::new(move |delta| {
                drop(emit(EngineStreamEvent::AssistantText(TextEvent { text: delta.to_owned(), delta: true, session_id: None })));
            })),
        };
        let record = self.adapter.ask_aside(&self.session_key, &message.text, options).await?;
        *self.record_id.borrow_mut() = record.str_prop("id").map(str::to_owned);
        let text = latest_question(&record).str_prop("answer").unwrap_or_default().to_owned();
        Ok(AdapterResponse { text, ..AdapterResponse::default() })
    }
}

#[async_trait(?Send)]
impl SideSession for OmpSideSession {
    fn native_id(&self) -> &str {
        &self.0.native_id
    }

    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        Promise::start(self.0.clone().ask(input)).await
    }

    async fn dispose(&self) -> Res {
        let state = &self.0;
        if state.disposed.signal().is_aborted() {
            return Ok(());
        }
        state.disposed.abort();
        let record_id = state.record_id.borrow().clone().filter(|id| !id.is_empty() && state.pending_sends.get() == 0);
        let worker = state.adapter.worker(&state.session_key).filter(|worker| worker.client.alive());
        if let Some((id, worker)) = record_id.zip(worker) {
            let _ = worker.client.btw_cancel(Some(&id)).await;
        }
        Ok(())
    }
}
