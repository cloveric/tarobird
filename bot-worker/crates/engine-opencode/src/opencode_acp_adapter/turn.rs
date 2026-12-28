//! One user message: its configuration, prompt and answer, and every way a
//! turn can end.
use std::rc::Rc;
use std::time::Duration;

use tb_config::instance_config::{ReadOptions, read_validated_config_file, resolve_engine_override, unsupported_engine_effort_error};
use tb_config::opencode_model_discovery::to_opencode_effort;
use tb_engine_api::errors::{Incomplete, failed_turn_usage, incomplete, steering_rejected, turn_cancelled, with_failed_turn_usage};
use tb_engine_api::{
    AdapterResponse, AdapterUsage, Engine, EngineOverride, EngineStreamEvent, SteerInput, SteeringApplication, TextEvent, UserMessageInput, is_aborted,
};
use tb_engine_kit::abort_race::race_abort;
use tb_engine_kit::acp_connection::request_error_code;
use tb_engine_kit::engine_timeouts::format_timeout_minutes;
use tb_engine_kit::image_mime::image_mime;
use tb_engine_kit::paths::path_to_file_url;
use tb_engine_kit::turn_cancellation::APP_STOP_PROCESS_GRACE_MS;
use tb_engine_kit::turn_instructions::render_private_turn_instructions;
use tb_js::json::ValueExt;
use tb_js::string::{head16, trim, trim_start};
use tb_js::time::{now_ms, sleep};
use tb_js::timer::set_timeout;
use tb_js::{AbortSignal, JsError, Promise, Res, Value, bail, fs, json, path, re, spawn};
use tb_locale::host_t;
use tb_protocol::approval_mode::{ApprovalMode, resolve_approval_mode_for_engine};

use super::goal_text::{format_goal_ack, format_goal_refusal, format_goal_status, mode_confirmation, told_goal};
use super::parse::{
    after_unconfirmed_model_change, as_acp_error, extract_tool_usage, find_config_option, is_probably_utf8_text, prompt_capability, read_acp_error_message,
};
use super::types::{GoalAction, GoalState, SubagentStatus, Turn, Worker};
use super::updates::result_event;
use super::{
    ACP_TIMEOUT, COMMAND_POLL_MS, COMMANDS_COMPLETE_MS, MAX_IMAGE_BYTES, MAX_INSTRUCTIONS_CHARS, MAX_TEXT_ATTACHMENT_BYTES, OpenCodeAcpAdapter,
    STOPPED_BY_USER, with_timeout,
};

/// The settings one turn or side conversation runs with.
#[derive(Clone, Debug, PartialEq)]
pub struct RuntimeConfig {
    pub approval_mode: ApprovalMode,
    pub model: Option<String>,
    /// Free text: a committed configuration may name an effort this version
    /// does not know.
    pub effort: Option<String>,
}

/// `model || undefined`
fn chosen(text: Option<&String>) -> Option<&str> {
    text.map(String::as_str).filter(|text| !text.is_empty())
}

fn stopped() -> JsError {
    turn_cancelled(STOPPED_BY_USER)
}

/// The blocks of a prompt, and what the worker then knows about the standing
/// instructions: unchanged, applied, or (`Some(None)`) to be sent again.
struct Prompt {
    blocks: Vec<Value>,
    applied_instructions: Option<Option<String>>,
    /// A native command that OpenCode only starts with the prompt.
    command: bool,
}

impl Worker {
    pub fn merge_turn_usage(turn: &Turn, reported: Option<AdapterUsage>) -> Option<AdapterUsage> {
        turn.cost_taken.set(true);
        let cost_usd = turn.cost_usd.get().filter(|cost| *cost > 0.0);
        if reported.is_none() && cost_usd.is_none() {
            return None;
        }
        let reported = reported.unwrap_or_default();
        Some(AdapterUsage { cached_tokens: reported.cached_tokens.filter(|count| *count > 0), cost_usd, ..reported })
    }

    /// What the turn has cost until now.
    pub fn usage_so_far(turn: &Turn) -> Option<AdapterUsage> {
        let known = turn.usage.borrow().clone();
        Self::merge_turn_usage(turn, known)
    }

    /// Announces a new native session once.
    fn take_announcement(&self) -> Option<EngineStreamEvent> {
        let session_id = self.session()?;
        self.announce_session.replace(false).then_some(EngineStreamEvent::Session { session_id: Some(session_id) })
    }

