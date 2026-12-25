//! One turn from its first check to its end, and how it is stopped.
use std::rc::Rc;

use tb_engine_api::errors::with_failed_turn_usage;
use tb_engine_api::{AdapterResponse, EngineStreamEvent, ResultEvent, UserMessageInput};
use tb_engine_kit::engine_timeouts::format_timeout_minutes;
use tb_js::string::trim;
use tb_js::time::{now_ms, sleep};
use tb_js::timer::set_timeout;
use tb_js::{AbortSignal, JsError, Promise, Res, bail};
use tb_locale::host_t;

use super::state::{Turn, Worker};
use super::steer::read_queue;
use super::{Adapter, abort_error, command, destroyed_turn_error, timeout, until_aborted};
use crate::pi_native_commands::{PiCommandAnswer, PiCommandChoice, PiCommandQuestion, PiNativeCommandResult};
use crate::pi_native_types::{PI_NATIVE_REJECTED, PiQueue, pi_native_busy};
use crate::pi_rpc_client::{PI_RPC_COMMAND, pi_rpc_command_error};
use crate::pi_rpc_protocol::{PiExtensionUiResponse, parse_pi_slash_command};
use crate::pi_session_store::has_pi_trust_gated_files;

fn session_event(session_id: &str) -> EngineStreamEvent {
    EngineStreamEvent::Session { session_id: Some(session_id.to_owned()) }
}

pub(super) fn result_event(text: &str, session_id: &str) -> EngineStreamEvent {
    EngineStreamEvent::Result(ResultEvent { text: text.to_owned(), session_id: Some(session_id.to_owned()), foreground_task_ids: None })
}

impl Adapter {
    pub(super) async fn send_user_message(self: &Rc<Self>, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        self.assert_usable()?;
        let signal = input.abort_signal.clone();
        let aborted = || signal.as_ref().is_some_and(AbortSignal::is_aborted);
        if aborted() {
            return Err(abort_error());
        }
        let cwd = self.resolve_workspace(input.workspace_override.as_deref()).await?;
        // As the original's `await`: a stop in the same tick as the message comes before its turn exists.
        tb_js::next_turn().await;
        // A stop ends this wait at once. A start already past Pi's handshake goes on and is kept for the next message.
        let first = until_aborted(self.ensure_worker(session_id, &cwd, signal.as_ref()), signal.as_ref()).await?;
        // Readying the workspace and the process can outlast the request. A stop that came meanwhile would
        // never reach a listener attached from here on, so no turn begins. Nothing has been sent to Pi, and
        // the process is left as it is: another caller may have started it.
        if aborted() {
            return Err(abort_error());
        }
        if first.turn().is_some() {
            bail!("Pi session already has a turn in progress");
        }
        if let Some(operation) = first.exclusive.get() {
            return Err(pi_native_busy(operation));
        }
        let turn = self.begin_turn(&first, input);
        let mut result = self.run_turn(&turn, session_id, &cwd).await;
        if let Err(error) = result {
            // The turn is over for the Host only once the stop is confirmed: Pi settled, or its process was ended.
            let stopping = turn.stopping.borrow().clone();
            if let Some(stopping) = stopping {
                let _ = stopping.await;
            }
            // Model calls that completed before the failure were billed; the Host's ledger records them too.
            let usage = turn.mapper.borrow().usage.clone();
            let timed_out = turn.timed_out.borrow().clone();
            let error = match timed_out {
                Some(message) => JsError::new(message),
                None if turn.stop_requested.get() => abort_error(),
                None => public_error(error),
            };
            result = Err(with_failed_turn_usage(error, usage.as_ref()));
        }
        self.end_turn(&turn);
        result
    }

