//! Soft stops, and the fence that keeps the next prompt behind them.
use std::cell::{Cell, RefCell};

use indexmap::IndexSet;
use tb_engine_api::{SteeringApplication, errors};
use tb_engine_kit::task_input::task_event_input;
use tb_engine_kit::turn_cancellation::{APP_STOP_PROCESS_GRACE_MS, is_app_user_stop, is_teamwork_stop};
use tb_js::hash::uuid;
use tb_js::json::ValueExt;
use tb_js::timer::set_timeout;
use tb_js::{AbortSignal, Deferred, JsError, Map, Promise, Res, Value};

use super::ClaudeStreamAdapter;
use super::input::is_unsettled;
use super::types::*;
use crate::kill::{KillOptions, kill_process_tree};
use crate::native_control::{CLAUDE_INTERRUPT_RECEIPT, CLAUDE_MESSAGE_LIFECYCLE, CONTROL_ACK_TIMEOUT_MS, ClaudeCommandState};

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopOutcome {
    Stopped,
    TooLate,
    Unconfirmed,
}

impl ClaudeStreamAdapter {
    /// Soft App stop. Claude must confirm it: the host turn settles when the
    /// interrupted native turn's own terminal frames arrive (stopped, or too late
    /// when it had already finished), or as unconfirmed after the window. The
    /// worker, native session and background shells stay; nothing is killed to
    /// make a stop look complete. Claude 2.1.307's own interrupt still ends
    /// background subagents (`local_agent`), which then report their native
    /// `stopped` state to their original owner.
    pub(super) fn stop_turn_softly(&self, worker: &WorkerRef, pending: &TurnRef, signal: &AbortSignal) -> bool {
        let held = is_turn(worker.continuation_turn.borrow().as_ref(), pending);
        let queued_review_input = pending.native_admission.get() && !pending.native_started.get();
        let scoped = is_teamwork_stop(Some(signal));
        if !is_app_user_stop(Some(signal)) && !scoped && !queued_review_input
            || worker.retired.get()
            || worker.stop_fence.borrow().is_some()
            || !worker.is_pending(pending) && !held
            || !self.soft_stop_ready(worker)
        {
            return false;
        }
        if held {
            // The first native segment already answered; only the waiting addition is withdrawn.
            self.drop_held_continuation(worker, pending, "stopped", true);
            return true;
        }
        let control = &worker.control;
        let native_command = pending.native_command.read();
        // Interrupt only while this turn's own native turn runs; otherwise it
        // would stop whatever Claude runs at that moment (e.g. a background review).
        let live = control.command_state(&native_command) == Some(ClaudeCommandState::Started)
            || pending.native_admission.get() && pending.native_started.get() && worker.native_turn_open.get();
        if scoped && live {
            let source = task_event_input(pending.on_engine_event.as_ref()).filter(|source| !source.is_empty());
            let foreign = |source: &String| {
                control.list_tasks().iter().any(|task| {
                    (task.background || worker.background_tasks.borrow().contains_key(&task.task_id))
                        && task.kind == "agent"
                        && self.task_source_input(worker, task, 0).as_ref() != Some(source)
                })
            };
            if source.as_ref().is_none_or(foreign) {
                return false;
            }
        }
        let steers = pending.steers.read();
        let commands: Vec<String> = std::iter::once(&pending.command_uuid)
            .chain(&steers)
            .filter(|uuid| live && **uuid == native_command || control.command_state(uuid).is_some_and(|state| !state.is_terminal()))
            .cloned()
            .collect();
        worker.pending_turn.take();
        // Late frames of the stopped turn are never a model receipt.
        worker.native_awaiting_reply.borrow_mut().clear();
        // Approvals, host tool calls and timers of the stopped turn end now; its
        // promise settles with Claude's confirmation.
        self.clear_pending_turn_timeout(pending);
        self.mark_worker_activity(worker);
        for uuid in &steers {
            if !matches!(control.command_state(uuid), Some(ClaudeCommandState::Started | ClaudeCommandState::Completed)) {
                self.report_steer(worker, uuid, SteeringApplication::Dropped { reason: "stopped".to_owned() });
            }
        }
        if commands.is_empty() && !live {
            // Nothing of this turn ever reached Claude.
            self.settle_stopped_turn(worker, pending, StopOutcome::Stopped);
            return true;
        }
        self.install_stop_fence(worker, commands.clone(), live, Some(pending));
        for uuid in &commands {
            if control.command_state(uuid) != Some(ClaudeCommandState::Started) {
                self.withdraw_command(worker, uuid, "stopped");
            }
        }
        if live {
            self.interrupt_native(worker, std::iter::once(native_command).chain(pending.steers.read()).collect());
        }
        true
    }