    /// Ends the turn; only the first call counts.
    pub fn settle_turn(self: &Rc<Self>, turn: &Rc<Turn>, outcome: Res<AdapterResponse>) {
        if turn.done.replace(true) {
            return;
        }
        turn.live_goal.dispose();
        turn.stop_timer.borrow_mut().take();
        turn.total_timer.borrow_mut().take();
        turn.inactivity.clear();
        turn.abort_cleanup.borrow_mut().take();
        turn.approvals.abort();
        if self.is_current_turn(turn) {
            *self.turn.borrow_mut() = None;
            let open: Vec<String> = self.tools.borrow().keys().cloned().collect();
            for id in open {
                self.retire_tool(&id);
            }
        }
        self.pending_subagent_tools.borrow_mut().retain(|_, tool| !tool.turn.as_ref().is_some_and(|own| Rc::ptr_eq(own, turn)));
        let foreground = match &outcome {
            Ok(_) => SubagentStatus::Done,
            Err(_) if turn.stop_requested.get() => SubagentStatus::Stopped,
            Err(_) => SubagentStatus::Error,
        };
        for sub in self.all_subagents() {
            let ended = {
                let mut state = sub.state.borrow_mut();
                if !state.belongs_to(turn) {
                    continue;
                }
                state.turn = None;
                match (state.running(), state.background) {
                    (false, _) => None,
                    (true, false) => Some(foreground),
                    (true, true) => (outcome.is_ok() && state.answered()).then_some(SubagentStatus::Done),
                }
            };
            if let Some(status) = ended {
                self.finish_subagent(&sub, status);
            }
        }
        self.touch();
        // Seal and clean up immediately. Only the result waits for already
        // accepted cost updates, independently of any blocked event observer.
        let Some(update) = turn.last_cost_update.borrow_mut().take() else {
            turn.response.settle(outcome);
            return;
        };
        let turn = turn.clone();
        spawn(async move {
            let _ = update.await;
            let result = match outcome {
                Ok(mut answer) => {
                    answer.usage = Self::merge_turn_usage(&turn, answer.usage);
                    Ok(answer)
                }
                Err(error) => {
                    let known = failed_turn_usage(&error).or_else(|| turn.usage.borrow().clone());
                    Err(with_failed_turn_usage(error, Self::merge_turn_usage(&turn, known).as_ref()))
                }
            };
            turn.response.settle(result);
        });
    }

    fn fail_turn(self: &Rc<Self>, turn: &Rc<Turn>, error: JsError, usage: Option<&AdapterUsage>) {
        self.settle_turn(turn, Err(with_failed_turn_usage(error, usage)));
    }

    /// Settles a turn whose process is gone or going.
    pub fn fail_open_turn(self: &Rc<Self>, failure: impl FnOnce(&Turn) -> JsError) {
        if let Some(turn) = self.active_turn() {
            let usage = Self::usage_so_far(&turn);
            let error = failure(&turn);
            self.fail_turn(&turn, error, usage.as_ref());
        }
    }

    async fn set_config_option(&self, id: &str, value: &str, timeout_ms: u64, message: &str) -> Res<Value> {
        let session_id = self.session_id.borrow().clone();
        let params = json!({ "sessionId": session_id, "configId": id, "value": value });
        with_timeout(self.connection().request("session/set_config_option", params), timeout_ms, message).await
    }

    fn option(&self, id: &str, category: &str) -> Option<super::types::ConfigSelect> {
        find_config_option(&self.config_options.borrow(), id, category).cloned()
    }
}

impl OpenCodeAcpAdapter {
    pub(super) async fn load_runtime_config(
        &self,
        committed: Option<(Option<String>, Option<String>)>,
        requested: Option<&EngineOverride>,
    ) -> Res<RuntimeConfig> {
        let mut approval_mode = resolve_approval_mode_for_engine("opencode", None, false);
        let (mut model, mut effort) = committed.unwrap_or_default();
        if let Some(config_path) = &self.0.config_path {
            let config = read_validated_config_file(config_path, ReadOptions::execution()).await?;
            approval_mode = resolve_approval_mode_for_engine("opencode", config.get("approvalMode"), false);
            let text = |key: &str| config.get(key).and_then(Value::as_str).map(trim).filter(|text| !text.is_empty()).map(str::to_owned);
            model = model.or_else(|| text("model"));
            effort = effort.or_else(|| text("effort"));
        }
        let (model, effort) = resolve_engine_override(Engine::Opencode, (model, effort), requested)?;
        Ok(RuntimeConfig { approval_mode, model, effort })
    }

    pub(super) async fn run_user_message(self, session_id: String, input: UserMessageInput) -> Res<AdapterResponse> {
        if self.0.destroyed.get() {
            bail!("OpenCode ACP adapter has been destroyed");
        }
        if let Some(exiting) = self.0.restarts.exiting(&session_id) {
            exiting.await?;
        }

        let config = self.load_runtime_config(input.committed_config.clone(), input.engine_override.as_ref()).await?;
        if let Some(captured) = &input.on_turn_config_captured {
            captured();
        }

        let workspace = self.workspace(input.workspace_override.as_deref());
        let worker = self.ensure_worker_with_abort(&session_id, &workspace, config.approval_mode, &input).await?;

        if worker.is_gone() {
            return Err(worker.unavailable());
        }
        if worker.is_busy() {
            bail!("OpenCode session already has an active turn");
        }
        worker.reserved.set(true);
        let result = self.run_reserved(&worker, &session_id, config, input).await;
        worker.reserved.set(false);
        result
    }