    async fn run_turn(self: &Rc<Self>, turn: &Rc<Turn>, session_id: &str, cwd: &str) -> Res<AdapterResponse> {
        let input = &turn.input;
        // An extension may have replaced the session while nobody was looking.
        self.reconcile_session(&turn.worker()).await?;
        let runtime = Rc::new(self.load_runtime(input.engine_override.as_ref()).await?);
        if let Some(captured) = &input.on_turn_config_captured {
            captured();
        }
        self.resolve_project_trust(turn, cwd).await?;
        self.apply_gate(&turn.worker(), runtime.gate).await?;
        // A command is only ever what the owner typed for this turn: `input.text` may carry context the Host
        // appended for a model (a quoted message, a transcript), and a message that is not the owner's own has
        // no authored text at all. Pi's editor trims before it looks for `/` or `!` (interactive-mode.ts:3327).
        let text = authored_command(input);
        let can_repair_defaults = runtime.ticket.is_none()
            && parse_pi_slash_command(text).is_some_and(|(name, args)| matches!(name, "model" | "thinking") || (name == "session" && args.is_empty()));
        let mut defaults_notice = String::new();
        let mut rejected_default = None;
        // Same queue as the conversation's own model controls: a default being applied and a choice being made never interleave.
        let worker = turn.worker();
        let applied = {
            let (adapter, current, runtime) = (self.clone(), worker.clone(), runtime.clone());
            self.settings_task(&worker, &worker.session_id(), false, None, move |scope| {
                Box::pin(async move { adapter.apply_model_settings(&current, &runtime, &scope).await })
            })
        };
        if let Err(error) = turn.unless_stopped(applied).await {
            // A confirmed incompatible/unavailable default must not block its own
            // recovery controls. I/O failures, stale ownership and uncertain native
            // writes still fail the turn; normal prompts and extensions do as well.
            let repairable = error.is(PI_NATIVE_REJECTED) && matches!(error.get_str("reason").as_deref(), Some("thinking-unsupported" | "model-unavailable"));
            if !can_repair_defaults || !repairable {
                return Err(error);
            }
            rejected_default = Some(error);
            defaults_notice = host_t!(turn.locale(), "Bot 默认设置暂时无法应用。可以用 /model 或 /thinking 调整当前对话。");
        }
        self.throw_if_stopped(turn)?;
        turn.unless_stopped(turn.emit(session_event(&turn.worker().session_id()))).await?;
        self.flush_backlog(turn);

        if text.starts_with(['/', '!']) {
            let handled = {
                let (adapter, turn, text, gate) = (self.clone(), turn.clone(), text.to_owned(), runtime.gate);
                async move { Ok(adapter.run_native_command(&turn, &text, gate).await) }
            };
            if let PiNativeCommandResult::Handled { text, session_id: replaced, file } = turn.unless_stopped(handled).await? {
                self.throw_if_stopped(turn)?;
                let current = replaced.unwrap_or_else(|| turn.worker().session_id());
                if current != session_id {
                    turn.unless_stopped(turn.emit(session_event(&current))).await?;
                }
                let shown = self.shown_not_executed(&text, input.locale);
                // The Host delivers what a reply names this way, as it does for files a model made.
                let delivery = file.map(|file| format!("[send-file:{file}]")).unwrap_or_default();
                let parts: Vec<&str> = [defaults_notice.as_str(), &shown, &delivery].into_iter().filter(|part| !part.is_empty()).collect();
                let text = self.with_extension_error_notice(turn, parts.join("\n\n"));
                turn.unless_stopped(turn.emit(result_event(&text, &current))).await?;
                // What was pushed while that was handled.
                turn.unless_stopped(turn.events.handled()).await?;
                self.throw_if_stopped(turn)?;
                return Ok(AdapterResponse { text, session_id: Some(current), ..AdapterResponse::default() });
            }
        }
        // Recovery may never fall through to a model prompt.
        if let Some(rejected) = rejected_default {
            return Err(rejected);
        }
        self.run_prompt(turn).await
    }

    fn begin_turn(self: &Rc<Self>, worker: &Rc<Worker>, input: UserMessageInput) -> Rc<Turn> {
        let turn = Rc::new(Turn::new(worker, input));
        worker.set_turn(Some(turn.clone()));
        worker.last_used_at.set(now_ms());
        worker.touched_by.set(None);
        // Everything below addresses `turn.worker()`, never the process this turn happened to start on.
        let stop = {
            let (adapter, turn) = (self.clone(), Rc::downgrade(&turn));
            move || {
                if let Some(turn) = turn.upgrade() {
                    drop(adapter.stop_turn(&turn));
                }
            }
        };
        if let Some(limit) = self.turn_runtime_limit_ms.filter(|limit| *limit > 0 && !turn.input.disable_runtime_timeout) {
            let (stop, owner) = (stop.clone(), Rc::downgrade(&turn));
            *turn.turn_timer.borrow_mut() = Some(set_timeout(limit, move || {
                if let Some(turn) = owner.upgrade() {
                    *turn.timed_out.borrow_mut() = Some(format!("Pi turn timed out after {}", format_timeout_minutes(limit)));
                }
                stop();
            }));
        }
        self.note_activity(&turn);
        // Runs at once for an abort that came before.
        if let Some(signal) = &turn.input.abort_signal {
            if signal.is_aborted() {
                stop();
            } else {
                *turn.stop_listener.borrow_mut() = Some(signal.on_abort(move |_| stop()));
            }
        }
        turn
    }