    /// Both contracts the soft stop relies on, advertised by this process.
    pub(super) fn soft_stop_ready(&self, worker: &Worker) -> bool {
        worker.control.has(CLAUDE_INTERRUPT_RECEIPT) && worker.control.has(CLAUDE_MESSAGE_LIFECYCLE)
    }

    fn settle_stopped_turn(&self, worker: &Worker, pending: &TurnRef, outcome: StopOutcome) {
        let (status, error) = match outcome {
            StopOutcome::TooLate => ("done", errors::stop_too_late()),
            StopOutcome::Stopped => ("stopped", JsError::new("Task was stopped by user")),
            StopOutcome::Unconfirmed => ("error", errors::cancellation_unconfirmed(None, None)),
        };
        worker.scoped.finish_turn(pending.turn_id, status);
        if outcome != StopOutcome::TooLate {
            self.remember_interrupted_turn(worker, pending);
        }
        pending.reject(error);
    }

    pub(super) fn install_stop_fence(&self, worker: &WorkerRef, commands: Vec<String>, open_turn: bool, turn: Option<&TurnRef>) {
        if let Some(existing) = worker.fence() {
            for uuid in commands {
                if is_unsettled(worker, &uuid) {
                    existing.commands.borrow_mut().insert(uuid.clone());
                }
                existing.owned_commands.borrow_mut().insert(uuid);
            }
            existing.open_turn.set(existing.open_turn.get() || open_turn);
            return;
        }
        // A completed command may still own an open native turn. Keep its identity
        // for the result, but never wait for a second terminal lifecycle frame.
        let owned: IndexSet<String> = commands.into_iter().collect();
        let waiting = owned.iter().filter(|uuid| is_unsettled(worker, uuid)).cloned().collect();
        let fence = std::rc::Rc::new(StopFence {
            commands: RefCell::new(waiting),
            owned_commands: RefCell::new(owned),
            native_admission: turn.is_some_and(|turn| turn.native_admission.get()),
            open_turn: Cell::new(open_turn),
            command: turn.map(|turn| turn.native_command.read()),
            turn: RefCell::new(turn.cloned()),
            too_late: Cell::new(false),
            receipt_stopped: Cell::new(false),
            unconfirmed: Cell::new(false),
            recovery_token: RefCell::default(),
            done: Deferred::new(),
            timer: RefCell::default(),
        });
        let (this, target, waiting) = (self.clone(), worker.clone(), std::rc::Rc::downgrade(&fence));
        let timer = set_timeout(CLAUDE_STOP_CONFIRM_TIMEOUT_MS, move || {
            let Some(fence) = waiting.upgrade().filter(|fence| same_rc(target.stop_fence.borrow().as_ref(), Some(fence))) else { return };
            // Report it as unconfirmed; keep the turn isolated and every process alive.
            fence.unconfirmed.set(true);
            *fence.recovery_token.borrow_mut() = Some(uuid());
            let stopped = fence.turn.take();
            if let Some(stopped) = stopped {
                this.settle_stopped_turn(&target, &stopped, StopOutcome::Unconfirmed);
            }
        });
        *fence.timer.borrow_mut() = Some(timer);
        *worker.stop_fence.borrow_mut() = Some(fence);
        self.maybe_release_stop_fence(worker);
    }

    pub(super) fn maybe_release_stop_fence(&self, worker: &WorkerRef) {
        if worker.fence().is_some_and(|fence| fence.commands.borrow().is_empty() && !fence.open_turn.get()) {
            self.release_stop_fence(worker);
        }
    }

    pub(super) fn release_stop_fence(&self, worker: &WorkerRef) {
        let Some(fence) = worker.stop_fence.take() else { return };
        fence.timer.take();
        let stopped = fence.turn.take();
        if let Some(stopped) = stopped {
            let outcome = match () {
                () if worker.retired.get() => StopOutcome::Unconfirmed,
                () if fence.too_late.get() => StopOutcome::TooLate,
                () => StopOutcome::Stopped,
            };
            self.settle_stopped_turn(worker, &stopped, outcome);
        }
        if !worker.retired.get()
            && worker.pending_turn.borrow().is_none()
            && worker.continuation_turn.borrow().is_none()
            && !worker.task_notification_turn_active.get()
        {
            self.anchor_queued_task_notifications(worker, crate::clock::now_ms());
        }
        fence.done.resolve(());
    }

