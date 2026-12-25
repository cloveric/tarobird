//! Discussion turns: the answer may come from a background task's review.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use tb_engine_api::errors::{self, Incomplete};
use tb_engine_api::{AdapterUsage, EngineStreamEvent};
use tb_engine_kit::turn_cancellation::app_user_stop_reason;
use tb_js::json::ValueExt;
use tb_js::timer::{Timer, set_timeout};
use tb_js::{JsError, Promise, Res, Value};
use tb_locale::host_t;

use super::ClaudeStreamAdapter;
use super::types::*;
use crate::scoped_events::same_sinks;
use crate::text::*;

const MAX_DISCUSSION_WAIT_MS: u64 = 120_000;

/// What ends with the wait for a reviewed answer.
#[derive(Default)]
struct Wait {
    timer: RefCell<Option<Timer>>,
    abort_listener: RefCell<Option<tb_js::abort::ListenerGuard>>,
}

fn stop_open(worker: &Worker) -> bool {
    worker.stop_fence.borrow().as_ref().is_some_and(|fence| fence.open_turn.get())
}

impl ClaudeStreamAdapter {
    pub(super) fn attribute_discussion_receipts_to_request(&self, worker: &Worker, pending: &Turn, frame: &Value) {
        let commands = marker_list(frame.prop("user_message_uuids"), frame.prop("user_message_uuid"));
        let native_command = pending.native_command.borrow();
        let owns_request = commands.contains(&native_command.as_str());
        let mut candidates = pending.discussion_receipt_candidates.borrow_mut();
        if stop_open(worker) || frame.str_prop("status") == Some("compacting") || !commands.is_empty() && !owns_request {
            candidates.clear();
            pending.discussion_task_receipts.borrow_mut().clear();
            return;
        }
        candidates.retain(|_, candidate| candidate.command_uuid == *native_command);
        for candidate in candidates.values_mut().filter(|candidate| candidate.phase != ReceiptPhase::Waiting) {
            // A notification carried into a model request stays with this native
            // command through subsequent foreground tools. A fresh marked request
            // still fences the text that may be used to finish the answer.
            candidate.phase = if owns_request { ReceiptPhase::Requested } else { ReceiptPhase::Ready };
            candidate.stream_at_request = pending.partial_text.read();
        }
    }

    pub(super) fn record_foreground_discussion_receipt(&self, worker: &Worker, pending: &Turn, metadata: &TaskMetadata, task: Option<&TaskRef>) {
        if worker.task_notification_turn_active.get() || !owns_discussion_answer_task(pending, task) {
            return;
        }
        let Some(task) = task else { return };
        let (Some(task_id), Some(status)) = (filled(metadata.task_id.as_deref()), filled(metadata.status.as_deref())) else { return };
        if metadata.is_monitor_event == Some(true)
            || filled(metadata.tool_use_id.as_deref()).is_some_and(|id| task.borrow().meta.tool_use_id.as_deref() != Some(id))
            || !is_terminal_background_status(Some(status))
        {
            return;
        }
        pending.discussion_task_receipts.borrow_mut().insert(task_id.to_owned(), (pending.native_command.read(), status.to_owned()));
    }

    pub(super) fn track_discussion_system_notification(&self, worker: &Worker, metadata: &TaskMetadata, task: Option<&TaskRef>) {
        let Some(pending) = self.active_pending_turn(worker).filter(|turn| turn.prompt_written.get()) else { return };
        if !worker.native_turn_open.get() || worker.task_notification_turn_active.get() || stop_open(worker) || !owns_discussion_answer_task(&pending, task) {
            return;
        }
        let (Some(task), Some(task_id), Some(tool_use_id)) = (task, filled(metadata.task_id.as_deref()), filled(metadata.tool_use_id.as_deref())) else {
            return;
        };
        if task.borrow().meta.tool_use_id.as_deref() != Some(tool_use_id)
            || metadata.is_monitor_event == Some(true)
            || !is_terminal_background_status(metadata.status.as_deref())
            || worker.finished_background_task_ids.borrow().contains(task_id)
        {
            return;
        }
        // Claude can fold a terminal notification into the next request even
        // when it arrived during generation. Any already open foreground tools
        // must return first. The request and fresh reply prove consumption, so
        // a notification during the final stream alone cannot settle the task.
        let tool_use_ids: HashSet<String> = pending.outstanding_tool_use_ids.borrow().iter().filter(|id| *id != tool_use_id).cloned().collect();
        let candidate = DiscussionReceiptCandidate {
            task_id: task_id.to_owned(),
            command_uuid: pending.native_command.read(),
            source: ReceiptSource::Notification,
            phase: if tool_use_ids.is_empty() { ReceiptPhase::Ready } else { ReceiptPhase::Waiting },
            tool_use_ids: Rc::new(tool_use_ids),
            stream_at_request: None,
        };
        pending.discussion_receipt_candidates.borrow_mut().insert(format!("notification:{task_id}"), candidate);
    }

