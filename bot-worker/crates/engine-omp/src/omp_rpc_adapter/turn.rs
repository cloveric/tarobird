//! One message turn from its prompt to its answer.
use std::cell::RefCell;
use std::time::Duration;

use tb_engine_api::{AdapterResponse, EngineStreamEvent, HistoryAnchor, HistoryBoundary, SteerInput, TextEvent, UserMessageInput, errors};
use tb_engine_kit::engine_timeouts::format_timeout_minutes;
use tb_engine_kit::turn_instructions::prepend_private_turn_instructions;
use tb_js::json::ValueExt;
use tb_js::timer::set_timeout;
use tb_js::{JsError, Res, Value, obj, re};
use tb_locale::host_t;
use tokio::time::Instant;

use super::goals::settle_watcher;
use super::types::{ActiveOmpTurn, HistoryInput, PendingSteer, PromptResult, UserEvent, Worker, drop_pending_steers};
use super::wire::{BranchEntry, Entries, PriorEntries, extract_message_text, is_deep_strict_equal, prepare_attachments};
use super::worker::HeldWorker;
use super::*;
use crate::omp_rpc_client::{OMP_RPC_COMMAND_ERROR, OmpRpcErrorDetails, omp_rpc_command_error};
use tb_engine_pi::pi_native_commands::{is_pi_compaction_noop, pi_compaction_noop_text};
use tb_engine_pi::pi_rpc_protocol::parse_pi_slash_command;
use tb_engine_pi::pi_turn_mapper::pi_skipped_images_notice;

const HISTORY_READ_MS: u64 = 1500;

/// The appended part of the active branch, when it still continues the
/// history the turn started from.
fn appended_history_entries<'a>(history: &HistoryInput, branch: &'a [BranchEntry]) -> Option<&'a [BranchEntry]> {
    let appended = match &history.previous_leaf {
        Some(leaf) => &branch[branch.iter().position(|entry| entry.id == *leaf)? + 1..],
        None => branch,
    };
    (!appended.iter().any(|entry| history.prior.contains(&entry.id))).then_some(appended)
}

/// The history entry of this turn's prompt.
fn match_history_input<'a>(history: Option<&HistoryInput>, branch: &'a [BranchEntry]) -> Option<&'a str> {
    let history = history?;
    let UserEvent::Seen(event) = history.user_event.borrow().clone() else { return None };
    let is_event = |entry: &BranchEntry| entry.message().is_some_and(|message| is_deep_strict_equal(message, &event.message));
    let mut users = appended_history_entries(history, branch)?.iter().filter(|entry| entry.is_user_message());
    // Confirm the first new user input and rule out a second entry that the
    // same native event could describe.
    let main = users.next().filter(|main| is_event(main))?;
    (!users.any(is_event)).then_some(main.id.as_str())
}

impl OmpRpcAdapter {
    /// For frames that count as progress of whatever turn is running.
    pub(super) fn note_turn_activity(&self, worker: &Worker) {
        if let Some(turn) = worker.active_turn() {
            self.note_activity(worker, &turn);
        }
    }

    pub(super) fn note_activity(&self, worker: &Worker, turn: &Rc<ActiveOmpTurn>) {
        worker.touch();
        let Some(limit) = self.0.inactivity_timeout_ms.filter(|_| !turn.input.disable_runtime_timeout && !turn.is_over()) else {
            turn.inactivity.deadline.set(None);
            return;
        };
        turn.inactivity.deadline.set(Some(Instant::now() + Duration::from_millis(limit)));
        if turn.inactivity.timer.borrow().is_none() {
            self.arm_inactivity(worker, turn, limit);
        }
    }

    fn arm_inactivity(&self, worker: &Worker, turn: &Rc<ActiveOmpTurn>, wait_ms: u64) {
        let (adapter, watched, active) = (self.clone(), worker.clone(), turn.clone());
        let timer = set_timeout(wait_ms, move || {
            drop(active.inactivity.timer.take());
            adapter.on_inactivity_timer(&watched, &active);
        });
        *turn.inactivity.timer.borrow_mut() = Some(timer);
    }

