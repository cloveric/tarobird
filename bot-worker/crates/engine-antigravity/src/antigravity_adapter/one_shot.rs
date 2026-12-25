//! A process for one native slash command.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::errors::with_failed_turn_usage;
use tb_engine_api::{EngineStreamEvent, UserMessageInput};
use tb_engine_kit::child::{ChildProcess, Exit};
use tb_engine_kit::engine_children::EngineChildren;
use tb_engine_kit::engine_timeouts::timeout_minutes;
use tb_engine_kit::process_tree::KillOptions;
use tb_engine_kit::turn_cancellation::app_stop_kill_options;
use tb_js::abort::ListenerGuard;
use tb_js::json::ValueExt;
use tb_js::{Deferred, JsError, Res, Value, bail, fs, path, timer};
use tb_state::logical_session::is_logical_session_id;

use super::stream::{Diagnostic, Lines, TurnStream, missing_conversation_id, read_conversation_id, read_events, read_rest, record, unsupported_event};
use super::{ANTIGRAVITY_RESULT_CLOSE_GRACE_MS, Adapter, Launch, RunResponse, STOPPED_BY_USER, is_unsupported_log_file_flag_error, remove_log_dir};
use crate::antigravity_acp_adapter::engine_children;
use crate::fields::{Field, TimerSlot, Watchdog};

pub struct OneShot {
    child: ChildProcess,
    children: EngineChildren,
    stream: TurnStream,
    stdout: RefCell<Lines>,
    stderr: RefCell<Diagnostic>,
    expected_session_id: Option<String>,
    session_id: Field<Option<String>>,
    init_seen: Cell<bool>,
    settled: Cell<bool>,
    total_timeout: TimerSlot,
    inactivity_timeout: Field<Option<Rc<Watchdog>>>,
    result_close_grace_timeout: TimerSlot,
    abort_cleanup: RefCell<Option<ListenerGuard>>,
    result: Deferred<RunResponse>,
}

fn remove_log_file_args(args: &[String]) -> Vec<String> {
    let mut skip = false;
    let keep = |arg: &&String| {
        if std::mem::take(&mut skip) {
            return false;
        }
        skip = *arg == "--log-file";
        !skip
    };
    args.iter().filter(keep).cloned().collect()
}

impl Adapter {
    /// Text stdin enters native print-mode slash expansion as direct -p does.
    /// Stream-json stdin does not expand /goal; keep the native one-shot path
    /// without exposing its prompt, private context or attachments in argv.
    pub async fn run_native_goal(self: &Rc<Self>, session_id: &str, prompt: String, launch: &Launch, input: UserMessageInput) -> Res<RunResponse> {
        let turn_log_dir = fs::mkdtemp(path::join(&[&path::tmp(), "cctb-agy-log-"])).await?;
        let conversation = Some(session_id).filter(|session_id| !is_logical_session_id(session_id));
        let args = self.launch_args("text", launch, Some(path::join(&[&turn_log_dir, "turn.log"])), conversation);
        let run = async |args: &[String]| self.run_antigravity_command(args, prompt.clone(), launch, &input, conversation).await;
        let mut response = run(&args).await;
        if response.as_ref().is_err_and(is_unsupported_log_file_flag_error) {
            response = run(&remove_log_file_args(&args)).await;
        }
        remove_log_dir(&turn_log_dir).await;
        response
    }