    /// The next prompt never passes an open fence and is never written before
    /// it opens. It waits — also past an unconfirmed stop, since it did not run
    /// and must not be consumed as a failure — until Claude settles the fence or
    /// an explicit recovery replaces the worker. Only its own abort ends the wait.
    /// The stopped turn itself still settles as unconfirmed.
    pub(super) async fn wait_for_stop_fence(&self, worker: &Worker, signal: Option<&AbortSignal>) -> Res {
        while let Some(fence) = worker.fence() {
            let done = fence.done.promise();
            match signal {
                Some(signal) => tokio::select! {
                    biased;
                    _ = signal.cancelled() => return Err(JsError::new("Task was stopped by user")),
                    _ = done => {}
                },
                None => drop(done.await),
            }
        }
        Ok(())
    }

    /// Stops only the native turn opened by (or taking in) these own commands.
    /// Claude spares any other turn, e.g. its own background review. A missing
    /// or failed receipt leaves the fence to report the stop as unconfirmed.
    pub(super) fn interrupt_native(&self, worker: &WorkerRef, commands: Vec<String>) {
        let fence = worker.fence();
        let named: Vec<&String> = commands.iter().take(8).collect();
        let fields = Map::from_iter([("for_user_message_uuids".to_owned(), Value::from(named.into_iter().cloned().collect::<Vec<_>>()))]);
        let receipt = worker.control.request("interrupt", fields, CLAUDE_INTERRUPT_ACK_TIMEOUT_MS);
        let (this, worker) = (self.clone(), worker.clone());
        tb_js::spawn(async move {
            let Ok(receipt) = receipt.await else { return };
            let Some(fence) = fence.filter(|fence| same_rc(worker.stop_fence.borrow().as_ref(), Some(fence))) else { return };
            match receipt.str_prop("turn") {
                Some("stopped") => {
                    fence.receipt_stopped.set(true);
                    fence.too_late.set(false);
                }
                Some("idle" | "spared") if fence.turn.borrow().is_some() && fence.command.as_ref().is_some_and(|command| commands.contains(command)) => {
                    fence.too_late.set(!fence.receipt_stopped.get());
                }
                _ => {}
            }
            // No cancel_queued: it would also drop uuid-less background task
            // notifications. Withdraw only this host's own commands that survived.
            for uuid in receipt.arr_prop("still_queued").into_iter().flatten().filter_map(Value::as_str) {
                let own = fence.commands.borrow().contains(uuid);
                if own {
                    this.withdraw_command(&worker, uuid, "stopped");
                }
            }
        });
    }

    /// `reason` is `stopped`, `turn_failed` or `not_started`.
    pub(super) fn withdraw_command(&self, worker: &WorkerRef, uuid: &str, reason: &'static str) {
        let native = worker.native_input_by_uuid.borrow().get(uuid).cloned();
        if let Some(native) = &native {
            native.withdrawn.set(native.withdrawn.get().or(Some(reason)));
            native.cancel_pending.set(native.cancel_pending.get() + 1);
        }
        let fields = Map::from_iter([("message_uuid".to_owned(), Value::from(uuid))]);
        let answer = worker.control.request("cancel_async_message", fields, CONTROL_ACK_TIMEOUT_MS);
        let (this, worker) = (self.clone(), worker.clone());
        tb_js::spawn(async move {
            let answer = answer.await;
            if let Some(native) = native {
                let cancelled = answer.is_ok_and(|answer| answer.bool_prop("cancelled") == Some(true));
                this.answer_native_withdraw(&worker, &native, cancelled);
            }
        });
    }

    pub(super) fn force_stop_worker(&self, worker: &WorkerRef) -> Option<Promise<()>> {
        if worker.retired.get() {
            return None;
        }
        let stopped = kill_process_tree(worker.child.pid(), KillOptions::grace(APP_STOP_PROCESS_GRACE_MS));
        self.fail_worker(worker, JsError::new("Task was stopped by user"));
        self.remove_worker(worker);
        Some(stopped)
    }
}