    async fn run_reserved(&self, worker: &Rc<Worker>, session_id: &str, config: RuntimeConfig, mut input: UserMessageInput) -> Res<AdapterResponse> {
        let command = trim(input.authored_text.as_deref().unwrap_or(&input.text)).to_owned();
        let mode_command = re!(r"^\/(plan|build)(?:\s+([\s\S]+))?$", "i").exec(&command);
        let mode = mode_command.as_ref().map(|found| found.at(1).to_lowercase());
        let signal = input.abort_signal.clone();
        let strict_effort = input.engine_override.as_ref().is_some_and(|requested| requested.effort.is_some());
        let configuration = Promise::start({
            let (adapter, worker, mode, signal) = (self.clone(), worker.clone(), mode.clone(), signal.clone());
            async move {
                let earlier = worker.config_drain.borrow().clone();
                if let Some(earlier) = earlier {
                    let _ = earlier.await;
                }
                if is_aborted(signal.as_ref()) {
                    return Ok(());
                }
                if worker.is_gone() {
                    return Err(worker.failure.borrow().clone().unwrap_or_else(|| JsError::new("expired")));
                }
                adapter.apply_turn_config(&worker, &config, strict_effort, signal.as_ref()).await?;
                if let Some(mode) = mode.filter(|_| !is_aborted(signal.as_ref())) {
                    adapter.apply_session_mode(&worker, &mode).await?;
                }
                Ok(())
            }
        });
        // Do not let a late reply overwrite the next turn's model or effort.
        let drain = Promise::start({
            let configuration = configuration.clone();
            async move {
                let _ = configuration.await;
                Ok(())
            }
        });
        *worker.config_drain.borrow_mut() = Some(drain.clone());
        spawn({
            let worker = worker.clone();
            async move {
                let _ = drain.clone().await;
                worker.config_drain.borrow_mut().take_if(|current| current.same(&drain));
            }
        });
        match &signal {
            Some(signal) => {
                race_abort(|| configuration, signal, || ()).await?;
                if signal.is_aborted() {
                    return Err(stopped());
                }
            }
            None => configuration.await?,
        }
        if let (Some(found), Some(mode)) = (&mode_command, &mode) {
            let arguments = found.get(2).map(trim).unwrap_or_default().to_owned();
            if arguments.is_empty() {
                let confirmation = mode_confirmation(mode == "plan", input.locale);
                return answer_directly(worker, session_id, &input, confirmation.to_owned()).await;
            }
            input.text = re!(r"^\/(?:plan|build)\s+", "i").replace(trim_start(&input.text), "");
            if input.authored_text.is_some() {
                input.authored_text = Some(arguments);
            }
        }

        let goal_text = trim(&input.text).to_owned();
        let mut goal = None;
        if let Some(found) = re!(r"^\/goal(?:\s+([\s\S]+))?$", "i").exec(&goal_text) {
            let rest = found.get(1).map(trim).unwrap_or_default();
            goal = match rest.to_ascii_lowercase().as_str() {
                "" | "status" => {
                    if !worker.goal_known.get() {
                        self.read_goal(worker).await?;
                    }
                    let status = format_goal_status(worker.goal.borrow().as_ref(), input.locale);
                    return answer_directly(worker, session_id, &input, status).await;
                }
                "pause" => Some((GoalAction::Pause, None)),
                "resume" => Some((GoalAction::Resume, None)),
                "clear" => Some((GoalAction::Clear, None)),
                _ => Some((GoalAction::Set, Some(rest.to_owned()))),
            };
        }

        self.await_command(worker, &input).await;
        let prompt = build_prompt_blocks(worker, &input).await;
        if is_aborted(input.abort_signal.as_ref()) {
            return Err(stopped());
        }
        if let Some(assert_current) = &input.assert_before_input_commit {
            assert_current()?;
        }

        self.run_turn(worker, session_id, prompt, &input, goal).await
    }

    /// On a busy computer a new process first offers only its own commands;
    /// those of the person's files follow.
    async fn await_command(&self, worker: &Worker, input: &UserMessageInput) {
        let Some(name) = re!(r"^\s*\/([A-Za-z0-9][A-Za-z0-9._:-]*)(?:\s|$)").exec(&input.text).map(|found| found.at(1).to_owned()) else { return };
        while !self.0.cached_commands.borrow().iter().any(|(command, _)| *command == name)
            && now_ms() - worker.opened_at.get() < COMMANDS_COMPLETE_MS
            && !worker.removed.get()
            && !is_aborted(input.abort_signal.as_ref())
        {
            sleep(20).await;
        }
    }