    pub(super) fn track_discussion_output_read(&self, worker: &Worker, pending: &Turn, call_id: &str, input: Option<&Value>) {
        let Some(file) = input.and_then(|input| filled(input.str_prop("file_path"))).filter(|_| !stop_open(worker)) else { return };
        // Prefer the engine's exact terminal output file when the model takes
        // a tool path to its answer.
        let task_id = {
            let tasks = worker.background_tasks.borrow();
            let mut matching = tasks.iter().filter(|(_, task)| {
                owns_discussion_answer_task(pending, Some(task)) && {
                    let task = task.borrow();
                    task.meta.output_file.as_deref() == Some(file) && is_terminal_background_status(task.meta.status.as_deref())
                }
            });
            let (Some((task_id, _)), None) = (matching.next(), matching.next()) else { return };
            task_id.clone()
        };
        pending.discussion_receipt_candidates.borrow_mut().entry(format!("read:{call_id}")).or_insert_with(|| DiscussionReceiptCandidate {
            task_id,
            command_uuid: pending.native_command.read(),
            source: ReceiptSource::Read,
            tool_use_ids: Rc::new(HashSet::from([call_id.to_owned()])),
            phase: ReceiptPhase::Waiting,
            stream_at_request: None,
        });
    }

    pub(super) fn record_requested_discussion_receipts(&self, worker: &Worker, pending: &Turn) {
        if pending.discussion_receipt_candidates.borrow().is_empty() || stop_open(worker) {
            return;
        }
        let partial = pending.partial_text.read();
        let native_command = pending.native_command.read();
        let mut answered = Vec::new();
        pending.discussion_receipt_candidates.borrow_mut().retain(|_, candidate| {
            // A full frame can repeat text from a stream that opened before the
            // request. Only a fresh reply from the named command counts.
            let kept = candidate.phase != ReceiptPhase::Requested
                || candidate.command_uuid != native_command
                || candidate.stream_at_request.is_some() && same_partial(candidate.stream_at_request.as_ref(), partial.as_ref());
            if !kept {
                answered.push(candidate.task_id.clone());
            }
            kept
        });
        for task_id in answered {
            if let Some(task) = worker.task(&task_id) {
                let metadata = task.borrow().meta.clone();
                self.record_foreground_discussion_receipt(worker, pending, &metadata, Some(&task));
            }
        }
    }

    pub(super) fn collect_foreground_discussion_receipts(&self, worker: &WorkerRef, pending: &Turn) {
        let receipts = pending.discussion_task_receipts.take();
        let native_command = pending.native_command.read();
        for (task_id, (command_uuid, status)) in receipts {
            if command_uuid != native_command {
                continue;
            }
            self.settle_collected_task(worker, &task_id, &status);
            let names_task = |task: &TaskRef| task.borrow().meta.task_id.as_ref() == Some(&task_id);
            if worker.notification().is_some_and(|pending| names_task(&pending)) {
                worker.pending_task_notification.take();
            }
            worker.queued_task_notifications.borrow_mut().retain(|queued| !names_task(&queued.entry));
        }
    }

    pub(super) fn discussion_answer_tasks(&self, worker: &Worker, pending: &Turn) -> Vec<String> {
        let tasks = worker.background_tasks.borrow();
        let owned = tasks.iter().filter(|(_, task)| {
            let task = task.borrow();
            task.discussion_answer_task && task.turn_id == Some(pending.turn_id) && same_sinks(task.on_engine_event.as_ref(), pending.on_engine_event.as_ref())
        });
        owned.map(|(id, _)| id.clone()).collect()
    }