    fn end_turn(&self, turn: &Rc<Turn>) {
        let worker = turn.worker();
        turn.turn_timer.take();
        turn.inactivity_timer.take();
        turn.done.resolve(());
        turn.stop_listener.take();
        turn.scope.abort();
        if worker.has_turn(turn) {
            worker.set_turn(None);
        }
        worker.last_used_at.set(now_ms());
        worker.last_turn_at.set(now_ms());
        worker.touched_by.set(None);
        // A dialog nobody will answer must not leave an extension waiting forever.
        cancel_dialogs(&worker);
    }

    pub(super) fn note_activity(self: &Rc<Self>, turn: &Rc<Turn>) {
        turn.worker().last_used_at.set(now_ms());
        let limit = self.inactivity_timeout_ms.unwrap_or(0);
        if limit == 0 || turn.input.disable_runtime_timeout || turn.done.is_settled() || turn.stop_requested.get() {
            turn.inactivity_timer.take();
            return;
        }
        turn.active_at.set(tokio::time::Instant::now());
        if turn.inactivity_timer.borrow().is_none() {
            self.watch_inactivity(turn, limit, limit);
        }
    }

    /// Looks again after `wait`: activity since then moved the moment of the timeout.
    fn watch_inactivity(self: &Rc<Self>, turn: &Rc<Turn>, limit: u64, wait: u64) {
        let (adapter, owner) = (self.clone(), Rc::downgrade(turn));
        let timer = set_timeout(wait, move || {
            let Some(turn) = owner.upgrade() else { return };
            // Kept until this has run: dropping it would cancel what runs here.
            let finished = turn.inactivity_timer.take();
            let quiet = turn.active_at.get().elapsed().as_millis() as u64;
            if quiet < limit {
                adapter.watch_inactivity(&turn, limit, limit - quiet);
            } else if turn.waits_for_owner() {
                adapter.note_activity(&turn);
            } else {
                *turn.timed_out.borrow_mut() = Some(format!("Pi turn became inactive after {}", format_timeout_minutes(limit)));
                drop(adapter.stop_turn(&turn));
            }
            if let Some(finished) = finished {
                finished.forget();
            }
        });
        *turn.inactivity_timer.borrow_mut() = Some(timer);
    }

    pub(super) fn throw_if_stopped(&self, turn: &Turn) -> Res {
        if turn.stop_requested.get() {
            return Err(abort_error());
        }
        // A step that lost its process to `destroy` may still have returned: the command layer turns that loss into reply text.
        if self.destroyed.get() { Err(destroyed_turn_error()) } else { Ok(()) }
    }

    /// Native Esc: take the queued messages back, abort, and end the process if
    /// Pi does not come to rest within the grace period. That includes a prompt
    /// still inside extension or input preflight, which `abort` cannot reach.
    pub(super) fn stop_turn(self: &Rc<Self>, turn: &Rc<Turn>) -> Promise<()> {
        if let Some(stopping) = &*turn.stopping.borrow() {
            return stopping.clone();
        }
        turn.stop_requested.set(true);
        let (adapter, owner) = (self.clone(), turn.clone());
        let (started, begin) = tokio::sync::oneshot::channel::<()>();
        let stopping = Promise::start(async move {
            let _ = begin.await;
            adapter.bring_to_rest(&owner).await;
            owner.done.resolve(());
            Ok(())
        });
        *turn.stopping.borrow_mut() = Some(stopping.clone());
        if let Some(timer) = turn.inactivity_timer.take() {
            // This may be running inside that very timer.
            drop(timer);
        }
        turn.scope.abort();
        turn.stopped.resolve(());
        cancel_dialogs(&turn.worker());
        let _ = started.send(());
        stopping
    }

    async fn bring_to_rest(self: &Rc<Self>, turn: &Rc<Turn>) {
        let (worker, grace) = (turn.worker(), self.cancel_grace_ms);
        if !worker.is_live() {
            return;
        }
        let clear = || worker.client.request(command("clear_queue"), timeout(grace.min(3_000)));
        // Without an answer the abort below still applies.
        if let Ok(cleared) = clear().await {
            self.take_back(turn, &worker, &read_queue(&cleared)).await;
        }
        // `abort` also cancels a retry wait, a compaction and a branch summary.
        let abort = || worker.client.request(command("abort"), timeout(grace));
        let _ = abort().await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(grace);
        // A prompt still in preflight may yet start a run; wait for its real answer before calling the session quiet.
        let prompt = turn.prompt_outcome.borrow().clone();
        let mut started = false;
        if let Some(prompt) = prompt {
            tokio::select! {
                biased;
                outcome = prompt => started = outcome.ok().flatten().as_deref() == Some("started"),
                () = tokio::time::sleep_until(deadline) => return self.terminate_worker(&worker).await,
            }
        }
        if started && !turn.run_settled() {
            let _ = abort().await;
        }
        let running = (turn.mapper.borrow().run_started || started) && !turn.run_settled();
        if running {
            tokio::select! {
                biased;
                _ = turn.done.promise() => {}
                // The process is gone after this, so the stop is confirmed either way.
                () = tokio::time::sleep_until(deadline) => return self.terminate_worker(&worker).await,
            }
        }
        // A steer still in flight can be queued after the first clear (an input hook may take its time).
        // Wait for every answer, then clear once more; whatever cannot be settled ends the process instead.
        if turn.has_live_work() && !worker.closed.get() {
            tokio::select! {
                biased;
                () = turn.drain_live_work() => {}
                () = sleep(grace) => return self.terminate_worker(&worker).await,
            }
        }
        if worker.is_live() {
            match clear().await {
                Ok(late) => self.take_back(turn, &worker, &read_queue(&late)).await,
                // Refused or unanswered, the queue was not cleared, and it lives only in this process: end it, say so, resend nothing.
                Err(_) => drop(self.drop_unconfirmed_queue(turn).await),
            }
        }
    }