    /// A goal of an earlier process: OpenCode tells it only in its refusal of a
    /// bare `/goal`.
    async fn read_goal(&self, worker: &Rc<Worker>) -> Res {
        // The list of commands follows the answer that opened the session.
        for _ in 0..50 {
            if self.0.received_commands.get() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let offered = self.0.cached_commands.borrow().iter().any(|(name, _)| name == "goal");
        let Some(session_id) = worker.session().filter(|_| offered) else { return Ok(()) };
        let params = json!({ "sessionId": session_id, "prompt": [{ "type": "text", "text": "/goal" }] });
        let answer = with_timeout(worker.connection().request("session/prompt", params), self.0.initialize_timeout_ms, "OpenCode ACP goal request timed out");
        let goal = match answer.await {
            Ok(_) => return Ok(()),
            Err(error) if error.is(ACP_TIMEOUT) => return Err(error),
            Err(error) => {
                let detail = read_acp_error_message(&error);
                let goal = told_goal(&detail);
                // Only the bare usage refusal or an explicit empty state means no goal.
                if goal.is_none() && !re!(r"^(?:Internal error: )?(?:Usage: /goal\b.*|No goal is set\.)$").test(&detail) {
                    return Err(as_acp_error(&error));
                }
                goal
            }
        };
        worker.set_goal(goal);
        Ok(())
    }

    async fn apply_turn_config(&self, worker: &Rc<Worker>, config: &RuntimeConfig, strict_effort: bool, signal: Option<&AbortSignal>) -> Res {
        if worker.session().is_none() {
            return Ok(());
        }
        let timeout_ms = self.0.initialize_timeout_ms;
        let wanted_model = chosen(config.model.as_ref());
        let target_model = wanted_model.map(str::to_owned).or_else(|| worker.default_model.borrow().clone().filter(|model| !model.is_empty()));
        if let (Some(target), Some(option)) = (&target_model, worker.option("model", "model"))
            && option.current_value.as_ref() != Some(target)
        {
            let answer = worker.set_config_option(&option.id, target, timeout_ms, "OpenCode ACP model selection timed out").await;
            let answer = match (answer, wanted_model) {
                (Ok(answer), _) => answer,
                (Err(_), None) => Value::Null,
                (Err(error), Some(model)) => {
                    let detail = read_acp_error_message(&error);
                    if re!("invalid|unknown|not found|unavailable|unsupported", "i").test(&detail) {
                        let message = format!("Invalid model selection: {model} is not available in OpenCode. ({detail})");
                        return Err(JsError::new(message).with_cause(error));
                    }
                    return Err(error);
                }
            };
            after_unconfirmed_model_change(&mut worker.config_options.borrow_mut());
            if answer.truthy() {
                worker.apply_config_options_update(answer.prop("configOptions"), Some((&option.id, target)));
            }
        }

        let effort_option = worker.option("effort", "thought_level");
        if is_aborted(signal) {
            return Ok(());
        }
        let unsupported = |effort: &str| unsupported_engine_effort_error(Engine::Opencode, effort, config.model.as_deref());
        // Persistent is opt-in per model. A Bot default may be inherited by a
        // different conversation model; reset instead of carrying a previous turn.
        let mut effort = config.effort.as_deref();
        if effort == Some("persistent") {
            let applied_model = worker.option("model", "model").and_then(|option| option.current_value);
            let other_model = target_model.is_some() && applied_model != target_model;
            if other_model || !effort_option.as_ref().is_some_and(|option| option.offers("persistent")) {
                if strict_effort {
                    return Err(unsupported("persistent"));
                }
                effort = None;
            }
        }
        let (target_effort, message) = match (effort, &effort_option) {
            (Some(effort), None) => {
                if strict_effort && !effort.is_empty() {
                    return Err(unsupported(effort));
                }
                return Ok(());
            }
            (Some(effort), Some(option)) => {
                let target = to_opencode_effort(Some(effort));
                let offered = option.options.is_empty() || option.offers(&target);
                if !offered && strict_effort && !effort.is_empty() {
                    return Err(unsupported(effort));
                }
                if !offered || option.current_value.as_ref() == Some(&target) {
                    return Ok(());
                }
                (target, "OpenCode ACP effort selection timed out")
            }
            (None, Some(option)) if chosen(option.current_value.as_ref()).is_some_and(|value| value != "default") && option.offers("default") => {
                ("default".to_owned(), "OpenCode ACP effort reset timed out")
            }
            (None, _) => return Ok(()),
        };
        let Some(option) = effort_option else { return Ok(()) };
        let answer = worker.set_config_option(&option.id, &target_effort, timeout_ms, message).await?;
        worker.apply_config_options_update(answer.prop("configOptions"), Some((&option.id, &target_effort)));
        Ok(())
    }

    /// `mode` is `plan` or `build`.
    async fn apply_session_mode(&self, worker: &Rc<Worker>, mode: &str) -> Res {
        let Some(option) = worker.option("mode", "mode").filter(|_| worker.session().is_some()) else { return Ok(()) };
        if option.current_value.as_deref() == Some(mode) || (!option.options.is_empty() && !option.offers(mode)) {
            return Ok(());
        }
        let answer = worker.set_config_option(&option.id, mode, self.0.initialize_timeout_ms, "OpenCode ACP mode switch timed out").await?;
        worker.apply_config_options_update(answer.prop("configOptions"), Some((&option.id, mode)));
        Ok(())
    }

    fn run_turn(
        &self,
        worker: &Rc<Worker>,
        session_key: &str,
        prompt: Prompt,
        input: &UserMessageInput,
        goal: Option<(GoalAction, Option<String>)>,
    ) -> Promise<AdapterResponse> {
        let turn = Rc::new(Turn::new(input, goal));
        let response = turn.response.promise();
        worker.flush_wake();
        *worker.turn.borrow_mut() = Some(turn.clone());
        *worker.last_turn_handler.borrow_mut() = input.on_engine_event.clone();

        if let Some(event) = worker.take_announcement() {
            turn.emit(event);
        }

        if let Some(limit_ms) = self.0.turn_runtime_limit_ms.filter(|limit| *limit > 0 && !turn.timeouts_disabled) {
            let (adapter, stopping, own) = (self.clone(), worker.clone(), turn.clone());
            *turn.total_timer.borrow_mut() = Some(set_timeout(limit_ms, move || {
                let reason = JsError::new(format!("OpenCode turn timed out after {}", format_timeout_minutes(limit_ms)));
                adapter.request_turn_stop(&stopping, &own, reason, 1_000);
            }));
        }
        self.reset_inactivity_watchdog(worker, &turn);

        if let Some(signal) = &input.abort_signal {
            if signal.is_aborted() {
                worker.settle_turn(&turn, Err(stopped()));
                return response;
            }
            let (adapter, stopping, own) = (self.clone(), worker.clone(), turn.clone());
            // The App's own stop has the same grace period as every other abort.
            let listener = signal.on_abort(move |_| adapter.request_turn_stop(&stopping, &own, stopped(), APP_STOP_PROCESS_GRACE_MS));
            *turn.abort_cleanup.borrow_mut() = Some(listener);
        }

        if let Some(instructions) = prompt.applied_instructions {
            *worker.applied_instructions.borrow_mut() = instructions;
        }
        if let Some(committed) = &input.on_engine_input_committed {
            committed();
        }

        let session_id = worker.session_id.borrow().clone();
        let answer = worker.connection().request("session/prompt", json!({ "sessionId": session_id, "prompt": prompt.blocks }));
        let (adapter, worker, native_id) = (self.clone(), worker.clone(), session_id.unwrap_or_else(|| session_key.to_owned()));
        spawn(async move {
            let answer = answer.await;
            turn.events.drained().await;
            if turn.live_goal.enabled() && !turn.done.get() && answer.as_ref().is_ok_and(|answer| answer.str_prop("stopReason") == Some("end_turn")) {
                turn.live_goal.follow().await;
                if !turn.done.get() && !turn.stop_requested.get() && turn.live_goal.observed() && !worker.goal_complete() {
                    // Pause and clear prevent new rounds but may leave the current one running.
                    adapter.follow_command(&worker, &turn).await;
                }
                turn.events.drained().await;
            }
            if turn.live_goal.enabled() && turn.stop_requested.get() {
                // stop_goal owns teardown and settlement, including a late prompt reply.
                return;
            }
            if let Ok(answer) = &answer
                && prompt.command
                && answer.str_prop("stopReason") == Some("end_turn")
                && extract_tool_usage(answer.prop("usage")).is_none()
                && !turn.done.get()
                && !turn.stop_requested.get()
            {
                adapter.follow_command(&worker, &turn).await;
            }
            if !turn.done.get() {
                match answer {
                    Ok(answer) => finish_turn(&worker, &turn, &answer, native_id).await,
                    Err(error) => {
                        let usage = Worker::usage_so_far(&turn);
                        let refusal = turn.goal_action.filter(|_| !turn.stop_requested.get());
                        let refusal = refusal.and_then(|_| format_goal_refusal(as_acp_error(&error).message(), turn.locale));
                        if let Some(text) = refusal {
                            turn.emit(EngineStreamEvent::AssistantText(TextEvent { text: text.clone(), delta: false, session_id: Some(native_id.clone()) }));
                            answer_turn(&worker, &turn, text, native_id, usage).await;
                            return;
                        }
                        let failure = if turn.stop_requested.get() {
                            turn.stop_reason.borrow().clone().unwrap_or_else(stopped)
                        } else if turn.has_output() {
                            incomplete(as_acp_error(&error).message(), Incomplete::INTERRUPTED)
                        } else {
                            worker.with_stderr(as_acp_error(&error))
                        };
                        worker.fail_turn(&turn, failure, usage.as_ref());
                    }
                }
            }
        });
        response
    }

    /// OpenCode answers the request for a command before its work has ended,
    /// and says nothing at the end. But it refuses a steering message without
    /// content while the session works.
    async fn follow_command(&self, worker: &Rc<Worker>, turn: &Rc<Turn>) {
        if worker.initialized.borrow().pointer("/_meta/steering/supported") == Some(&Value::Bool(false)) {
            return;
        }
        turn.command_runs.set(true);
        let mut idle = 0;
        while !turn.done.get() {
            let params = json!({
                "sessionId": *worker.session_id.borrow(),
                "prompt": [{ "type": "image", "data": "", "mimeType": "image/png" }],
                "_meta": { "steering": { "idleBehavior": "promptRequired" } },
            });
            let answer = worker.connection().request("_session/steering", params);
            let works = match with_timeout(answer, self.0.steer_timeout_ms, "OpenCode steering request timed out").await {
                Ok(_) => false,
                Err(error) => re!("no data or uri", "i").test(&read_acp_error_message(&error)),
            };
            // The parent goes on when a child of the command has ended, so a single look is not enough.
            let children = worker.all_subagents().iter().any(|sub| {
                let state = sub.state.borrow();
                state.belongs_to(turn) && !state.closed
            });
            idle = if works || children { 0 } else { idle + 1 };
            if idle == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(COMMAND_POLL_MS)).await;
        }
        turn.events.drained().await;
    }

