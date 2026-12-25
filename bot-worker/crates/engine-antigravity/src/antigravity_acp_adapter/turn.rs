//! A message to a session: its prompts, how its turn ends, stops and
//! watchdogs.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_config::antigravity_turn_model::resolve_antigravity_turn_model;
use tb_engine_api::errors::{Incomplete, incomplete, with_failed_turn_usage};
use tb_engine_api::{
    AdapterResponse, ApprovalDecision, ApprovalRequest, ApprovalScopes, Effort, Engine, EngineStreamEvent, HistoryRejection, Locale, ResultEvent,
    UserMessageInput,
};
use tb_engine_kit::abort_race::race_abort;
use tb_engine_kit::engine_timeouts::timeout_minutes;
use tb_engine_kit::paths::HOST;
use tb_engine_kit::process_tree::KillOptions;
use tb_engine_kit::turn_cancellation::app_stop_kill_options;
use tb_js::json::{ValueExt, stringify};
use tb_js::string::{head16, trim};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, bail, json, obj, spawn, timer};
use tb_locale::host_t;
use tb_protocol::approval_mode::{ApprovalMode, render_antigravity_legacy_command_unavailable};
use tokio::time::Instant;

use tb_engine_kit::adapter_usage::add_usage;

use super::history::history_error;
use super::parse::{
    SwarmCommand, SwarmUnavailable, find_option, is_inline_media_rejection, is_plan_slash_command, is_silent_long_running, parse_swarm_command,
    permission_flags, render_swarm_unavailable_message, usage_from_prompt,
};
use super::prompt::{MAX_TOTAL_INLINE_MEDIA_BYTES, build_prompt};
use super::types::{Admission, PromptEntry, PromptOutcome, RuntimeConfig, Swarm, Turn, TurnWatchdog, WaitKind, Worker};
use super::worker::Launch;
use super::{ACP_TIMEOUT, ANTIGRAVITY_ACP_SILENT_WAIT_TIMEOUT_MS, Adapter, SwarmEnd, no_worker, stopped_by_user};
use crate::antigravity_swarm::{AcpSwarmState, read_swarm_board_files, render_swarm_board_summary, snapshot_swarm_members_file_sync};
use crate::fields::Field;

/// Either the message goes to the model, or it is answered here.
enum Prepared {
    Prompt { blocks: Vec<Value>, fallback: Option<Vec<Value>>, reply_suffix: Option<String> },
    Answer(String),
}