    async fn run_antigravity_command(
        self: &Rc<Self>,
        args: &[String],
        stdin_payload: String,
        launch: &Launch,
        input: &UserMessageInput,
        expected_session_id: Option<&str>,
    ) -> Res<RunResponse> {
        let child = self.spawn(args, launch.workspace.clone())?;
        let children = engine_children(&child, &self.kill_process_tree);
        let command = Rc::new(OneShot {
            child: child.clone(),
            children: children.clone(),
            stream: TurnStream::new(input.on_progress.clone(), input.on_engine_event.clone(), children, launch.model.clone()),
            stdout: RefCell::default(),
            stderr: RefCell::default(),
            expected_session_id: expected_session_id.map(str::to_owned),
            session_id: Field::default(),
            init_seen: Cell::new(false),
            settled: Cell::new(false),
            total_timeout: TimerSlot::default(),
            inactivity_timeout: Field::default(),
            result_close_grace_timeout: TimerSlot::default(),
            abort_cleanup: RefCell::default(),
            result: Deferred::new(),
        });
        let result = command.result.promise();
        self.one_shots.borrow_mut().push(command.clone());

        let reject_and_kill = |command: &Rc<OneShot>| {
            let (adapter, command) = (self.clone(), command.clone());
            move |error: JsError| command.reject_and_kill(&adapter, error, None)
        };
        if let Some(limit) = self.options.turn_timeout_ms.filter(|ms| *ms > 0 && !launch.timeout_disabled) {
            let fail = reject_and_kill(&command);
            command.total_timeout.set(timer::set_timeout(limit, move || {
                fail(JsError::new(format!("Antigravity process turn timed out after {} minutes", timeout_minutes(limit))));
            }));
        }
        if let Some(limit) = self.inactivity_timeout_ms.filter(|_| !launch.timeout_disabled) {
            let fail = reject_and_kill(&command);
            command.inactivity_timeout.set(Some(Watchdog::start(limit, move || {
                fail(JsError::new(format!("Antigravity process turn became inactive after {} minutes", timeout_minutes(limit))));
            })));
        }

        let (adapter, failed) = (self.clone(), command.clone());
        child.on_error(move |error| failed.reject(&adapter, error.clone()));
        let (adapter, closed) = (self.clone(), command.clone());
        child.on_close(move |exit| closed.handle_close(&adapter, exit));
        let (adapter, reader) = (self.clone(), command.clone());
        child.stdout().on_data(move |chunk| {
            if reader.settled.get() {
                return;
            }
            let text = reader.stdout.borrow_mut().decode(chunk);
            if let Err(error) = read_events(&reader.stdout, &text, |event| reader.process_event(&adapter, event)) {
                reader.reject_and_kill(&adapter, error, None);
            }
        });
        let reader = command.clone();
        child.stderr().on_data(move |chunk| {
            if !reader.settled.get() {
                reader.stderr.borrow_mut().push(chunk);
            }
        });
        let fail = reject_and_kill(&command);
        child.stdin().on_error(move |error| fail(error.clone()));

        if let Some(signal) = &input.abort_signal {
            let (adapter, stopped, source) = (self.clone(), command.clone(), signal.clone());
            let on_abort = move || stopped.reject_and_kill(&adapter, JsError::new(STOPPED_BY_USER), app_stop_kill_options(Some(&source)));
            if signal.is_aborted() {
                on_abort();
                return result.await;
            }
            command.abort_cleanup.replace(Some(signal.on_abort(move |_| on_abort())));
        }
        drop(child.stdin().end_with(stdin_payload));
        result.await
    }
}

impl OneShot {
    /// True once: the caller tells the result.
    fn settle(self: &Rc<Self>, adapter: &Adapter) -> bool {
        if self.settled.replace(true) {
            return false;
        }
        self.total_timeout.clear();
        self.inactivity_timeout.set(None);
        self.result_close_grace_timeout.clear();
        drop(self.abort_cleanup.take());
        adapter.one_shots.borrow_mut().retain(|command| !Rc::ptr_eq(command, self));
        true
    }

    fn reject_with_usage(&self, error: JsError) {
        self.result.reject(with_failed_turn_usage(error, self.stream.usage().as_ref()));
    }

    fn reject(self: &Rc<Self>, adapter: &Adapter, error: JsError) {
        if self.settle(adapter) {
            self.reject_with_usage(error);
        }
    }

    fn reject_and_kill(self: &Rc<Self>, adapter: &Adapter, error: JsError, kill_options: Option<KillOptions>) {
        if self.settle(adapter) {
            adapter.kill(&self.child, kill_options);
            self.reject_with_usage(self.stream.failure(error));
        }
    }

    pub fn stop(self: &Rc<Self>, adapter: &Adapter, error: JsError) {
        drop(self.child.stdin().end());
        self.reject_and_kill(adapter, error, None);
    }

