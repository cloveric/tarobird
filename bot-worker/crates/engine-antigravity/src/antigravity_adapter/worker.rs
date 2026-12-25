//! The process kept for a conversation: one turn at a time over
//! `--input-format stream-json`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::errors::{ANTIGRAVITY_COMMAND_INTERRUPTED, antigravity_command_interrupted, incomplete, incomplete_details, with_failed_turn_usage};
use tb_engine_api::{EngineStreamEvent, UserMessageInput};
use tb_engine_kit::child::{ChildProcess, Exit};
use tb_engine_kit::engine_children::EngineChildren;
use tb_engine_kit::engine_timeouts::timeout_minutes;
use tb_engine_kit::process_tree::KillOptions;
use tb_engine_kit::turn_cancellation::app_stop_kill_options;
use tb_js::abort::ListenerGuard;
use tb_js::json::{ValueExt, stringify, to_text};
use tb_js::{Deferred, JsError, Promise, Res, Value, bail, fs, json, path, spawn, timer};
use tb_state::logical_session::is_logical_session_id;

use super::stream::{Diagnostic, Lines, TurnStream, missing_conversation_id, read_conversation_id, read_events, read_rest, record, unsupported_event};
use super::{
    ANTIGRAVITY_RESULT_CLOSE_GRACE_MS, Adapter, Launch, RunResponse, STOPPED_BY_USER, is_recoverable_startup_auth_error, is_unsupported_log_file_flag_error,
    remove_log_dir,
};
use crate::antigravity_acp_adapter::engine_children;
use crate::fields::{Field, TimerSlot, Watchdog};
use crate::start_failure::start_failure_or;

/// Whether this CLI repeats each prompt before it works on it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum UserEcho {
    Unknown,
    Present,
    Absent,
}

pub struct PendingTurn {
    expected_input: String,
    require_user_echo: bool,
    user_echo_seen: Cell<bool>,
    stream: TurnStream,
    timeout_disabled: bool,
    abort_cleanup: RefCell<Option<ListenerGuard>>,
    total_timeout: TimerSlot,
    inactivity_timeout: Field<Option<Rc<Watchdog>>>,
    result_grace_timeout: TimerSlot,
    result: Deferred<RunResponse>,
}

pub struct Worker {
    pub child: ChildProcess,
    children: EngineChildren,
    pub current_session_id: Field<Option<String>>,
    workspace_path: Option<String>,
    settings_key: String,
    stdout: RefCell<Lines>,
    stderr: RefCell<Diagnostic>,
    init_seen: Cell<bool>,
    user_echo: Cell<UserEcho>,
    pub turn: Field<Option<Rc<PendingTurn>>>,
    last_activity_at: Cell<i64>,
    pub quota_credential_at_spawn: String,
    log_dir: Option<String>,
    pub removed: Cell<bool>,
}

impl Worker {
    fn is_turn(&self, turn: &Rc<PendingTurn>) -> bool {
        self.turn.get().is_some_and(|current| Rc::ptr_eq(&current, turn))
    }
}

impl Adapter {
    pub async fn run_persistent_message(
        self: &Rc<Self>,
        session_id: &str,
        prompt: String,
        launch: &Launch,
        settings_key: String,
        input: UserMessageInput,
    ) -> Res<RunResponse> {
        let mut retried_startup_auth = false;
        loop {
            let worker = self.get_or_create_worker(session_id, launch, &settings_key).await?;
            let error = match self.run_persistent_turn(&worker, prompt.clone(), launch, &input).await {
                Ok(response) => {
                    if let Some(session_id) = response.session_id.as_deref().filter(|_| !worker.removed.get()) {
                        self.rekey_worker(&worker, session_id);
                    }
                    return Ok(response);
                }
                Err(error) => error,
            };
            // agy can occasionally fail its first silent OAuth refresh and emit an
            // auth result before init. No model or tool work has started at that
            // point, so rebuilding the worker and replaying once is side-effect safe.
            if !retried_startup_auth && is_recoverable_startup_auth_error(&error) {
                retried_startup_auth = true;
            } else if !self.omit_log_file.get() && is_unsupported_log_file_flag_error(&error) {
                self.omit_log_file.set(true);
            } else {
                return Err(error);
            }
        }
    }