    fn on_inactivity_timer(&self, worker: &Worker, turn: &Rc<ActiveOmpTurn>) {
        let Some(deadline) = turn.inactivity.deadline.get().filter(|_| !turn.is_over()) else { return };
        let left = deadline.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            // At least a millisecond, or a timer that fires early would spin.
            return self.arm_inactivity(worker, turn, (left.as_micros().div_ceil(1000) as u64).max(1));
        }
        if turn.human_waits.get() > 0 {
            return self.note_activity(worker, turn);
        }
        let operation = if turn.manual_compaction { "omp compaction" } else { "omp turn" };
        let limit = format_timeout_minutes(self.0.inactivity_timeout_ms.unwrap_or_default());
        *turn.timed_out.borrow_mut() = Some(format!("{operation} became inactive after {limit}"));
        self.abort_active_turn(worker, turn);
    }

    /// OMP may adopt a steering message without announcing it. The finished
    /// transcript is the proof.
    fn reconcile_steers_from_history(&self, turn: &ActiveOmpTurn, branch: &[BranchEntry]) {
        let Some(history) = &turn.history_input else { return };
        let steers = turn.pending_steers.borrow().clone();
        if !steers.iter().any(|steer| steer.confirmed.get() && !steer.settled.get()) {
            return;
        }
        let Some(appended) = appended_history_entries(history, branch) else { return };
        let text_of = |entry: &BranchEntry| trim(&entry.message().map(extract_message_text).unwrap_or_default()).to_owned();
        let mut users = appended.iter().filter(|entry| entry.is_user_message());
        if users.next().is_none_or(|prompt| text_of(prompt) != trim(&turn.prompt_text)) {
            return;
        }
        let mut available: HashMap<String, usize> = HashMap::new();
        for text in users.map(text_of).filter(|text| !text.is_empty()) {
            *available.entry(text).or_default() += 1;
        }
        let mut consume = |text: &str| match available.get_mut(trim(text)).filter(|count| **count > 0) {
            Some(count) => {
                *count -= 1;
                true
            }
            None => false,
        };
        // A streamed adoption and its durable entry are the same evidence.
        for steer in steers.iter().filter(|steer| steer.applied_from_stream.get()) {
            consume(&steer.text);
        }
        for steer in &steers {
            if !steer.settled.get() && steer.confirmed.get() && consume(&steer.text) {
                steer.applied(false);
            }
        }
    }

    pub(super) fn abort_active_turn(&self, worker: &Worker, turn: &Rc<ActiveOmpTurn>) {
        if turn.settled.get() || turn.aborting.replace(true) {
            return;
        }
        turn.clear_timers();
        turn.abort_scope.abort();
        drop_pending_steers(&turn.pending_steers, "stopped", None);
        let (owner, target, aborted) = (turn.clone(), worker.clone(), worker.client.abort_and_restore_queue());
        tb_js::spawn(async move {
            if let Err(error) = aborted.await
                && error.is(OMP_RPC_COMMAND_ERROR)
                && !owner.settled.get()
                && !owner.finalizing.get()
                && target.active_turn().is_some_and(|turn| Rc::ptr_eq(&turn, &owner))
                && target.client.alive()
            {
                let _ = target.client.abort().await;
            }
        });
        let (adapter, stopping, active) = (self.clone(), worker.clone(), turn.clone());
        let grace = self.0.options.cancel_grace_ms.unwrap_or(DEFAULT_CANCEL_GRACE_MS);
        *turn.cancel_timer.borrow_mut() = Some(set_timeout(grace, move || adapter.on_cancel_grace_over(&stopping, &active)));
    }

    fn on_cancel_grace_over(&self, worker: &Worker, turn: &Rc<ActiveOmpTurn>) {
        if turn.settled.get() {
            return;
        }
        let error = interrupted_turn_error(turn);
        if turn.manual_compaction {
            drop(self.close_worker(worker, Some(error), true));
            return;
        }
        turn.settled.set(true);
        worker.release_turn(turn);
        worker.client.terminate();
        turn.reject(errors::with_failed_turn_usage(error, turn.usage.borrow().as_ref()));
    }

    pub(super) async fn run_user_message(self, session_id: String, input: UserMessageInput) -> Res<AdapterResponse> {
        let mut held = HeldWorker(None);
        let signal = input.abort_signal.clone();
        let signal = signal.as_ref();
        self.assert_not_destroyed()?;
        throw_if_aborted(signal)?;
        let runtime = self.load_runtime_config(input.engine_override.as_ref()).await?;
        if let Some(captured) = &input.on_turn_config_captured {
            captured();
        }
        self.assert_not_destroyed()?;
        throw_if_aborted(signal)?;

        // Check authorized owner-typed slash commands (never from Bot messages, cron, or turns with files).
        let authored = if input.files.is_empty() { trim(input.authored_text.as_deref().unwrap_or_default()).to_owned() } else { String::new() };
        let slash_command = parse_pi_slash_command(&authored);
        let native_speed = [
            ("fast", re!(r"^\/fast(?:[\s:]([\s\S]*))?$", "i")),
            ("ultrafast", re!(r"^\/ultrafast(?:[\s:]([\s\S]*))?$", "i")),
            ("slow", re!(r"^\/slow(?:[\s:]([\s\S]*))?$", "i")),
        ]
        .into_iter()
        .find_map(|(command, pattern)| Some((command, trim(pattern.exec(&authored)?.at(1)).to_owned())));

        let compact = slash_command.filter(|(name, _)| name.eq_ignore_ascii_case("compact"));
        // Do not retire the process for a different set of folders mid-change.
        self.assert_goal_allows_message(&session_id, compact.is_some())?;
        let workspace = input.workspace_override.as_deref();
        let worker = if native_speed.is_some() {
            let worker = self.ensure_worker_for_existing_session(&session_id, workspace, signal).await?;
            if let Some(worker) = &worker {
                worker.message_turns.set(worker.message_turns.get() + 1);
                held.0 = Some(worker.clone());
            }
            worker
        } else {
            let worker =
                self.get_or_start_worker(&session_id, workspace, signal, input.conversation_key.as_deref(), Some(&input.extra_workspaces), None).await?;
            held.0 = Some(worker.clone());
            Some(worker)
        };
        throw_if_aborted(signal)?;
        self.assert_not_destroyed()?;
        let say = |text: String| Ok(AdapterResponse { session_id: Some(session_id.clone()), text, ..AdapterResponse::default() });
        let Some(worker) = worker else { return say(host_t!(input.locale, "请先在当前对话发送一条消息，再使用 OMP Fast Mode。")) };
        self.assert_open(&worker)?;
        let assert_free = || {
            self.assert_goal_allows_message(&session_id, compact.is_some())?;
            if worker.active_turn.borrow().is_some() { Err(JsError::new(OMP_TURN_IN_FLIGHT)) } else { Ok(()) }
        };
        assert_free()?;

        self.sync_config_to_worker(&worker, &runtime).await?;
        self.assert_usable(&worker, signal)?;
        let host_tools = self.sync_host_tools(&worker, &session_id, input.app_platform_tools.as_ref()).await?;
        self.assert_usable(&worker, signal)?;
        let host_tools_registered = host_tools.is_some();
        self.apply_gate(&worker, runtime.gate, host_tools.unwrap_or_default()).await?;
        self.assert_usable(&worker, signal)?;

        if let Some((_, arguments)) = compact {
            assert_free()?;
            let instructions = Some(arguments).filter(|text| !text.is_empty()).map(str::to_owned);
            return self.run_compact_turn(&worker, session_id, input, instructions).await;
        }
        if let Some((command, _)) = &native_speed {
            // The global menu cache cannot prove what this bound worker exposes.
            let answer = worker.client.get_available_commands(None).await?;
            throw_if_aborted(signal)?;
            self.assert_open(&worker)?;
            let commands = answer.arr_prop("commands");
            worker.set_builtin_commands(commands);
            let is_native = |entry: &Value| entry.str_prop("name") == Some(command) && entry.str_prop("source") == Some("builtin");
            if !commands.into_iter().flatten().any(is_native) {
                return say(host_t!(input.locale, "当前 OMP 会话未提供 Fast Mode 命令。"));
            }
        }
        // A first /plan can race command discovery. Only the bound worker's
        // built-in is evidence here, never an extension or another session's menu.
        let is_plan = slash_command.is_some_and(|(name, _)| name.to_lowercase() == "plan");
        if is_plan && worker.builtin_commands.borrow().is_none() {
            let discovery = worker.startup_commands.borrow().clone();
            if let Some(discovery) = discovery {
                until_aborted(discovery, signal).await?;
                throw_if_aborted(signal)?;
                self.assert_open(&worker)?;
                assert_free()?;
            }
        }
        let mut is_authorized_slash = native_speed.is_some()
            || match slash_command {
                Some(_) if is_plan => worker.has_builtin_command("plan") == Some(true),
                Some((name, _)) => self.is_advertised_command(name),
                None => false,
            };
        if let Some((name, _)) = slash_command
            && !is_authorized_slash
            && !is_plan
        {
            // The menu can be older than the command, and a person's own command goes before one of the terminal.
            if let Ok(answer) = worker.client.get_available_commands(None).await {
                self.update_advertised_commands(answer.arr_prop("commands"));
            }
            is_authorized_slash = self.is_advertised_command(name);
            let needs_terminal = !is_authorized_slash && self.needs_terminal(&worker, name).await;
            throw_if_aborted(signal)?;
            self.assert_open(&worker)?;
            if needs_terminal {
                return say(host_t!(input.locale, "/{0} 只在 OMP 自己的终端里有效，这里没有执行任何操作。", name));
            }
            assert_free()?;
        }

        let state = worker.state();
        let model_inputs = state.prop("model").and_then(|model| model.arr_prop("input"));
        let accepts_images = model_inputs.is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("image")));
        let attachments = prepare_attachments(&input.files, accepts_images).await;
        self.assert_usable(&worker, signal)?;

        if let Some(emit) = &input.on_engine_event
            && let Some(notice) = pi_skipped_images_notice(&attachments.skipped_images, input.locale)
        {
            let text = format!("[omp] {notice}");
            emit(EngineStreamEvent::AssistantText(TextEvent { text, delta: false, session_id: Some(session_id.clone()) })).await?;
        }
        self.assert_open(&worker)?;

        let prompt_text = match &native_speed {
            // Send authorized omp slash command bare so omp dispatches it instead of reading private instructions prefix.
            // Use the builtin's canonical spelling and separator so an invocation
            // cannot fall through to model input as unrecognized prose.
            Some((command, arguments)) if arguments.is_empty() => format!("/{command}"),
            Some((command, arguments)) => format!("/{command} {arguments}"),
            None if is_authorized_slash => authored.clone(),
            None => plain_prompt(&input, &attachments.extra_files, host_tools_registered),
        };

        // Take the history boundary before sending the prompt. OMP can append
        // assistant entries before a read issued from message_start is answered.
        let history_input = if is_authorized_slash { None } else { self.read_history_input(&worker).await };
        self.assert_usable(&worker, signal)?;
        assert_free()?;

        let prompt_id = worker.client.next_id("prompt");
        let turn = Rc::new(ActiveOmpTurn {
            prompt_id: Some(prompt_id.clone()),
            prompt_text,
            native_speed_command: native_speed.is_some(),
            history_input,
            ..ActiveOmpTurn::new(input)
        });
        *worker.active_turn.borrow_mut() = Some(turn.clone());
        self.note_activity(&worker, &turn);
        if is_aborted(signal) {
            self.abort_active_turn(&worker, &turn);
        } else {
            self.stop_with_signal(&worker, &turn);
            let behavior = worker.unsettled_watcher().map(|_| "steer");
            let answer = worker.client.prompt(&turn.prompt_text, attachments.images, behavior, Some(prompt_id));
            tb_js::spawn(self.clone().on_prompt_answer(worker.clone(), turn.clone(), session_id, answer));
        }
        turn.done.promise().await
    }

    fn stop_with_signal(&self, worker: &Worker, turn: &Rc<ActiveOmpTurn>) {
        let Some(signal) = &turn.input.abort_signal else { return };
        let (adapter, active, target) = (self.clone(), turn.clone(), worker.clone());
        let listener = signal.on_abort(move |_| adapter.abort_active_turn(&target, &active));
        *turn.abort_listener.borrow_mut() = Some(listener);
    }

    async fn read_history_input(&self, worker: &Worker) -> Option<HistoryInput> {
        let answer = worker.client.command(obj! { "type": "get_entries" }, Some(HISTORY_READ_MS)).await.ok()?;
        let before = Entries::read(answer.data?).ok().filter(Entries::has_list)?;
        if !before.is_empty_history() && before.active_branch().is_empty() {
            return None;
        }
        Some(HistoryInput {
            previous_leaf: before.leaf_id().map(str::to_owned),
            // The earlier records only contribute branch structure and IDs.
            prior: PriorEntries::read(before.list()),
            user_event: RefCell::default(),
        })
    }

    async fn on_prompt_answer(self, worker: Worker, turn: Rc<ActiveOmpTurn>, session_id: String, answer: Promise<crate::omp_rpc_client::OmpAnswer>) {
        match answer.await {
            Ok(answer) => {
                let invoked = answer.data.as_ref().and_then(|data| data.bool_prop("agentInvoked"));
                // Synchronous local slash command completed without invoking agent.
                if invoked == Some(false) && !turn.settled.get() && !turn.finalizing.get() {
                    turn.settled.set(true);
                    drop_pending_steers(&turn.pending_steers, "not_started", None);
                    worker.release_turn(&turn);
                    worker.touch();
                    let text = self.present_command_output(&turn.joined_command_output());
                    if turn.native_speed_command && worker.is_live() {
                        self.sync_observed_speed_after_command(&worker, &text, turn.input.conversation_key.as_deref()).await;
                    }
                    turn.resolve(AdapterResponse { session_id: Some(session_id), text, ..AdapterResponse::default() });
                    return;
                }
                self.maybe_complete_turn(&worker, &turn);
            }
            Err(error) => {
                if !turn.settled.get() && !turn.finalizing.get() {
                    turn.settled.set(true);
                    drop_pending_steers(&turn.pending_steers, "turn_failed", None);
                    worker.release_turn(&turn);
                    turn.reject(errors::with_failed_turn_usage(error, turn.usage.borrow().as_ref()));
                }
            }
        }
    }

    async fn run_compact_turn(&self, worker: &Worker, session_id: String, input: UserMessageInput, instructions: Option<String>) -> Res<AdapterResponse> {
        throw_if_aborted(input.abort_signal.as_ref())?;
        if worker.active_turn.borrow().is_some() {
            return Err(JsError::new(OMP_TURN_IN_FLIGHT));
        }
        let turn = Rc::new(ActiveOmpTurn { manual_compaction: true, ..ActiveOmpTurn::new(input) });
        *worker.active_turn.borrow_mut() = Some(turn.clone());
        self.note_activity(worker, &turn);
        self.stop_with_signal(worker, &turn);

        let compacted = worker.client.compact(instructions.as_deref());
        let result = tokio::select! {
            biased;
            stopped = turn.done.promise() => stopped,
            answer = compacted => {
                if turn.settled.get() {
                    turn.done.promise().await
                } else if turn.aborting.get() {
                    // A cancelled compact may still emit unscoped frames after its RPC reply.
                    // Reopen the persisted session on a new worker before accepting another turn.
                    drop(self.close_worker(worker, Some(interrupted_turn_error(&turn)), true));
                    turn.done.promise().await
                } else {
                    self.compact_result(&turn, &session_id, answer)
                }
            }
        };
        if result.is_err()
            && let Some(compaction) = turn.compaction.borrow().clone()
        {
            let duration_ms = (tb_js::time::now_ms() - compaction.started_at).max(0) as f64;
            emit_compaction(&turn, compaction.id, "failed", Some(duration_ms), &session_id);
        }
        drop(turn.abort_listener.take());
        turn.clear_timers();
        turn.settled.set(true);
        worker.release_turn(&turn);
        worker.touch();
        result
    }

    fn compact_result(&self, turn: &ActiveOmpTurn, session_id: &str, answer: Res<Rc<Value>>) -> Res<AdapterResponse> {
        let locale = turn.input.locale;
        let text = match answer {
            Ok(result) => {
                let output = turn.joined_command_output();
                let output = if output.is_empty() { trim(result.str_prop("summary").unwrap_or_default()).to_owned() } else { output };
                match output.as_str() {
                    "" if locale == Some(Locale::Zh) => "上下文已压缩。".to_owned(),
                    "" => "Context compacted.".to_owned(),
                    output => self.present_command_output(output),
                }
            }
            Err(error) => {
                let is_compact = error.is(OMP_RPC_COMMAND_ERROR) && error.get_str("command").as_deref() == Some("compact");
                if !is_compact || !is_pi_compaction_noop(error.message()) {
                    return Err(error);
                }
                let running = turn.compaction.take();
                if let Some(compaction) = running {
                    emit_compaction(turn, compaction.id, "skipped", None, session_id);
                }
                pi_compaction_noop_text(error.message(), locale)
            }
        };
        Ok(AdapterResponse { session_id: Some(session_id.to_owned()), text, ..AdapterResponse::default() })
    }

    /// Native CodexAdapter mid-turn steering (aligned with Codex, Claude, and Pi).
    pub(super) async fn steer_turn(self, session_id: String, input: SteerInput) -> Res<bool> {
        let reject = |reason: &'static str| if input.throw_on_error { Err(errors::steering_rejected(reason)) } else { Ok(false) };
        if self.0.destroyed.get() {
            return reject("stale");
        }
        let running = self.live_worker(&session_id).and_then(|worker| Some((worker.active_turn().filter(|turn| !turn.is_over())?, worker)));
        let Some((turn, worker)) = running else { return reject("stale") };
        // Manual compact has no prompt owner. OMP could start a separate run after the RPC
        // completes, too late for this turn to deliver its answer or handle its approvals.
        if turn.manual_compaction || turn.session_publication.borrow().is_none() {
            return reject("not_ready");
        }
        let text = trim(&input.text);
        if text.is_empty() {
            return reject("not_ready");
        }

        if let Some(history) = &turn.history_input
            && matches!(*history.user_event.borrow(), UserEvent::NotSeen)
            && trim(&turn.prompt_text) == text
        {
            *history.user_event.borrow_mut() = UserEvent::Unclear;
        }
        if !input.media.is_empty() && !worker.model_accepts_images() {
            return reject("unsupported");
        }
        let ended = || if turn.aborting.get() { Some("stopped") } else { turn.settled.get().then_some("not_started") };
        send_steer(&worker, &turn.pending_steers, ended, input).await
    }

    /// Steers the run that OMP does for the session's goal.
    pub(super) async fn steer_goal(self, session_id: String, input: SteerInput) -> Res<bool> {
        let reject = |reason: &'static str| if input.throw_on_error { Err(errors::steering_rejected(reason)) } else { Ok(false) };
        let running = self.live_worker(&session_id).and_then(|worker| Some((worker.steerable_goal()?, worker)));
        let Some((watcher, worker)) = running else { return reject("stale") };
        if trim(&input.text).is_empty() {
            return reject("not_ready");
        }
        if !input.media.is_empty() && !worker.model_accepts_images() {
            return reject("unsupported");
        }
        send_steer(&worker, &watcher.pending_steers, || watcher.settled.get().then_some("not_started"), input).await
    }

    /// Queue 1: Steer an active OMP turn natively.
    pub async fn steer_session(&self, session_id: &str, message: &str) -> Res {
        self.active_session(session_id)?.client.steer(message, Vec::new(), None).await
    }

    /// Queue 2: Enqueue a follow-up message natively into OMP's follow-up queue.
    pub async fn follow_up_session(&self, session_id: &str, message: &str) -> Res {
        self.active_session(session_id)?.client.follow_up(message, Vec::new(), None).await
    }

    fn active_session(&self, session_id: &str) -> Res<Worker> {
        self.live_worker(session_id).ok_or_else(|| JsError::new("omp session is not active"))
    }

    pub(super) fn handle_prompt_result(&self, worker: &Worker, frame: &Value) {
        let Some(turn) = worker.active_turn() else { return };
        let Some(prompt_id) = turn.prompt_id.as_deref().filter(|_| !turn.settled.get() && !turn.finalizing.get()) else { return };
        if frame.prop("id").is_some_and(|id| id.truthy() && id.as_str() != Some(prompt_id)) {
            return;
        }
        *turn.prompt_result.borrow_mut() = Some(Rc::new(PromptResult(frame.clone())));
        self.maybe_complete_turn(worker, &turn);
    }

    pub(super) fn handle_session_settled(&self, worker: &Worker) {
        settle_watcher(worker);
        let Some(turn) = worker.active_turn() else { return };
        let result = turn.prompt_result.borrow().clone();
        if let Some(result) = result {
            self.finalize_turn(worker, &turn, &result);
        }
    }

    fn maybe_complete_turn(&self, worker: &Worker, turn: &Rc<ActiveOmpTurn>) {
        let result = turn.prompt_result.borrow().clone();
        if let Some(result) = result.filter(|result| result.session_settled() || matches!(result.status(), "aborted" | "error")) {
            self.finalize_turn(worker, turn, &result);
        }
    }

    fn finalize_turn(&self, worker: &Worker, turn: &Rc<ActiveOmpTurn>, result: &PromptResult) {
        if turn.settled.get() || turn.finalizing.replace(true) {
            return;
        }
        turn.clear_timers();
        turn.abort_scope.abort();
        // A command that omp answers itself and that resets the session (/fresh) comes back as aborted, although nobody stopped it.
        let answered_by_command = !turn.aborting.get() && turn.session_publication.borrow().is_none() && !turn.command_outputs.borrow().is_empty();
        let failure = match result.status() {
            "aborted" if !answered_by_command => Some(("stopped", interrupted_turn_error(turn))),
            "error" => {
                let error = result.0.prop("error");
                let message = error.and_then(|error| error.str_prop("message")).filter(|message| !message.is_empty()).unwrap_or("omp turn failed");
                let code = error.and_then(|error| error.str_prop("code"));
                Some(("turn_failed", omp_rpc_command_error("prompt", message, code, OmpRpcErrorDetails::read(error))))
            }
            _ => None,
        };
        if let Some((reason, error)) = failure {
            drop_pending_steers(&turn.pending_steers, reason, None);
            turn.settled.set(true);
            worker.release_turn(turn);
            worker.touch();
            turn.reject(errors::with_failed_turn_usage(error, turn.usage.borrow().as_ref()));
            return;
        }

        let last_or = |last: &RefCell<Option<String>>, streamed: &RefCell<String>| {
            last.borrow().clone().filter(|text| !text.is_empty()).unwrap_or_else(|| streamed.borrow().clone())
        };
        let split = turn.had_live_split.get();
        let answer = if split { last_or(&turn.segment_final_text, &turn.segment_text) } else { last_or(&turn.final_text, &turn.text) };
        let answer = trim(&answer);
        // Untrimmed text decides which one is shown, as long as nothing split the turn.
        let has_answer = if split { !answer.is_empty() } else { turn.final_text.borrow().is_some() || !turn.text.borrow().is_empty() };
        let text = if has_answer { answer.to_owned() } else { self.present_command_output(&turn.joined_command_output()) };
        let response = AdapterResponse {
            session_id: Some(worker.session_key.clone()),
            text,
            segment: split,
            usage: turn.usage.borrow().clone(),
            ..AdapterResponse::default()
        };
        tb_js::spawn(self.clone().finish_answered_turn(worker.clone(), turn.clone(), response));
    }

    /// Keeps `worker.active_turn` occupied until metadata refresh and resolution finish so no concurrent turn interleaves!
    async fn finish_answered_turn(self, worker: Worker, turn: Rc<ActiveOmpTurn>, mut response: AdapterResponse) {
        // A failed refresh of the metadata is not a failed turn.
        let _ = self.refresh_after_turn(&worker, &turn, &response.text).await;
        drop_pending_steers(&turn.pending_steers, "not_started", Some(false));
        turn.settled.set(true);
        worker.release_turn(&turn);
        worker.touch();
        response.segment = turn.had_live_split.get();
        turn.resolve(response);
    }

    async fn refresh_after_turn(&self, worker: &Worker, turn: &ActiveOmpTurn, text: &str) -> Res {
        let publication = turn.session_publication.borrow().clone();
        if let Some(publication) = publication {
            publication.await?;
        }
        if !worker.client.alive() {
            return Ok(());
        }
        let state = worker.client.command(obj! { "type": "get_state" }, Some(HISTORY_READ_MS));
        let (state, branch) = tokio::join!(state, self.completion_entries(worker, turn.history_input.as_ref()));
        if let Ok(answer) = state {
            let state = answer.data.ok_or_else(|| JsError::type_error("Cannot read properties of undefined (reading 'sessionFile')"))?;
            worker.set_state(state);
        }
        let session_file = worker.state().str_prop("sessionFile").filter(|file| !file.is_empty()).map(str::to_owned);
        if let Some(file) = session_file {
            let patch = vec![("sessionFile", Some(Value::from(file))), ("cwd", Some(Value::from(worker.cwd.as_str())))];
            let _ = self.0.store.set_record(&worker.session_key, patch).await;
        }
        if turn.native_speed_command {
            self.sync_observed_speed_after_command(worker, text, turn.input.conversation_key.as_deref()).await;
        }
        let Some((leaf_id, branch)) = branch else { return Ok(()) };
        self.reconcile_steers_from_history(turn, &branch);
        let Some(input_id) = match_history_input(turn.history_input.as_ref(), &branch) else { return Ok(()) };
        let Some(emit) = &turn.input.on_engine_event else { return Ok(()) };
        let fork = branch.last().is_some_and(|last| last.id != input_id);
        let data = || match obj! { "forkLeafId": leaf_id } {
            Value::Object(data) => data,
            _ => unreachable!("an object literal"),
        };
        emit(EngineStreamEvent::HistoryAnchor {
            anchor: HistoryAnchor {
                session_id: worker.session_key.clone(),
                input_id: input_id.to_owned(),
                rewind: true,
                fork,
                fork_boundary: fork.then_some(HistoryBoundary::AfterTurn),
                data: fork.then(data),
            },
        })
        .await
    }

    /// The active leaf and its branch after the turn, when the history can be read in time.
    async fn completion_entries(&self, worker: &Worker, history: Option<&HistoryInput>) -> Option<(String, Vec<BranchEntry>)> {
        let deadline = Instant::now() + Duration::from_millis(HISTORY_READ_MS);
        let read = async |since: Option<&str>| {
            let remaining = deadline.saturating_duration_since(Instant::now()).as_micros().div_ceil(1000) as u64;
            if remaining == 0 {
                return None;
            }
            let answer = worker.client.command(obj! { "type": "get_entries", "since" ?: since }, Some(remaining)).await.ok()?;
            Entries::read(answer.data?).ok()
        };
        let ended = |entries: &Entries, branch: Vec<BranchEntry>| Some((entries.leaf_id().filter(|leaf| !leaf.is_empty())?.to_owned(), branch));
        if let Some(prior) = history.map(|history| &history.prior)
            && let Some(cursor) = prior.cursor()
            && let Some(tail) = read(Some(cursor)).await.filter(Entries::has_list)
        {
            let ids = || tail.list().iter().map(super::wire::entry_id);
            // Older runtimes may ignore since and return the entire history.
            if ids().any(|id| id == cursor) {
                return ended(&tail, tail.active_branch());
            }
            if !ids().any(|id| prior.contains(id)) {
                let branch = prior.branch_with(&tail);
                if tail.is_empty_history() || !branch.is_empty() {
                    return ended(&tail, branch);
                }
            }
        }
        let full = read(None).await?;
        ended(&full, full.active_branch())
    }
}