    pub(super) fn wait_for_discussion_answer(
        &self,
        worker: &WorkerRef,
        pending: &TurnRef,
        task_ids: Vec<String>,
        usage: Promise<Option<AdapterUsage>>,
        dropped: usize,
    ) {
        let signal = pending.abort_signal.clone();
        let session_id = worker.session();
        let report_wait = {
            let (this, worker, turn) = (self.clone(), worker.clone(), pending.clone());
            move |status: &str| {
                if let Some(sink) = &turn.on_engine_event {
                    let event = EngineStreamEvent::BackgroundReviewWait { status: status.to_owned(), session_id: session_id.clone(), engine: None };
                    this.emit_engine_event(&worker, event, Some(sink));
                }
            }
        };
        let work = Rc::new(DiscussionWork { task_ids: RefCell::new(task_ids.iter().cloned().collect()), timed_out: Cell::new(false) });
        for id in &task_ids {
            if let Some(task) = worker.task(id) {
                task.borrow_mut().discussion_work = Some(work.clone());
            }
        }
        let wait = Rc::new(Wait::default());
        let finish: Rc<dyn Fn(Res<String>)> = {
            let (this, worker, pending) = (self.clone(), worker.clone(), pending.clone());
            let (work, wait, report_wait) = (work.clone(), Rc::downgrade(&wait), report_wait.clone());
            Rc::new(move |outcome| {
                if !worker.discussion_answer.borrow().as_ref().is_some_and(|answer| Rc::ptr_eq(&answer.work, &work)) {
                    return;
                }
                let answer = worker.discussion_answer.take();
                if let Some(wait) = wait.upgrade() {
                    wait.timer.take();
                    wait.abort_listener.take();
                }
                report_wait(if outcome.is_err() { "cancelled" } else { "finished" });
                match outcome {
                    Err(error) => {
                        let (pending, usage) = (pending.clone(), usage.clone());
                        tb_js::spawn(async move {
                            let usage = usage.await.ok().flatten();
                            pending.reject(errors::with_failed_turn_usage(error, usage.as_ref()));
                        });
                    }
                    Ok(text) => {
                        let text = append_claude_mcp_warnings(&text, &pending.engine_warnings.borrow());
                        this.publish_turn_success(&worker, &pending, &text, usage.clone(), dropped);
                    }
                }
                drop(answer);
            })
        };
        // Discussion can be paused/retried after this bound even when no native
        // review receipt arrives. This does not interrupt the shared Claude worker.
        let timeout_ms = self.turn_inactivity_timeout_ms.filter(|timeout| *timeout > 0).unwrap_or(MAX_DISCUSSION_WAIT_MS).min(MAX_DISCUSSION_WAIT_MS);
        let timer = {
            // The wait lives as long as its timer and listener, which `finish` clears.
            let (worker, work, finish, signal, locale) = (worker.clone(), work.clone(), finish.clone(), signal.clone(), pending.locale);
            set_timeout(timeout_ms, move || {
                let current = worker.discussion_answer.borrow().as_ref().is_some_and(|answer| Rc::ptr_eq(&answer.work, &work));
                if !current || tb_engine_api::is_aborted(signal.as_ref()) {
                    return;
                }
                work.timed_out.set(true);
                finish(Err(errors::incomplete(host_t(locale, "引擎没有在限定时间内完成对这个后台结果的复核。", &[]), Incomplete::INTERRUPTED)));
            })
        };
        *wait.timer.borrow_mut() = Some(timer);
        *worker.discussion_answer.borrow_mut() = Some(Rc::new(DiscussionAnswer { locale: pending.locale, work, finish: finish.clone(), _wait: wait.clone() }));
        let stopped = || JsError::new(app_user_stop_reason().message());
        if let Some(signal) = signal.as_ref().filter(|signal| !signal.is_aborted()) {
            let finish = finish.clone();
            *wait.abort_listener.borrow_mut() = Some(signal.on_abort(move |_| finish(Err(stopped()))));
        }
        report_wait("started");
        if tb_engine_api::is_aborted(signal.as_ref()) {
            finish(Err(stopped()));
        }
    }
}