    async fn get_or_create_worker(self: &Rc<Self>, requested_session_id: &str, launch: &Launch, settings_key: &str) -> Res<Rc<Worker>> {
        if self.destroyed.get() {
            bail!("Adapter destroyed");
        }
        if self.native_goal_sessions.borrow().contains(requested_session_id) {
            bail!("Antigravity session already has a native /goal in flight");
        }
        let mut session_id = requested_session_id.to_owned();
        if let Some(existing) = self.live_worker(&session_id) {
            if existing.settings_key == settings_key && existing.workspace_path == launch.workspace {
                return Ok(existing);
            }
            if existing.turn.is_some() {
                bail!("Cannot reconfigure Antigravity session while a turn is in flight");
            }
            session_id = existing.current_session_id.get().unwrap_or(session_id);
            self.stop_worker(&existing, None);
        }
        let pending = self.pending_workers.borrow().get(&session_id).cloned();
        if let Some(pending) = pending {
            return pending.await;
        }
        let creation = {
            let (adapter, session_id, launch, settings_key) = (self.clone(), session_id.clone(), launch.clone(), settings_key.to_owned());
            Promise::start(async move { adapter.create_worker(session_id, launch, settings_key).await })
        };
        self.pending_workers.borrow_mut().insert(session_id.clone(), creation.clone());
        let created = creation.clone().await;
        let mut pending = self.pending_workers.borrow_mut();
        if pending.get(&session_id).is_some_and(|current| current.same(&creation)) {
            pending.shift_remove(&session_id);
        }
        created
    }

    async fn create_worker(self: &Rc<Self>, session_id: String, launch: Launch, settings_key: String) -> Res<Rc<Worker>> {
        if self.destroyed.get() {
            bail!("Adapter destroyed");
        }
        let log_dir = if self.omit_log_file.get() { None } else { Some(fs::mkdtemp(path::join(&[&path::tmp(), "cctb-agy-worker-"])).await?) };
        let log_file = log_dir.as_ref().map(|dir| path::join(&[dir, "worker.log"]));
        let conversation = Some(session_id.as_str()).filter(|session_id| !is_logical_session_id(session_id));
        let args = self.launch_args("stream-json", &launch, log_file, conversation);
        let drop_log_dir = || {
            if let Some(dir) = log_dir.clone() {
                spawn(async move {
                    let _ = tb_js::fs::rm_all(&dir).await;
                });
            }
        };
        let quota_credential_at_spawn = self.quota_cache.capture("spawn").credential_revision;
        let child = match self.spawn(&args, launch.workspace.clone()) {
            Ok(child) => child,
            Err(error) => {
                drop_log_dir();
                return Err(error);
            }
        };
        if [0, 1, 2].iter().any(|index| child.stdio(*index).is_none()) {
            self.kill(&child, None);
            drop_log_dir();
            bail!("Antigravity subprocess did not expose stdio pipes");
        }
        let worker = Rc::new(Worker {
            child: child.clone(),
            children: engine_children(&child, &self.kill_process_tree),
            current_session_id: Field::new(conversation.map(str::to_owned)),
            workspace_path: launch.workspace,
            settings_key,
            stdout: RefCell::default(),
            stderr: RefCell::default(),
            init_seen: Cell::new(false),
            user_echo: Cell::new(UserEcho::Unknown),
            turn: Field::default(),
            last_activity_at: Cell::new(self.now()),
            quota_credential_at_spawn,
            log_dir,
            removed: Cell::new(false),
        });
        self.workers.borrow_mut().insert(session_id, worker.clone());

        let (adapter, reader) = (self.clone(), worker.clone());
        child.stdout().on_data(move |chunk| {
            if reader.removed.get() {
                return;
            }
            if !reader.turn.is_some() {
                reader.last_activity_at.set(adapter.now());
            }
            let text = reader.stdout.borrow_mut().decode(chunk);
            if let Err(error) = read_events(&reader.stdout, &text, |event| adapter.process_worker_event(&reader, event)) {
                adapter.fail_and_stop_worker(&reader, error, None);
            }
        });
        let (adapter, reader) = (self.clone(), worker.clone());
        child.stderr().on_data(move |chunk| {
            if reader.removed.get() {
                return;
            }
            if !reader.turn.is_some() {
                reader.last_activity_at.set(adapter.now());
            }
            reader.stderr.borrow_mut().push(chunk);
        });
        let fail = || {
            let (adapter, worker) = (self.clone(), worker.clone());
            move |error: &JsError| adapter.fail_and_stop_worker(&worker, error.clone(), None)
        };
        let (fail_input, children) = (fail(), worker.children.clone());
        child.stdin().on_error(move |error| {
            // The write that failed may be the first sign that agy is gone.
            children.end(true);
            fail_input(error);
        });
        child.on_error(fail());
        let (adapter, closed) = (self.clone(), worker.clone());
        child.on_close(move |exit| adapter.handle_worker_close(&closed, exit));

        if self.destroyed.get() {
            self.stop_worker(&worker, Some(JsError::new("Adapter destroyed")));
            bail!("Adapter destroyed");
        }
        Ok(worker)
    }