/// `Promise.resolve().then(() => emit(…))`
fn emit_compaction(turn: &ActiveOmpTurn, id: String, status: &str, duration_ms: Option<f64>, session_id: &str) {
    let Some(emit) = turn.input.on_engine_event.clone() else { return };
    let event = EngineStreamEvent::ContextCompaction { id, status: status.to_owned(), checkpoint: None, duration_ms, session_id: Some(session_id.to_owned()) };
    drop(soon(async move { emit(event).await }));
}

fn plain_prompt(input: &UserMessageInput, extra_files: &[String], host_tools_registered: bool) -> String {
    let base_text = if extra_files.is_empty() {
        input.text.clone()
    } else {
        let files: Vec<String> = extra_files.iter().map(|file| format!("- {file}")).collect();
        format!("{}\n\nAttached files:\n{}", input.text, files.join("\n"))
    };
    let app_tools = input.app_platform_tools.as_ref().filter(|_| host_tools_registered);
    let instructions = match app_tools {
        Some(tools) => Some(tools.instructions.as_str()),
        None => input.instructions.as_deref(),
    };
    let parts = [instructions, app_tools.and_then(|tools| tools.turn_instructions.as_deref()), input.turn_instructions.as_deref()];
    let combined: Vec<&str> = parts.into_iter().flatten().filter(|part| !trim(part).is_empty()).collect();
    let prompt = prepend_private_turn_instructions(&base_text, Some(&combined.join("\n\n")));
    // Escape ordinary prose starting with "/" so omp never mistakes paths like "/etc/hosts" for slash commands.
    if prompt.starts_with('/') { format!("\n{prompt}") } else { prompt }
}