    pub(super) fn reset_inactivity_watchdog(&self, worker: &Rc<Worker>, turn: &Rc<Turn>) {
        let limit = self.0.inactivity_timeout_ms.filter(|limit| *limit > 0);
        let Some(limit_ms) = limit.filter(|_| !turn.done.get() && !turn.timeouts_disabled && worker.pending_permissions.get() == 0) else {
            turn.inactivity.clear();
            return;
        };
        let (adapter, stopping, own) = (self.clone(), worker.clone(), turn.clone());
        turn.inactivity.arm(limit_ms, move || {
            let reason = JsError::new(format!("OpenCode turn became inactive after {}", format_timeout_minutes(limit_ms)));
            adapter.request_turn_stop(&stopping, &own, reason, 1_000);
        });
    }

    /// Asks OpenCode to end the turn. If it does not answer in time, the turn
    /// ends here and the process is closed.
    fn request_turn_stop(&self, worker: &Rc<Worker>, turn: &Rc<Turn>, reason: JsError, grace_ms: u64) {
        if turn.done.get() || turn.stop_requested.replace(true) {
            return;
        }
        *turn.stop_reason.borrow_mut() = Some(reason.clone());
        turn.approvals.abort_with(reason.clone());
        if turn.live_goal.enabled() {
            self.stop_goal(worker, turn, reason, grace_ms);
            return;
        }
        if turn.command_runs.get() {
            // Nothing waits for an answer that `session/cancel` could end; closing the session ends its work.
            drop(worker.seal_all_open_subagents(SubagentStatus::Stopped));
            let usage = Worker::usage_so_far(turn);
            worker.fail_turn(turn, reason.clone(), usage.as_ref());
            self.close_worker(worker, Some(reason), Some(grace_ms));
            return;
        }
        if let Some(session_id) = worker.session().filter(|_| !worker.removed.get() && !worker.exited.get()) {
            drop(worker.connection().notify("session/cancel", json!({ "sessionId": session_id })));
        }
        let (adapter, worker, own) = (self.clone(), worker.clone(), turn.clone());
        *turn.stop_timer.borrow_mut() = Some(set_timeout(self.0.cancel_grace_ms, move || {
            if own.done.get() {
                return;
            }
            let usage = Worker::usage_so_far(&own);
            worker.fail_turn(&own, reason.clone(), usage.as_ref());
            adapter.close_worker(&worker, Some(reason), Some(grace_ms));
        }));
    }