    async fn run_persistent_turn(self: &Rc<Self>, worker: &Rc<Worker>, prompt: String, launch: &Launch, input: &UserMessageInput) -> Res<RunResponse> {
        if self.destroyed.get() {
            bail!("Adapter destroyed");
        }
        if worker.removed.get() {
            return Err(start_failure_or(&worker.child, JsError::new("Antigravity worker is no longer available")).await);
        }
        if worker.turn.is_some() {
            bail!("Antigravity session already has an in-flight turn");
        }
        let payload = stringify(&json!({ "event": "user", "message": { "content": prompt } })) + "\n";
        let turn = Rc::new(PendingTurn {
            expected_input: prompt,
            require_user_echo: worker.user_echo.get() == UserEcho::Present,
            user_echo_seen: Cell::new(false),
            stream: TurnStream::new(input.on_progress.clone(), input.on_engine_event.clone(), worker.children.clone(), launch.model.clone()),
            timeout_disabled: input.disable_runtime_timeout,
            abort_cleanup: RefCell::default(),
            total_timeout: TimerSlot::default(),
            inactivity_timeout: Field::default(),
            result_grace_timeout: TimerSlot::default(),
            result: Deferred::new(),
        });
        let result = turn.result.promise();
        worker.turn.set(Some(turn.clone()));
        worker.stderr.borrow_mut().clear();
        self.arm_turn_timeouts(worker, &turn);
        if let Some(signal) = &input.abort_signal {
            let (adapter, stopped, source) = (self.clone(), worker.clone(), signal.clone());
            let on_abort = move || adapter.fail_and_stop_worker(&stopped, JsError::new(STOPPED_BY_USER), app_stop_kill_options(Some(&source)));
            if signal.is_aborted() {
                on_abort();
                return result.await;
            }
            turn.abort_cleanup.replace(Some(signal.on_abort(move |_| on_abort())));
        }
        self.mark_worker_activity(worker);
        let written = worker.child.stdin().write(payload);
        let (adapter, writer) = (self.clone(), worker.clone());
        spawn(async move {
            if let Err(error) = written.await {
                let error = start_failure_or(&writer.child, error).await;
                adapter.fail_and_stop_worker(&writer, error, None);
            }
        });
        result.await
    }

    fn process_worker_event(self: &Rc<Self>, worker: &Rc<Worker>, parsed: &Value) -> Res {
        let event = parsed.str_prop("event").unwrap_or_default();
        if event == "init" {
            if worker.init_seen.get() {
                bail!("Antigravity emitted more than one init event");
            }
            self.set_worker_session_id(worker, parsed.prop("conversation_id"), "init")?;
            worker.init_seen.set(true);
            return Ok(());
        }
        let Some(turn) = worker.turn.get() else { bail!("Antigravity emitted a turn event without an active turn") };
        if !worker.init_seen.get() {
            bail!("Antigravity emitted {} before init", to_text(parsed.prop("event")));
        }
        let awaits_echo = turn.require_user_echo && !turn.user_echo_seen.get();
        // A result is authoritative for the active turn. Keep the turn reserved
        // for a short grace window and discard any tail deltas so a future agy
        // protocol change cannot leak text, tools, or usage into the next turn.
        //
        // A warm worker can flush a prior turn's delayed tail after the next prompt
        // is written. Stream-json preserves order, so the matching user echo marks
        // the boundary after which step updates belong to this pending turn.
        if event == "step_update" && (turn.stream.result_seen() || awaits_echo) {
            return Ok(());
        }
        match event {
            "user" => {
                if turn.user_echo_seen.get() {
                    bail!("Antigravity emitted more than one user echo event");
                }
                if parsed.prop("message").and_then(|message| message.str_prop("content")) != Some(&turn.expected_input) {
                    bail!("Antigravity emitted a user echo that does not match the active turn");
                }
                worker.user_echo.set(UserEcho::Present);
                turn.user_echo_seen.set(true);
            }
            "step_update" => {
                let Some(step) = record(parsed.prop("step_update")) else { return Ok(()) };
                if let Some(conversation_id) = step.prop("conversation_id") {
                    self.set_worker_session_id(worker, Some(conversation_id), "step_update")?;
                }
                if turn.stream.step(step, worker.current_session_id.get().as_deref()) {
                    self.mark_worker_activity(worker);
                }
            }
            "result" => {
                if awaits_echo {
                    bail!("Antigravity emitted a result before the active turn's user echo");
                }
                if turn.stream.result_seen() {
                    bail!("Antigravity emitted more than one result event");
                }
                if worker.user_echo.get() == UserEcho::Unknown {
                    worker.user_echo.set(if turn.user_echo_seen.get() { UserEcho::Present } else { UserEcho::Absent });
                }
                let Some(result) = record(parsed.prop("result")) else { bail!("Antigravity emitted an invalid result event") };
                self.set_worker_session_id(worker, result.prop("conversation_id"), "result")?;
                turn.stream.result(result, worker.current_session_id.get().as_deref())?;
                self.schedule_persistent_result_grace(worker, &turn);
            }
            _ => return Err(unsupported_event("structured event", parsed)),
        }
        Ok(())
    }