impl Adapter {
    pub async fn send_user_message(self: &Rc<Self>, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        if self.destroyed.get() {
            bail!("Adapter destroyed");
        }
        let answer = |text: String, session_id: &str| Ok(AdapterResponse { text, session_id: Some(session_id.to_owned()), ..AdapterResponse::default() });
        let mut config = self.load_runtime_config().await?;
        let configured = match &input.committed_config {
            Some(committed) => committed.clone(),
            None => (config.model.take(), config.effort.map(|effort| effort.as_str().to_owned())),
        };
        let (model, effort) = resolve_antigravity_turn_model(configured, input.engine_override.as_ref(), &self.executable, &self.child_env).await?;
        (config.model, config.effort) = (model, effort.as_deref().and_then(Effort::from_name));
        if let Some(captured) = &input.on_turn_config_captured {
            captured();
        }
        let whole_turn_approval = config.approval_mode == ApprovalMode::Normal && config.legacy_turn_approval;
        let swarm_command = parse_swarm_command(&input.text);
        let is_compact = trim(&input.text) == "/compact";
        if whole_turn_approval && (swarm_command.is_some() || is_compact) {
            let command = if swarm_command.is_some() { "/swarm" } else { "/compact" };
            return answer(render_antigravity_legacy_command_unavailable(input.locale.unwrap_or(Locale::En), command), session_id);
        }
        let workspace = HOST.resolve(&[input.workspace_override.as_deref().unwrap_or(&self.options.workspace_path)]);
        if whole_turn_approval {
            approve_whole_turn(&input, &workspace).await?;
        }
        // The Host's compact command carries no approval handler. A native /compact needs none:
        // a permission request that arrives without a handler is declined.
        let has_config = self.options.config_path.as_deref().is_some_and(|path| !path.is_empty());
        if config.approval_mode == ApprovalMode::Normal && has_config && input.on_approval_request.is_none() && !is_compact {
            bail!("Antigravity normal mode requires an approval handler");
        }
        if let Some(command) = &swarm_command
            && let Some(text) = self.answer_swarm_command(session_id, command, input.locale).await
        {
            return answer(text, session_id);
        }
        let launch_mode = if whole_turn_approval { ApprovalMode::FullAuto } else { config.approval_mode };
        let extra_workspaces = Rc::new(input.extra_workspaces.clone());
        let key = obj! {
            "workspace": workspace,
            "flags": permission_flags(launch_mode),
            "extraWorkspaces" ?: (!extra_workspaces.is_empty()).then(|| (*extra_workspaces).clone()),
        };
        let launch = Launch { workspace, key: stringify(&key), approval_mode: launch_mode, extra_workspaces };
        let worker = self.started_worker(session_id, launch, input.abort_signal.clone()).await?;
        let has_history_work = |id: &str| self.history_sessions.borrow().contains_key(id);
        if has_history_work(session_id) {
            return Err(history_error(HistoryRejection::Busy));
        }
        if worker.turn.is_some() || worker.reserved.get() {
            bail!("Antigravity session already has an in-flight turn");
        }
        worker.reserved.set(true);
        let prepared = self.prepare_prompt(&worker, &input, swarm_command.is_some(), &config).await;
        worker.reserved.set(false);
        let (blocks, fallback, reply_suffix) = match prepared? {
            Prepared::Prompt { blocks, fallback, reply_suffix } => (blocks, fallback, reply_suffix),
            Prepared::Answer(text) => return answer(text, &worker.session_id.get().unwrap_or_default()),
        };
        if self.destroyed.get() {
            return Err(worker.failure_or("Adapter destroyed"));
        }
        if worker.is_gone() {
            return Err(worker.failure.get().unwrap_or_else(no_worker));
        }
        if has_history_work(session_id) || worker.session_id.get().is_some_and(|id| has_history_work(&id)) {
            return Err(history_error(HistoryRejection::Busy));
        }
        // Legacy Normal has already granted its one approval. Unexpected native
        // permission requests are declined instead of prompting a second time.
        self.run_turn(&worker, session_id, blocks, input, whole_turn_approval, fallback, reply_suffix).await
    }

    /// What `/swarm` is answered with when it does not go to the model.
    async fn answer_swarm_command(self: &Rc<Self>, session_id: &str, command: &SwarmCommand, locale: Option<Locale>) -> Option<String> {
        if !self.check_swarm_version_supported().await {
            return Some(render_swarm_unavailable_message(SwarmUnavailable::Version, locale));
        }
        let is_chinese = locale == Some(Locale::Zh);
        if command.subcommand == "board" && command.task.to_lowercase() == "board" {
            let worker = self.live_worker(session_id);
            let swarm = self.load_swarm_board(session_id, worker.as_ref()).await.and_then(|board| board.swarm);
            return Some(render_swarm_board_summary(swarm.as_ref(), is_chinese));
        }
        command.task.is_empty().then(|| {
            if is_chinese {
                "用法：`/swarm <任务>`。例如：`/swarm 并行排查并修复登录测试`。".to_owned()
            } else {
                "Usage: `/swarm <task>`. For example: `/swarm investigate and fix the failing auth tests`.".to_owned()
            }
        })
    }

    async fn prepare_prompt(self: &Rc<Self>, worker: &Rc<Worker>, input: &UserMessageInput, is_swarm: bool, config: &RuntimeConfig) -> Res<Prepared> {
        if is_swarm {
            if !self.commands_were_received() {
                self.wait_for_advertised_commands(worker, input.abort_signal.as_ref()).await?;
            }
            if worker.removed.get() {
                return Err(worker.failure.get().unwrap_or_else(no_worker));
            }
            let offers_swarm = || self.commands.borrow().iter().any(|(name, _)| name.to_lowercase() == "swarm");
            if self.commands_were_received() && !offers_swarm() {
                return Ok(Prepared::Answer(render_swarm_unavailable_message(SwarmUnavailable::NotAdvertised, input.locale)));
            }
        }
        let unwrap_mention = self.should_unwrap_swarm_mention(worker, &input.text).await;
        let initialized = worker.initialized.get();
        let capabilities = initialized.as_ref().and_then(|initialized| initialized.pointer("/agentCapabilities/promptCapabilities"));
        let built = build_prompt(input, unwrap_mention, capabilities).await;
        let reply_suffix = built.oversized_media.then(|| {
            let limit = format!("{} MiB", MAX_TOTAL_INLINE_MEDIA_BYTES / 1024 / 1024);
            host_t!(input.locale.unwrap_or(Locale::En), "部分音频、PDF 或视频附件超过 {0} 的内联上限，已改为仅以文件路径提供。", limit)
        });
        if let Err(error) = self.apply_session_config(worker, config, is_plan_slash_command(&input.text)).await {
            // A new conversation's process is reachable by nobody once this message fails (the Host never
            // learned its session id), and after an unanswered write the session's model or mode is unknown
            // and may still change: either way the process is ended; a later message resumes the session.
            if worker.announce_session.get() || error.is(ACP_TIMEOUT) {
                let _ = self.close_worker(worker, Some(error.clone()), None).await;
            }
            return Err(error);
        }
        Ok(Prepared::Prompt { blocks: built.blocks, fallback: built.fallback_blocks, reply_suffix })
    }