/// Sends input for a run that keeps it in `steers` until omp takes it.
/// `ended` says why the run can no longer take it.
async fn send_steer(worker: &Worker, steers: &RefCell<Vec<Rc<PendingSteer>>>, ended: impl Fn() -> Option<&'static str>, input: SteerInput) -> Res<bool> {
    let images = input.media.iter().map(|item| obj! { "type": "image", "mimeType": &item["mime"], "data": &item["data"] }).collect();
    let entry = PendingSteer::new(input.text.clone(), input.on_outcome.clone());
    // Register before awaiting steer() so a synchronous message_start arriving in the same stdout chunk is never missed.
    steers.borrow_mut().push(entry.clone());
    match worker.client.steer(&input.text, images, None).await {
        Ok(()) => {
            entry.confirmed.set(true);
            if entry.settled.get() {
                return Ok(true);
            }
            if let Some(reason) = ended() {
                entry.dropped(reason, None);
                return Ok(false);
            }
            Ok(true)
        }
        Err(error) => {
            steers.borrow_mut().retain(|steer| !Rc::ptr_eq(steer, &entry));
            if error.is(OMP_RPC_COMMAND_ERROR) {
                let reason = if matches!(error.code(), Some("session_idle" | "no_active_turn")) { "stale" } else { "not_ready" };
                return if input.throw_on_error { Err(errors::steering_rejected(reason)) } else { Ok(false) };
            }
            if input.throw_on_error {
                return Err(error);
            }
            if !entry.settled.get() {
                entry.dropped("turn_failed", None);
            }
            Ok(false)
        }
    }
}