    fn resolve_successful_result(self: &Rc<Self>, adapter: &Adapter) {
        if !self.settle(adapter) {
            return;
        }
        let text = self.stream.result_text();
        if text.is_empty() {
            return self.reject_with_usage(JsError::new("Antigravity completed without returning a response"));
        }
        self.result.resolve(RunResponse { text, session_id: self.session_id.get(), usage: self.stream.usage() });
    }

    fn schedule_result_close_grace(self: &Rc<Self>, adapter: &Rc<Adapter>) {
        self.total_timeout.clear();
        self.inactivity_timeout.set(None);
        let (adapter, command) = (adapter.clone(), self.clone());
        self.result_close_grace_timeout.set(timer::set_timeout(ANTIGRAVITY_RESULT_CLOSE_GRACE_MS, move || {
            if !command.settled.get() {
                adapter.kill(&command.child, None);
                command.resolve_successful_result(&adapter);
            }
        }));
    }

    fn set_session_id(&self, candidate: Option<&Value>, event_name: &str) -> Res {
        let next = read_conversation_id(candidate).ok_or_else(|| missing_conversation_id(event_name))?;
        if let Some(expected) = self.expected_session_id.as_deref().filter(|expected| !expected.is_empty() && *expected != next) {
            bail!("Antigravity conversation_id {next} does not match the requested conversation {expected}");
        }
        match self.session_id.get() {
            Some(current) if current == next => {}
            Some(_) => bail!("Antigravity conversation_id changed during turn"),
            None => {
                self.session_id.set(Some(next.clone()));
                self.stream.emit(EngineStreamEvent::Session { session_id: Some(next) });
            }
        }
        Ok(())
    }

    fn process_event(self: &Rc<Self>, adapter: &Rc<Adapter>, parsed: &Value) -> Res {
        match parsed.str_prop("event").unwrap_or_default() {
            "init" => {
                if self.init_seen.get() {
                    bail!("Antigravity emitted more than one init event");
                }
                self.set_session_id(parsed.prop("conversation_id"), "init")?;
                self.init_seen.set(true);
            }
            "step_update" => {
                if self.stream.result_seen() {
                    return Ok(());
                }
                if !self.init_seen.get() {
                    bail!("Antigravity emitted step_update before init");
                }
                let Some(step) = record(parsed.prop("step_update")) else { return Ok(()) };
                if let Some(conversation_id) = step.prop("conversation_id") {
                    self.set_session_id(Some(conversation_id), "step_update")?;
                }
                if self.stream.step(step, self.session_id.get().as_deref())
                    && let Some(watchdog) = self.inactivity_timeout.get()
                {
                    watchdog.restart();
                }
            }
            "result" => {
                if !self.init_seen.get() {
                    bail!("Antigravity emitted result before init");
                }
                if self.stream.result_seen() {
                    bail!("Antigravity emitted more than one result event");
                }
                let Some(result) = record(parsed.prop("result")) else { bail!("Antigravity emitted an invalid result event") };
                self.set_session_id(result.prop("conversation_id"), "result")?;
                self.stream.result(result, self.session_id.get().as_deref())?;
                self.schedule_result_close_grace(adapter);
            }
            _ => return Err(unsupported_event("event", parsed)),
        }
        Ok(())
    }

    fn handle_close(self: &Rc<Self>, adapter: &Rc<Adapter>, exit: Exit) {
        self.children.end(!self.settled.get() && exit.code != Some(0));
        if self.settled.get() {
            return;
        }
        if let Err(error) = read_rest(&self.stdout, |event| self.process_event(adapter, event)) {
            return self.reject_and_kill(adapter, error, None);
        }
        self.stderr.borrow_mut().end();
        if exit.code != Some(0) {
            let message = self.stderr.borrow().describe_exit(exit);
            let error = if self.stream.result_seen() { JsError::new(message) } else { self.stream.exit_failure(message) };
            self.reject(adapter, error);
        } else if !self.stream.result_seen() {
            self.reject(adapter, self.stream.exit_failure("Antigravity exited successfully without a result event".to_owned()));
        } else {
            self.resolve_successful_result(adapter);
        }
    }
}