    fn set_worker_session_id(&self, worker: &Rc<Worker>, candidate: Option<&Value>, event_name: &str) -> Res {
        let next = read_conversation_id(candidate).ok_or_else(|| missing_conversation_id(event_name))?;
        if worker.current_session_id.is(&next) {
            // The usual case, once per event: only a new name can need the checks.
            let owned = self.workers.borrow().get(&next).is_some_and(|owner| Rc::ptr_eq(owner, worker));
            if owned {
                return Ok(());
            }
        }
        let changed = !worker.current_session_id.is(&next);
        if changed && worker.current_session_id.get().is_some_and(|current| !current.is_empty()) {
            bail!("Antigravity conversation_id changed during turn");
        }
        if self.live_worker(&next).is_some_and(|owner| !Rc::ptr_eq(&owner, worker)) {
            bail!("Antigravity conversation {next} is already owned by another live worker");
        }
        worker.current_session_id.set(Some(next.clone()));
        self.workers.borrow_mut().insert(next.clone(), worker.clone());
        if let Some(turn) = worker.turn.get().filter(|_| changed) {
            turn.stream.emit(EngineStreamEvent::Session { session_id: Some(next) });
        }
        Ok(())
    }

    fn resolve_persistent_turn(&self, worker: &Worker, turn: &Rc<PendingTurn>) {
        if !worker.is_turn(turn) {
            return;
        }
        self.clear_pending_turn(worker, turn);
        let (text, usage) = (turn.stream.result_text(), turn.stream.usage());
        if text.is_empty() {
            let error = JsError::new("Antigravity completed without returning a response");
            turn.result.reject(with_failed_turn_usage(error, usage.as_ref()));
            return;
        }
        turn.result.resolve(RunResponse { text, session_id: worker.current_session_id.get(), usage });
    }

    fn schedule_persistent_result_grace(self: &Rc<Self>, worker: &Rc<Worker>, turn: &Rc<PendingTurn>) {
        turn.total_timeout.clear();
        turn.inactivity_timeout.set(None);
        let (adapter, worker, ended) = (self.clone(), worker.clone(), turn.clone());
        turn.result_grace_timeout.set(timer::set_timeout(ANTIGRAVITY_RESULT_CLOSE_GRACE_MS, move || adapter.resolve_persistent_turn(&worker, &ended)));
    }

    fn reject_persistent_turn(&self, worker: &Worker, error: JsError) {
        let Some(turn) = worker.turn.get() else { return };
        self.clear_pending_turn(worker, &turn);
        turn.result.reject(with_failed_turn_usage(error, turn.stream.usage().as_ref()));
    }

    fn clear_pending_turn(&self, worker: &Worker, turn: &Rc<PendingTurn>) {
        if worker.is_turn(turn) {
            worker.turn.set(None);
        }
        turn.total_timeout.clear();
        turn.inactivity_timeout.set(None);
        turn.result_grace_timeout.clear();
        drop(turn.abort_cleanup.take());
        worker.last_activity_at.set(self.now());
    }