    pub(super) async fn steer(self, session_id: String, input: SteerInput) -> Res<bool> {
        let text = trim(&input.text).to_owned();
        if text.is_empty() {
            return Ok(false);
        }
        let refuse = |reason| if input.throw_on_error { Err(steering_rejected(reason)) } else { Ok(false) };
        let Some(worker) = self.worker(&session_id).filter(|worker| !worker.removed.get() && !worker.is_closing()) else {
            return refuse("not_ready");
        };
        let Some(native_id) = worker.session() else { return refuse("not_ready") };
        if !worker.active_turn().is_some_and(|turn| !turn.stop_requested.get()) {
            return refuse("stale");
        }
        if !self.can_steer(&session_id) {
            return refuse("unsupported");
        }

        let request = worker.connection().request(
            "_session/steering",
            json!({
                "sessionId": native_id,
                "prompt": [{ "type": "text", "text": text }],
                "_meta": { "steering": { "idleBehavior": "promptRequired" } },
            }),
        );
        let error = match with_timeout(request, self.0.steer_timeout_ms, "OpenCode steering request timed out").await {
            Ok(response) => match response.str_prop("outcome").unwrap_or_default() {
                "injected" => {
                    if let Some(on_outcome) = &input.on_outcome {
                        on_outcome(SteeringApplication::Applied { via: "fold".to_owned() }, Some(true));
                    }
                    return Ok(true);
                }
                "promptRequired" => {
                    if let Some(on_outcome) = &input.on_outcome {
                        on_outcome(SteeringApplication::Dropped { reason: "not_started".to_owned() }, None);
                    }
                    return refuse("stale");
                }
                outcome => {
                    let outcome = if outcome.is_empty() { "unknown" } else { outcome };
                    JsError::new(format!("Unexpected OpenCode steering outcome: {outcome}"))
                }
            },
            Err(error) => error,
        };
        if request_error_code(&error) == Some(-32601) {
            return refuse("unsupported");
        }
        if input.throw_on_error { Err(as_acp_error(&error)) } else { Ok(false) }
    }
}