    async fn wait_for_advertised_commands(&self, worker: &Rc<Worker>, signal: Option<&AbortSignal>) -> Res {
        if self.commands_were_received() || worker.is_gone() || self.commands_advertise_timeout_ms == 0 {
            return Ok(());
        }
        let stopped = async {
            match signal {
                Some(signal) => signal.cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            _ = stopped => Err(stopped_by_user()),
            _ = self.commands_received.promise() => Ok(()),
            _ = worker.gone.promise() => Ok(()),
            () = tokio::time::sleep(Duration::from_millis(self.commands_advertise_timeout_ms)) => Ok(()),
        }
    }

    #[allow(clippy::too_many_arguments, reason = "the second half of its only caller")]
    async fn run_turn(
        self: &Rc<Self>,
        worker: &Rc<Worker>,
        requested_session_id: &str,
        prompt: Vec<Value>,
        input: UserMessageInput,
        whole_turn_approval: bool,
        fallback: Option<Vec<Value>>,
        reply_suffix: Option<String>,
    ) -> Res<AdapterResponse> {
        let turn = Rc::new(Turn {
            whole_turn_approval,
            worker: worker.clone(),
            requested_session_id: requested_session_id.to_owned(),
            prompts: RefCell::default(),
            text: RefCell::default(),
            message_id: Field::default(),
            usage: Field::default(),
            tool_seen: Cell::new(false),
            saw_activity: Cell::new(false),
            steer_attempted: Cell::new(false),
            reply_suffix: Field::new(reply_suffix),
            inline_media_fallback_prompt: Field::new(fallback),
            abort_signal: input.abort_signal.clone(),
            last_plan_json: Field::default(),
            permission_tools: RefCell::default(),
            declined_at: Cell::new(None),
            compact: trim(&input.text) == "/compact",
            has_async_subagent: Cell::new(false),
            awaiting_reactive_wake: Cell::new(false),
            saw_step_since_usage: Cell::new(false),
            last_usage: Cell::new(None),
            locale: input.locale,
            on_progress: input.on_progress,
            on_engine_event: input.on_engine_event.clone(),
            on_approval_request: input.on_approval_request.filter(|_| !whole_turn_approval),
            approvals: AbortController::new(),
            events: Default::default(),
            stop_requested: Cell::new(false),
            stop_timer: Default::default(),
            total_timer: Default::default(),
            watchdog: RefCell::default(),
            watchdogs_started: Cell::new(0),
            abort_cleanup: RefCell::default(),
            timeouts_disabled: input.disable_runtime_timeout,
            done: Cell::new(false),
            result: Deferred::new(),
        });
        let result = turn.result.promise();
        // Whatever an idle wake-up already pushed is delivered before this
        // message takes the session over; agy streams the rest under it.
        self.flush_wake(worker);
        // A reused ACP process can carry diagnostics from a different request.
        // Keep startup output for the first turn and share the tail within a turn (steers).
        if worker.prompt_seq.get() > 0 {
            worker.stderr_tail.borrow_mut().clear();
        }
        worker.turn.set(Some(turn.clone()));
        worker.last_turn_handler.set(input.on_engine_event.clone());
        let session_id = worker.session_id.get();
        if let Some(command) = parse_swarm_command(&input.text).filter(|command| !command.task.is_empty()) {
            if let Some(session_id) = &session_id {
                self.note_ended_swarm(session_id, None, true);
            }
            worker.swarm_file_cache.take();
            let now = self.now();
            let state = AcpSwarmState {
                active: true,
                title: Some(head16(&command.task, 300).to_owned()),
                started_at: now,
                updated_at: now,
                baseline_members_sig: session_id.as_ref().and_then(|session_id| snapshot_swarm_members_file_sync(&self.brain_dir, session_id)),
                ..AcpSwarmState::default()
            };
            worker.swarm.replace(Some(Swarm { state, owner_turn: Some(turn.clone()) }));
            self.sync_swarm_ceiling_timer(worker);
        } else if worker.swarm_is_running() && input.on_engine_event.is_some() {
            if let Some(swarm) = &mut *worker.swarm.borrow_mut() {
                swarm.owner_turn = Some(turn.clone());
            }
            self.sync_swarm_ceiling_timer(worker);
        }
        if worker.announce_session.replace(false) {
            self.emit(&turn, EngineStreamEvent::Session { session_id });
        }
        self.arm_timers(&turn);
        if let Some(signal) = &input.abort_signal {
            let stop = {
                let (adapter, turn, source) = (self.clone(), turn.clone(), signal.clone());
                move || adapter.request_stop(&turn, app_stop_kill_options(Some(&source)))
            };
            if signal.is_aborted() {
                stop();
                return result.await;
            }
            turn.abort_cleanup.replace(Some(signal.on_abort(move |_| stop())));
        }
        self.send_prompt(&turn, prompt, None);
        result.await
    }

    /// One session/prompt of a turn. The newest outstanding prompt owns the turn's result.
    pub fn send_prompt(self: &Rc<Self>, turn: &Rc<Turn>, prompt: Vec<Value>, admission: Option<Deferred<Option<Admission>>>) -> Rc<PromptEntry> {
        let worker = &turn.worker;
        let steer = admission.is_some();
        if steer {
            turn.steer_attempted.set(true);
        }
        worker.prompt_seq.set(worker.prompt_seq.get() + 1);
        let entry = Rc::new(PromptEntry {
            seq: worker.prompt_seq.get(),
            settled: Cell::new(false),
            steer,
            admitted: Cell::new(false),
            outcome: RefCell::default(),
            admission: RefCell::new(admission),
        });
        turn.prompts.borrow_mut().push(entry.clone());
        turn.awaiting_reactive_wake.set(false);
        self.mark_turn_progress(worker, turn);
        let answer = worker.connection.request("session/prompt", json!({ "sessionId": worker.session_id.get(), "prompt": prompt }));
        let (adapter, turn, asked) = (self.clone(), turn.clone(), entry.clone());
        spawn(async move {
            let outcome = answer.await;
            adapter.prompt_settled(&turn, &asked, outcome);
        });
        entry
    }

    fn prompt_settled(self: &Rc<Self>, turn: &Rc<Turn>, entry: &Rc<PromptEntry>, outcome: PromptOutcome) {
        entry.settled.set(true);
        if let Ok(result) = &outcome {
            turn.saw_activity.set(true);
            let model = find_option(&turn.worker.config_options.borrow(), "model").and_then(|option| option.current_value.clone());
            turn.usage.set(add_usage(turn.usage.get(), usage_from_prompt(result, model.as_deref())));
        }
        let refused = outcome.as_ref().err().cloned();
        entry.outcome.replace(Some(outcome));
        // A refused steer never joined the run, even when its admission wait has
        // already ended; the prompt before it still owns the turn. A steer agy took
        // over owns the run: when it fails, that failure is the turn's outcome.
        if entry.steer && refused.is_some() && !entry.admitted.get() {
            turn.prompts.borrow_mut().retain(|candidate| !Rc::ptr_eq(candidate, entry));
        }
        let succeeded = refused.is_none();
        entry.admit(Some(refused.map_or(Admission::Admitted, Admission::Refused)));
        if succeeded {
            // agy returned this prompt because the next one took over the run.
            let next = turn.prompts.borrow().iter().find(|candidate| candidate.seq > entry.seq && !candidate.settled.get()).cloned();
            if let Some(next) = next {
                next.admitted.set(true);
                next.admit(Some(Admission::Admitted));
            }
        }
        self.finish_if_settled(turn);
    }

    /// A prompt that returns while a later one is outstanding was handed over
    /// (agy returns it at once with end_turn); the newest prompt decides the turn.
    fn finish_if_settled(self: &Rc<Self>, turn: &Rc<Turn>) {
        if turn.done.get() || turn.prompts.borrow().iter().any(|candidate| !candidate.settled.get()) {
            return;
        }
        let newest = turn.prompts.borrow().last().cloned();
        if let Some(newest) = newest {
            let outcome = newest.outcome.borrow().clone();
            if let Some(outcome) = outcome {
                self.finish_turn(turn, &newest, outcome);
            }
        }
    }

    fn finish_turn(self: &Rc<Self>, turn: &Rc<Turn>, entry: &Rc<PromptEntry>, outcome: PromptOutcome) {
        let has_text = turn.has_text();
        let result = match outcome {
            Ok(result) => result,
            Err(error) => {
                if let Some(error) = self.failed_prompt(turn, entry, &error, has_text) {
                    self.settle_turn(turn, Some(error), None);
                }
                return;
            }
        };
        let stop_reason = result.str_prop("stopReason").unwrap_or_default();
        let error = match stop_reason {
            "cancelled" if turn.stop_requested.get() => Some(stopped_by_user()),
            "cancelled" => Some(incomplete("Antigravity turn was cancelled: the answer is incomplete", Incomplete::INTERRUPTED)),
            "refusal" => Some(JsError::new("Antigravity refused to continue this request")),
            "max_tokens" | "max_turn_requests" => {
                Some(incomplete(format!("Antigravity stopped ({stop_reason}): the answer is incomplete"), Incomplete::INTERRUPTED))
            }
            _ => {
                let declined = turn.declined_at.get().filter(|at| trim(&turn.text.borrow()[*at..]).is_empty());
                if declined.is_some() {
                    // agy often ends the turn without more text once an action is declined.
                    // That is the owner's choice, not a failure: say so plainly, after any
                    // text the model wrote before the declined action.
                    let note = host_t!(turn.locale.unwrap_or(Locale::En), "已拒绝执行该操作，Antigravity 已停止本轮。");
                    let before = trim(&turn.text.borrow()).to_owned();
                    return self.settle_turn(turn, None, Some(if before.is_empty() { note } else { format!("{before}\n\n{note}") }));
                }
                if !has_text && turn.compact {
                    // agy 1.5.14 compacts and ends with end_turn and no text; the Host reports the compaction itself.
                    return self.settle_turn(turn, None, Some(String::new()));
                }
                let empty = "Antigravity completed without returning a response";
                match (has_text, turn.tool_seen.get()) {
                    (true, _) => None,
                    (false, true) => Some(incomplete(empty, Incomplete::INTERRUPTED)),
                    (false, false) => Some(JsError::new(empty)),
                }
            }
        };
        self.settle_turn(turn, error, None);
    }

    /// The error a failed prompt ends its turn with; `None` when it was sent
    /// again without its inline media.
    fn failed_prompt(self: &Rc<Self>, turn: &Rc<Turn>, entry: &Rc<PromptEntry>, raised: &JsError, has_text: bool) -> Option<JsError> {
        if turn.stop_requested.get() {
            return Some(stopped_by_user());
        }
        let worker = &turn.worker;
        let error = worker.stderr_tail.borrow().explain(JsError::new(raised.message()), "Antigravity");
        if turn.tool_seen.get() || has_text {
            return Some(incomplete(error.message(), Incomplete::INTERRUPTED));
        }
        let is_only_prompt = matches!(&turn.prompts.borrow()[..], [only] if Rc::ptr_eq(only, entry));
        let may_retry = turn.inline_media_fallback_prompt.is_some()
            && !turn.saw_activity.get()
            && !turn.steer_attempted.get()
            && is_only_prompt
            && !entry.steer
            && is_inline_media_rejection(raised);
        let Some(fallback) = may_retry.then(|| turn.inline_media_fallback_prompt.take()).flatten() else { return Some(error) };
        if turn.abort_signal.as_ref().is_some_and(AbortSignal::is_aborted) {
            return Some(stopped_by_user());
        }
        if self.destroyed.get() || worker.is_gone() {
            let ended = || if self.destroyed.get() { JsError::new("Adapter destroyed") } else { error };
            return Some(worker.failure.get().unwrap_or_else(ended));
        }
        let has_history_work = |id: &str| self.history_sessions.borrow().contains_key(id);
        if !worker.is_turn(turn) || has_history_work(&turn.requested_session_id) || worker.session_id.get().is_some_and(|id| has_history_work(&id)) {
            return Some(error);
        }
        turn.reply_suffix.set(Some(host_t!(turn.locale.unwrap_or(Locale::En), "部分附件未能直接内联读取，已改为仅以文件路径提供。")));
        turn.prompts.borrow_mut().clear();
        self.send_prompt(turn, fallback, None);
        None
    }

    pub fn settle_turn(&self, turn: &Rc<Turn>, error: Option<JsError>, reply: Option<String>) {
        if turn.done.replace(true) {
            return;
        }
        turn.inline_media_fallback_prompt.set(None);
        let usage = turn.usage.get();
        let error = error.map(|error| with_failed_turn_usage(error, usage.as_ref()));
        let worker = &turn.worker;
        if worker.is_turn(turn) {
            worker.turn.set(None);
        }
        if turn.stop_requested.get() {
            worker.stopped_message_id.set(turn.message_id.get());
        }
        for tool in worker.tools.borrow().values() {
            let mut tool = tool.borrow_mut();
            if tool.started_by(turn) && tool.status.is_open() {
                tool.background = true;
            }
        }
        self.clear_timers(turn);
        turn.abort_cleanup.take();
        turn.approvals.abort();
        let prompts = turn.prompts.borrow().clone();
        for entry in prompts {
            entry.admit(None);
        }
        worker.last_activity_at.set(self.now());
        self.sync_swarm_ceiling_timer(worker);
        let session_id = worker.session_id.get();
        let ending = match error {
            Some(error) if turn.stop_requested.get() => {
                // The native prompt has settled. A blocked progress sink cannot keep its Stop open.
                turn.result.reject(error);
                return;
            }
            Some(error) => Err(error),
            None => {
                let mut text = reply.unwrap_or_else(|| trim(&turn.text.borrow()).to_owned());
                if let Some(suffix) = turn.reply_suffix.get().filter(|suffix| !suffix.is_empty()) {
                    text = if text.is_empty() { suffix } else { format!("{text}\n\n{suffix}") };
                }
                self.emit(turn, EngineStreamEvent::Result(ResultEvent { text: text.clone(), session_id: session_id.clone(), foreground_task_ids: None }));
                Ok(AdapterResponse { text, session_id, usage, ..AdapterResponse::default() })
            }
        };
        let turn = turn.clone();
        spawn(async move {
            turn.events.idle().await;
            turn.result.settle(ending);
        });
    }

    pub fn request_stop(self: &Rc<Self>, turn: &Rc<Turn>, kill_options: Option<KillOptions>) {
        if turn.done.get() || turn.stop_requested.replace(true) {
            return;
        }
        turn.approvals.abort();
        let worker = &turn.worker;
        self.sync_swarm_from_files_sync(worker);
        let swarm_known_active = worker.swarm_is_running();
        if swarm_known_active {
            self.mark_swarm_ended(worker, SwarmEnd::Stopped, kill_options.is_some());
            self.clear_swarm_ceiling_timer(worker);
            worker.clear_wake();
        }
        if turn.prompts.borrow().is_empty() {
            self.settle_turn(turn, Some(stopped_by_user()), None);
            if swarm_known_active {
                self.close_worker(worker, Some(stopped_by_user()), kill_options);
            }
            return;
        }
        worker.connection.notify("session/cancel", json!({ "sessionId": worker.session_id.get() }));
        if swarm_known_active {
            // Closing the ACP session guarantees every background swarm worker ends instead of continuing to burn quota.
            self.close_worker(worker, Some(stopped_by_user()), kill_options);
            return;
        }
        {
            let (adapter, turn, kill_options) = (self.clone(), turn.clone(), kill_options.clone());
            spawn(async move { adapter.check_and_close_swarm_on_stop(&turn, kill_options).await });
        }
        let (adapter, stopped) = (self.clone(), turn.clone());
        turn.stop_timer.set(timer::set_timeout(self.cancel_grace_ms, move || {
            if !stopped.done.get() {
                // agy did not confirm the stop: closing the session ends its work.
                adapter.close_worker(&stopped.worker, Some(stopped_by_user()), kill_options);
            }
        }));
    }

    async fn check_and_close_swarm_on_stop(self: &Rc<Self>, turn: &Rc<Turn>, kill_options: Option<KillOptions>) {
        let worker = &turn.worker;
        let is_leaving = || worker.removed.get() || worker.closing.is_some();
        let Some(session_id) = worker.session_id.get().filter(|_| !is_leaving() && !worker.swarm_has_ended()) else { return };
        let files = read_swarm_board_files(&self.brain_dir, &session_id, worker.started_at).await;
        let files = self.sync_swarm_from_file_result(worker, Rc::new(files));
        if !files.active || is_leaving() || !turn.stop_requested.get() {
            return;
        }
        self.note_ended_swarm(&session_id, Some(SwarmEnd::Stopped), kill_options.is_some());
        let now = self.now();
        let state = AcpSwarmState {
            stopped_by_user: true,
            title: files.title.clone().filter(|title| !title.is_empty()),
            started_at: now,
            updated_at: now,
            ..AcpSwarmState::default()
        };
        worker.swarm.replace(Some(Swarm { state, owner_turn: None }));
        self.clear_swarm_ceiling_timer(worker);
        worker.clear_wake();
        let _ = self.close_worker(worker, Some(stopped_by_user()), kill_options).await;
    }

    fn arm_timers(self: &Rc<Self>, turn: &Rc<Turn>) {
        if turn.timeouts_disabled {
            return;
        }
        if let Some(limit) = self.turn_timeout_ms {
            let (adapter, late) = (self.clone(), turn.clone());
            turn.total_timer.set(timer::set_timeout(limit, move || adapter.on_total_timeout(&late, limit)));
        }
        self.sync_turn_watchdog(turn, true);
    }

    /// Hard total turn ceiling when explicitly configured; never re-armed indefinitely.
    fn on_total_timeout(self: &Rc<Self>, turn: &Rc<Turn>, limit: u64) {
        let worker = &turn.worker;
        if turn.done.get() || turn.stop_requested.get() || worker.removed.get() {
            return;
        }
        if worker.swarm_is_running() {
            self.mark_swarm_ended(worker, SwarmEnd::Timeout, true);
            self.clear_swarm_ceiling_timer(worker);
        }
        let error = JsError::new(format!("Antigravity ACP turn timed out after {} minutes", timeout_minutes(limit)));
        self.close_worker(worker, Some(error), None);
    }

    /// Select the foreground or silent-wait budget. Only verified progress or
    /// entering a different wait state starts a new countdown. User decisions
    /// pause both watchdogs. The wall-clock and swarm ceilings are independent.
    pub fn sync_turn_watchdog(&self, turn: &Rc<Turn>, restart: bool) {
        let worker = &turn.worker;
        let paused = turn.done.get() || turn.stop_requested.get() || turn.timeouts_disabled || worker.pending_permissions.get() > 0;
        let Some(inactivity) = self.inactivity_timeout_ms.filter(|_| !paused) else {
            turn.watchdog.take();
            return;
        };
        let (kind, timeout_ms) = if has_silent_long_running_wait(turn) {
            (WaitKind::SilentWait, ANTIGRAVITY_ACP_SILENT_WAIT_TIMEOUT_MS)
        } else {
            (WaitKind::Foreground, inactivity)
        };
        let mut current = turn.watchdog.borrow_mut();
        let known = current.as_mut().filter(|watchdog| watchdog.kind == kind);
        if known.is_some() && !restart {
            return;
        }
        let generation = turn.watchdogs_started.get() + 1;
        turn.watchdogs_started.set(generation);
        let due = Instant::now() + Duration::from_millis(timeout_ms);
        match known.filter(|watchdog| watchdog.timer.is_some()) {
            Some(watchdog) => (watchdog.due, watchdog.generation) = (due, generation),
            None => {
                let timer = Some(self.watchdog_timer(turn, timeout_ms));
                drop(current.replace(TurnWatchdog { kind, timeout_ms, due, generation, timer }));
            }
        }
    }

    fn watchdog_timer(&self, turn: &Rc<Turn>, wait_ms: u64) -> timer::Timer {
        let (adapter, turn) = (self.this(), turn.clone());
        timer::set_timeout(wait_ms, move || {
            let mut current = turn.watchdog.borrow_mut();
            let Some(watchdog) = &mut *current else { return };
            // This timer is over; progress since it started has moved the end.
            let ended = watchdog.timer.take();
            let rest = watchdog.due.saturating_duration_since(Instant::now());
            if rest.is_zero() {
                let (generation, kind, timeout_ms) = (watchdog.generation, watchdog.kind, watchdog.timeout_ms);
                // The check reads the watchdog itself, at once.
                drop(current);
                let (adapter, turn) = (adapter.clone(), turn.clone());
                spawn(async move { adapter.on_turn_watchdog(&turn, generation, kind, timeout_ms).await });
                return;
            } else {
                watchdog.timer = Some(adapter.watchdog_timer(&turn, rest.as_millis() as u64 + 1));
            }
            drop(current);
            drop(ended);
        })
    }

    async fn on_turn_watchdog(self: &Rc<Self>, turn: &Rc<Turn>, generation: u64, kind: WaitKind, timeout_ms: u64) {
        let worker = &turn.worker;
        let is_current = || {
            !turn.done.get()
                && !turn.stop_requested.get()
                && !worker.removed.get()
                && !worker.closing.is_some()
                && worker.is_turn(turn)
                && turn.watchdog.borrow().as_ref().is_some_and(|watchdog| watchdog.generation == generation)
        };
        if !is_current() {
            return;
        }
        let swarm_working = self.has_genuinely_active_swarm_within_cap(worker).await;
        // The swarm read can overlap verified progress, an approval, or Stop.
        if !is_current() {
            return;
        }
        if swarm_working {
            return self.sync_turn_watchdog(turn, true);
        }
        if worker.swarm_is_running() {
            let exceeded_swarm_cap = self.expired_swarm(worker, self.now()).is_some();
            self.mark_swarm_ended(worker, SwarmEnd::Timeout, true);
            self.clear_swarm_ceiling_timer(worker);
            if exceeded_swarm_cap {
                let error = JsError::new(format!("Antigravity ACP swarm timed out after {} minutes", timeout_minutes(self.swarm_max_duration_ms)));
                self.close_worker(worker, Some(error), None);
                return;
            }
        }
        let detail = if kind == WaitKind::SilentWait { " without progress during background or delegated work" } else { "" };
        let error = JsError::new(format!("Antigravity ACP turn became inactive after {} minutes{detail}", timeout_minutes(timeout_ms)));
        self.close_worker(worker, Some(error), None);
    }

    fn clear_timers(&self, turn: &Turn) {
        turn.watchdog.take();
        turn.total_timer.clear();
        turn.stop_timer.clear();
    }

    pub fn mark_turn_progress(&self, worker: &Rc<Worker>, turn: &Rc<Turn>) {
        worker.last_activity_at.set(self.now());
        if worker.is_turn(turn) && !turn.done.get() {
            self.sync_turn_watchdog(turn, true);
        }
    }

    pub fn emit(&self, turn: &Turn, event: EngineStreamEvent) {
        if let Some(handler) = &turn.on_engine_event {
            turn.events.push(handler, event);
        }
    }
}

/// The longer quiet window is for this turn's own delegated work.
fn has_silent_long_running_wait(turn: &Rc<Turn>) -> bool {
    let mut has_foreground_tool = false;
    for tool in turn.worker.tools.borrow().values() {
        let tool = tool.borrow();
        if !tool.status.is_open() || !tool.started_by(turn) {
            continue;
        }
        if tool.background || is_silent_long_running(tool.shown_name()) {
            return true;
        }
        has_foreground_tool = true;
    }
    !has_foreground_tool && turn.has_async_subagent.get() && turn.awaiting_reactive_wake.get()
}

async fn approve_whole_turn(input: &UserMessageInput, workspace: &str) -> Res {
    let Some(ask) = &input.on_approval_request else { bail!("Antigravity normal mode requires a whole-turn approval handler") };
    let request = ApprovalRequest {
        engine: Engine::Antigravity,
        tool_name: "Antigravity full-auto turn (grants the WHOLE turn, not one command)".to_owned(),
        tool_input: json!({ "prompt": input.text }),
        worker_name: None,
        cwd: Some(workspace.to_owned()),
        session_id: None,
        abort_signal: input.abort_signal.clone(),
        permission_suggestions: None,
        approval_scopes: Some(ApprovalScopes { once: Some("turn"), session: None }),
        supports_answer_progress: false,
    };
    let decision = match &input.abort_signal {
        Some(signal) => race_abort(|| Promise::start(ask(request)), signal, || ApprovalDecision::Deny).await?,
        None => ask(request).await?,
    };
    if input.abort_signal.as_ref().is_some_and(AbortSignal::is_aborted) {
        return Err(stopped_by_user());
    }
    if !matches!(decision, ApprovalDecision::Allow { .. }) {
        bail!("Antigravity turn was denied by the user");
    }
    Ok(())
}