    fn arm_turn_timeouts(self: &Rc<Self>, worker: &Rc<Worker>, turn: &Rc<PendingTurn>) {
        if turn.timeout_disabled {
            return;
        }
        if let Some(limit) = self.options.turn_timeout_ms.filter(|ms| *ms > 0) {
            let (adapter, worker, late) = (self.clone(), worker.clone(), turn.clone());
            turn.total_timeout.set(timer::set_timeout(limit, move || {
                if worker.is_turn(&late) {
                    let error = JsError::new(format!("Antigravity process turn timed out after {} minutes", timeout_minutes(limit)));
                    adapter.fail_and_stop_worker(&worker, error, None);
                }
            }));
        }
        // Antigravity emits no protocol heartbeat while a foreground tool is running.
        // Keep the normal inactivity ceiling anyway: otherwise one wedged tool holds
        // the conversation and blocks safe releases until the six-hour hard cap.
        if let Some(limit) = self.inactivity_timeout_ms.filter(|ms| *ms > 0) {
            let (adapter, worker, silent) = (self.clone(), worker.clone(), Rc::downgrade(turn));
            turn.inactivity_timeout.set(Some(Watchdog::start(limit, move || {
                let Some(turn) = silent.upgrade().filter(|turn| worker.is_turn(turn)) else { return };
                let message = format!("Antigravity process turn became inactive after {} minutes", timeout_minutes(limit));
                let error = if turn.stream.has_active_commands() { antigravity_command_interrupted(message) } else { JsError::new(message) };
                adapter.fail_and_stop_worker(&worker, error, None);
            })));
        }
    }

    fn mark_worker_activity(&self, worker: &Worker) {
        worker.last_activity_at.set(self.now());
        if let Some(watchdog) = worker.turn.get().and_then(|turn| turn.inactivity_timeout.get()) {
            watchdog.restart();
        }
    }

    fn handle_worker_close(self: &Rc<Self>, worker: &Rc<Worker>, exit: Exit) {
        // Only a death nobody asked for: a removed worker was ended with its whole tree.
        worker.children.end(!worker.removed.get() && exit.code != Some(0));
        if worker.removed.get() {
            return;
        }
        if let Err(error) = read_rest(&worker.stdout, |event| self.process_worker_event(worker, event)) {
            self.reject_persistent_turn(worker, error);
        }
        worker.stderr.borrow_mut().end();
        if let Some(turn) = worker.turn.get() {
            if turn.stream.result_seen() {
                self.resolve_persistent_turn(worker, &turn);
            } else {
                let error = if exit.code == Some(0) && exit.signal.is_none() {
                    "Antigravity exited successfully without a result event".to_owned()
                } else {
                    worker.stderr.borrow().describe_exit(exit)
                };
                self.reject_persistent_turn(worker, turn.stream.exit_failure(error));
            }
        }
        self.remove_worker(worker);
    }

    pub fn fail_and_stop_worker(&self, worker: &Rc<Worker>, error: JsError, kill_options: Option<KillOptions>) {
        if worker.removed.get() {
            return;
        }
        let error = match worker.turn.get() {
            Some(turn) => turn.stream.failure(error),
            None => error,
        };
        let stderr = worker.stderr.borrow().text().to_owned();
        let told = stderr.is_empty() || error.message().contains(&stderr) || error.is(ANTIGRAVITY_COMMAND_INTERRUPTED);
        let diagnosed = if told {
            error
        } else {
            let message = format!("{}\n\nAntigravity stderr:\n{stderr}", error.message());
            match incomplete_details(&error) {
                Some(details) => incomplete(message, details),
                None => JsError::new(message),
            }
        };
        self.reject_persistent_turn(worker, diagnosed);
        self.end_worker(worker, kill_options);
    }

    pub fn stop_worker(&self, worker: &Rc<Worker>, error: Option<JsError>) {
        if worker.removed.get() {
            return;
        }
        if let Some(error) = error {
            self.reject_persistent_turn(worker, error);
        }
        self.end_worker(worker, None);
    }

    /// A graceful end of input, then the end of the process tree.
    fn end_worker(&self, worker: &Rc<Worker>, kill_options: Option<KillOptions>) {
        drop(worker.child.stdin().end());
        self.kill(&worker.child, kill_options);
        self.remove_worker(worker);
    }

    fn rekey_worker(&self, worker: &Rc<Worker>, session_id: &str) {
        let mut workers = self.workers.borrow_mut();
        workers.retain(|key, candidate| key == session_id || !Rc::ptr_eq(candidate, worker));
        workers.insert(session_id.to_owned(), worker.clone());
    }

    fn remove_worker(&self, worker: &Rc<Worker>) {
        if worker.removed.replace(true) {
            return;
        }
        self.workers.borrow_mut().retain(|_, candidate| !Rc::ptr_eq(candidate, worker));
        if let Some(dir) = worker.log_dir.clone() {
            spawn(async move { remove_log_dir(&dir).await });
        }
    }

    pub fn reap_idle_workers(&self) {
        let now = self.now();
        for worker in self.all_workers() {
            if !worker.turn.is_some() && now - worker.last_activity_at.get() >= self.idle_worker_ttl_ms as i64 {
                self.stop_worker(&worker, None);
            }
        }
    }
}