/// Answers a command that needs no turn of the model.
async fn answer_directly(worker: &Rc<Worker>, session_key: &str, input: &UserMessageInput, text: String) -> Res<AdapterResponse> {
    worker.reserved.set(false);
    let session_id = worker.session_id.borrow().clone();
    let native_id = session_id.clone().unwrap_or_else(|| session_key.to_owned());
    let announcement = worker.take_announcement();
    if let Some(on_event) = &input.on_engine_event {
        if let Some(event) = announcement {
            on_event(event).await?;
        }
        on_event(EngineStreamEvent::AssistantText(TextEvent { text: text.clone(), delta: false, session_id: Some(native_id.clone()) })).await?;
        on_event(result_event(text.clone(), native_id)).await?;
    }
    Ok(AdapterResponse { text, session_id, ..AdapterResponse::default() })
}

/// The prompt was answered.
async fn finish_turn(worker: &Rc<Worker>, turn: &Rc<Turn>, answer: &Value, native_id: String) {
    let usage = Worker::merge_turn_usage(turn, extract_tool_usage(answer.prop("usage")));
    turn.usage.borrow_mut().clone_from(&usage);
    if turn.stop_requested.get() {
        let reason = turn.stop_reason.borrow().clone().unwrap_or_else(stopped);
        worker.fail_turn(turn, reason, usage.as_ref());
        return;
    }
    if answer.str_prop("stopReason") == Some("cancelled") {
        if turn.declined.get() {
            // OpenCode ends the turn when an action is declined. That is the owner's choice, not a failure.
            let note = host_t!(turn.locale.unwrap_or(tb_engine_api::Locale::En), "已拒绝执行该操作，{0} 已停止本轮。", "OpenCode");
            let before = turn.text.borrow().clone();
            let added = if trim(&before).is_empty() { note } else { format!("\n\n{note}") };
            let text = before + &added;
            turn.emit(EngineStreamEvent::AssistantText(TextEvent { text: added, delta: true, session_id: Some(native_id.clone()) }));
            answer_turn(worker, turn, text, native_id, usage).await;
            return;
        }
        let error = incomplete("OpenCode ACP cancelled the turn unexpectedly", Incomplete::INTERRUPTED);
        worker.fail_turn(turn, error, usage.as_ref());
        return;
    }
    let mut text = turn.text.borrow().clone();
    if turn.live_goal.observed() {
        if !worker.goal_complete() {
            let status = match worker.goal.borrow().as_ref() {
                None => format_goal_ack(GoalAction::Clear, None, None, turn.locale),
                goal => format_goal_status(goal, turn.locale),
            };
            // The streamed response is already on the card. Send only the new line.
            let added = if trim(&text).is_empty() { status } else { format!("\n\n{status}") };
            turn.emit(EngineStreamEvent::AssistantText(TextEvent { text: added, delta: true, session_id: Some(native_id) }));
            turn.events.drained().await;
            worker.fail_turn(turn, turn_cancelled("OpenCode goal ended before completion"), usage.as_ref());
            return;
        }
        if trim(&text).is_empty() {
            text = format_goal_status(worker.goal.borrow().as_ref(), turn.locale);
            turn.emit(EngineStreamEvent::AssistantText(TextEvent { text: text.clone(), delta: false, session_id: Some(native_id.clone()) }));
        }
    } else if let Some(action) = turn.goal_action {
        let known = worker.goal.borrow().clone();
        match (action, known, &turn.goal_objective) {
            (GoalAction::Clear, ..) => worker.set_goal(None),
            (GoalAction::Set, known, Some(objective)) if known.as_ref().is_none_or(|goal| goal.objective != *objective) => {
                worker.set_goal(Some(GoalState { objective: objective.clone(), status: "active".to_owned(), ..GoalState::default() }));
            }
            (GoalAction::Pause, Some(goal), _) => worker.set_goal(Some(GoalState { status: "paused".to_owned(), ..goal })),
            (GoalAction::Resume, Some(goal), _) => worker.set_goal(Some(GoalState { status: "active".to_owned(), ..goal })),
            _ => {}
        }
        if trim(&text).is_empty() {
            text = format_goal_ack(action, worker.goal.borrow().as_ref(), turn.goal_objective.as_deref(), turn.locale);
            turn.emit(EngineStreamEvent::AssistantText(TextEvent { text: text.clone(), delta: false, session_id: Some(native_id.clone()) }));
        }
    }
    for sub in worker.all_subagents() {
        let done = {
            let state = sub.state.borrow();
            state.belongs_to(turn) && state.running() && (!state.background || state.answered())
        };
        if done {
            worker.finish_subagent(&sub, SubagentStatus::Done);
        }
    }
    answer_turn(worker, turn, text, native_id, usage).await;
}