    async fn take_back(self: &Rc<Self>, turn: &Rc<Turn>, worker: &Rc<Worker>, cleared: &PiQueue) {
        *worker.queue.borrow_mut() = PiQueue::default();
        if !cleared.steering.is_empty() || !cleared.follow_up.is_empty() {
            self.publish_state(worker);
            // Pi's Esc puts queued messages back into the editor (interactive-mode.ts:2104, 2400); they are not dropped here either.
            let _ = self.hand_back(turn, cleared, true).await;
        }
    }

    /// Pi in RPC mode never asks about project-local files; it skips them. When
    /// the workspace has such files and the owner has not answered here before,
    /// ask once, remember the answer for this Bot and restart the process so a
    /// "yes" takes effect. Nothing is written to Pi's own trust store.
    async fn resolve_project_trust(self: &Rc<Self>, turn: &Rc<Turn>, cwd: &str) -> Res {
        let worker = turn.worker();
        if worker.trusted.get() != Some(false) || worker.open_bridge().is_none() || turn.input.on_approval_request.is_none() {
            return Ok(());
        }
        if self.store.trust_decision(cwd).await?.is_some() || !has_pi_trust_gated_files(cwd).await {
            return Ok(());
        }
        let locale = turn.locale();
        let question = PiCommandQuestion {
            title: host_t!(locale, "要加载这个项目自带的 Pi 文件吗？"),
            message: Some(host_t!(
                locale,
                "这个工作区带有项目级 Pi 配置（.pi 下的设置、扩展、技能、提示词或 MCP 配置）。扩展和 MCP 服务会在你的电脑上运行代码。"
            )),
            options: vec![PiCommandChoice::new(host_t!(locale, "信任并加载"), "yes"), PiCommandChoice::new(host_t!(locale, "不加载"), "no")],
            ..PiCommandQuestion::default()
        };
        let answer = self.ask_command_question(turn, question).await;
        self.throw_if_stopped(turn)?;
        // No answer: ask again next time, load nothing now.
        let PiCommandAnswer::Value(answer) = answer else { return Ok(()) };
        let trusted = answer == "yes";
        self.store.set_trust_decision(cwd, if trusted { "yes" } else { "no" }).await?;
        if trusted {
            self.restart_worker(&worker).await?;
        }
        Ok(())
    }
}

/// What the owner typed for this turn, trimmed, when it can be a command at all: their own message, without files.
pub(super) fn authored_command(input: &UserMessageInput) -> &str {
    if input.files.is_empty() { trim(input.authored_text.as_deref().unwrap_or_default()) } else { "" }
}

fn cancel_dialogs(worker: &Worker) {
    for id in worker.dialogs.keys() {
        worker.client.respond_extension_ui(&PiExtensionUiResponse::cancelled(&id));
    }
    worker.dialogs.take();
}

/// Reword what the owner can act on. The error keeps its Pi type: the Host classifies by it, and its text is already sanitized.
fn public_error(error: JsError) -> JsError {
    if !error.is(PI_RPC_COMMAND) {
        return error;
    }
    let (kind, message) = match error.get_str("kind").as_deref() {
        Some("no-model") => (
            "no-model",
            "Pi has no usable model. Sign in to a provider in a terminal with `pi auth login <provider>`, or choose a model whose provider is signed in."
                .to_owned(),
        ),
        Some("auth") => (
            "auth",
            format!("Pi could not authenticate with the model provider. Sign in again in a terminal with `pi auth login <provider>`. ({})", error.message()),
        ),
        _ => return error,
    };
    let reworded = pi_rpc_command_error(&error.get_str("command").unwrap_or_default(), message, kind, None);
    match error.get("provider") {
        Some(provider) => reworded.with("provider", provider),
        None => reworded,
    }
}