async fn answer_turn(worker: &Rc<Worker>, turn: &Rc<Turn>, text: String, native_id: String, usage: Option<AdapterUsage>) {
    turn.emit(result_event(text.clone(), native_id));
    let _ = turn.events.current().await;
    let session_id = worker.session_id.borrow().clone();
    worker.settle_turn(turn, Ok(AdapterResponse { text, session_id, usage, ..AdapterResponse::default() }));
}

async fn build_prompt_blocks(worker: &Rc<Worker>, input: &UserMessageInput) -> Prompt {
    let mut sections = Vec::new();
    let mut applied_instructions = None;
    let stable_instructions = input.instructions.as_deref().map(trim).filter(|text| !text.is_empty());
    if let Some(instructions) = stable_instructions.filter(|text| worker.applied_instructions.borrow().as_deref() != Some(*text)) {
        sections.push(format!("<system_instructions>\n{}\n</system_instructions>", head16(instructions, MAX_INSTRUCTIONS_CHARS)));
        applied_instructions = Some(Some(instructions.to_owned()));
    }
    sections.extend(render_private_turn_instructions(input.turn_instructions.as_deref()));

    let (images, embedded) = {
        let initialized = worker.initialized.borrow();
        (prompt_capability(&initialized, "image"), prompt_capability(&initialized, "embeddedContext"))
    };
    // The file itself where OpenCode takes it, and always its path.
    let mut attachments = Vec::new();
    for file in &input.files {
        if let Ok(Some(block)) = attachment_block(file, images, embedded).await {
            attachments.push(block);
        }
    }

    let trimmed_user = trim_start(&input.text);
    let missing: Vec<String> = input.files.iter().filter(|file| !input.text.contains(file.as_str())).map(|file| format!("- {file}")).collect();
    let attached_files = (!missing.is_empty()).then(|| format!("Attached files:\n{}", missing.join("\n")));

    if re!(r"^\/[A-Za-z0-9][A-Za-z0-9._:-]*(?:\s|$)").test(trimmed_user) {
        // OpenCode ACP only expands native slash commands (`/compact`, `/goal`, `/review`, `/init`, skills)
        // when the command starts the very first prompt block without leading wrapper tags.
        let mut blocks = vec![json!({ "type": "text", "text": trimmed_user })];
        // These take no context: with anything after them they became a new objective.
        if !re!(r"^\/goal\s+(?:pause|resume|clear)\s*$", "i").test(trimmed_user) {
            // OpenCode joins every text block into the command's arguments, except what is marked as for the model only.
            let context = |text: String| json!({ "type": "text", "text": text, "annotations": { "audience": ["assistant"] } });
            sections.extend(attached_files);
            if !sections.is_empty() {
                blocks.push(context(sections.join("\n\n")));
            }
            blocks.extend(attachments.into_iter().map(|block| {
                let text = block.prop("resource").map(|file| {
                    let (uri, text) = (file.str_prop("uri").unwrap_or_default(), file.str_prop("text").unwrap_or_default());
                    context(format!("[{uri}]\n{text}"))
                });
                text.unwrap_or(block)
            }));
        }
        // A native command may drop what follows it (and `/compact` compacts it away);
        // null makes the next prompt send the instructions again.
        let command = !re!(r"^\/(?:goal|compact)(?:\s|$)", "i").test(trimmed_user);
        return Prompt { blocks, applied_instructions: Some(None), command };
    }

    sections.push(match attached_files {
        Some(attached) => format!("{}\n\n{attached}", input.text),
        None => input.text.clone(),
    });
    let mut blocks = vec![json!({ "type": "text", "text": sections.join("\n\n") })];
    blocks.extend(attachments);
    Prompt { blocks, applied_instructions, command: false }
}

/// `None`, or an error, leaves only the path in the prompt.
async fn attachment_block(file: &str, images: bool, embedded: bool) -> Res<Option<Value>> {
    let mime = image_mime(&path::extname(file).to_lowercase());
    let info = fs::stat(file).await?;
    if !info.is_file {
        return Ok(None);
    }
    if let Some(mime) = mime.filter(|_| images && info.size <= MAX_IMAGE_BYTES) {
        let data = tb_js::hash::base64(fs::read(file).await?);
        return Ok(Some(json!({ "type": "image", "mimeType": mime, "data": data, "uri": path_to_file_url(file) })));
    }
    if embedded && info.size <= MAX_TEXT_ATTACHMENT_BYTES {
        let data = fs::read(file).await?;
        if is_probably_utf8_text(&data) {
            let text = String::from_utf8_lossy(&data);
            return Ok(Some(json!({
                "type": "resource",
                "resource": { "uri": path_to_file_url(file), "mimeType": "text/plain", "text": text },
            })));
        }
    }
    Ok(None)
}
