//! Input sent while a run is in progress, and what becomes of input Pi still
//! holds when the run has ended.
use std::rc::Rc;

use tb_engine_api::errors::steering_rejected;
use tb_engine_api::{EngineStreamEvent, Locale, SteerInput, TextEvent};
use tb_js::json::Value;
use tb_js::string::trim;
use tb_js::{Deferred, Promise, Res, obj};
use tb_locale::host_t;

use super::state::{Turn, Worker};
use super::{Adapter, command, timeout};
use crate::pi_native_commands::pi_builtin_yields_to_session_command;
use crate::pi_native_types::{PiNativeEvent, PiQueue};
use crate::pi_rpc_client::PI_RPC_COMMAND;
use crate::pi_rpc_protocol::{parse_pi_slash_command, pi_builtin_route};

pub(super) fn assistant_text(text: String, session_id: String) -> EngineStreamEvent {
    EngineStreamEvent::AssistantText(TextEvent { text, delta: false, session_id: Some(session_id) })
}

/// The answer of `clear_queue`.
pub(super) fn read_queue(reply: &Value) -> PiQueue {
    use tb_js::json::ValueExt;
    let texts = |key: &str| reply.arr_prop(key).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    PiQueue { steering: texts("steering"), follow_up: texts("followUp") }
}

impl Turn {
    pub(super) fn track_live(&self, work: Promise<()>) {
        let mut open = self.live_work.borrow_mut();
        open.retain(|known| !known.is_settled());
        open.push(work);
    }

    pub(super) fn has_live_work(&self) -> bool {
        self.live_work.borrow().iter().any(|work| !work.is_settled())
    }

    /// Wait until everything accepted during the run has been answered; work accepted meanwhile is waited for too.
    pub(super) async fn drain_live_work(&self) {
        loop {
            let open: Vec<_> = self.live_work.borrow().iter().filter(|work| !work.is_settled()).cloned().collect();
            if open.is_empty() {
                return;
            }
            futures_util::future::join_all(open).await;
        }
    }
}

/// The promise that `work` has ended, however it did.
fn ended<T: Clone + 'static>(work: &Promise<T>) -> Promise<()> {
    let work = work.clone();
    Promise::start(async move {
        let _ = work.await;
        Ok(())
    })
}

impl Adapter {
    /// Input sent while a run is in progress, handled as Pi's own editor does
    /// while streaming (interactive-mode.ts:3326-3510). A terminal built-in
    /// (`/model`, `/thinking` …) and `!`/`!!` are carried out at once and never
    /// reach the model as prose. Other text, including prompt templates and
    /// `/skill:` commands, becomes a native steer; Pi expands those itself.
    ///
    /// Every refusal here is decided before anything reaches Pi, or is Pi's own
    /// refusal, so the caller may queue the input as a new turn instead.
    pub(super) async fn steer_active_turn(self: &Rc<Self>, session_id: &str, input: SteerInput) -> Res<bool> {
        self.assert_usable()?;
        let reject = |reason: &'static str| if input.throw_on_error { Err(steering_rejected(reason)) } else { Ok(false) };
        let Some(worker) = self.workers.get(session_id).filter(|worker| !worker.closed.get()) else { return reject("stale") };
        let Some(turn) = worker.turn().filter(|turn| !turn.stop_requested.get() && !turn.done.is_settled()) else { return reject("stale") };
        let current = || !worker.closed.get() && worker.has_turn(&turn) && !turn.stop_requested.get() && !turn.done.is_settled();
        // Idle Pi only parks a steer in its queue and never starts a run, so steering needs a live run.
        if !turn.run_going() {
            return reject("not_ready");
        }
        // Pi's editor trims what was typed before it looks for a command (interactive-mode.ts:3327).
        let text = trim(&input.text);
        if text.is_empty() {
            return reject("not_ready");
        }
        // `!` adds the output to the context and `!!` keeps it out; Pi runs either at once, even while streaming
        // (interactive-mode.ts:3472-3486), and holds a streaming run's result until that run ends (agent-session.ts:4041-4060).
        let bang = text.strip_prefix('!').is_some_and(|line| !trim(line.strip_prefix('!').unwrap_or(line)).is_empty());
        let builtin = parse_pi_slash_command(text);
        let terminal = builtin.filter(|(name, _)| pi_builtin_route(name).is_some());
        let mut session_commands = None;
        if let Some((name, args)) = terminal
            && pi_builtin_yields_to_session_command(name, args)
        {
            // `/session x` is not the built-in for Pi's editor; with an extension command or template of that name it is that one.
            match self.native_commands(&worker).await {
                Ok(commands) => session_commands = Some(commands),
                Err(_) => return reject("not_ready"),
            }
            if !current() {
                return reject("stale");
            }
        }
        let yields = terminal.is_some_and(|(name, _)| session_commands.iter().flatten().any(|command| command.name == name));
        if bang {
            return Ok(self.admit_live_command(&worker, &turn, text, "!").await);
        }
        if let Some((name, _)) = terminal.filter(|_| !yields) {
            return Ok(self.admit_live_command(&worker, &turn, text, name).await);
        }
        let finishing = || turn.wrapping_up.get() && !turn.auto_compacting.get();
        if finishing() {
            return reject("not_ready");
        }
        if let Some((name, _)) = builtin {
            // A registered extension command cannot be steered (agent-session.ts:2435-2445). `prompt` would run it,
            // but also after this run has ended and outside this turn (opus-probe o02-D), so it waits for a turn of its own.
            let commands = match session_commands {
                Some(commands) => commands,
                None => match self.native_commands(&worker).await {
                    Ok(commands) => commands,
                    Err(_) => return reject("not_ready"),
                },
            };
            if !current() {
                return reject("stale");
            }
            if commands.iter().any(|command| command.source == "extension" && command.name == name) {
                return reject("unsupported");
            }
            if turn.run_settled() || finishing() {
                return reject("not_ready");
            }
        }
        if !input.media.is_empty() && !worker.state.borrow().accepts_images() {
            return reject("unsupported");
        }
        let images = input.media.iter().map(|item| obj! { "type": "image", "mimeType": &item["mime"], "data": &item["data"] }).collect::<Vec<_>>();
        let request = worker.client.request(obj! { "type": "steer", "message": text, "images" ?: (!images.is_empty()).then_some(images) }, timeout(30_000));
        turn.track_live(ended(&request));
        match request.await {
            Ok(result) => Ok(matches!(disposition(&result).as_deref(), Some("queued" | "handled"))),
            // Pi answered and refused: nothing was queued.
            Err(error) if error.is(PI_RPC_COMMAND) => reject("not_ready"),
            Err(error) if input.throw_on_error => Err(error),
            Err(_) => Ok(false),
        }
    }

    /// Accept a live command or `!` for this turn. It runs after the turn's
    /// earlier ones. The caller gets its answer once the command finished or is
    /// waiting for the owner or the shell, so a card or a long command never
    /// holds the request open.
    async fn admit_live_command(self: &Rc<Self>, worker: &Rc<Worker>, turn: &Rc<Turn>, text: &str, name: &str) -> bool {
        let admitted = Deferred::new();
        // Queued behind another command, it is admitted already: the turn runs it, or a stop cancels it.
        if turn.live_queued.get() > 0 {
            admitted.resolve(());
        }
        turn.live_queued.set(turn.live_queued.get() + 1);
        let (adapter, worker, owner, text, name, admit) = (self.clone(), worker.clone(), turn.clone(), text.to_owned(), name.to_owned(), admitted.clone());
        let work = turn.live_chain.push(async move {
            let on_admitted: Rc<dyn Fn()> = {
                let admit = admit.clone();
                Rc::new(move || {
                    admit.resolve(());
                })
            };
            adapter.run_command_during_run(&worker, &owner, &text, &name, on_admitted).await;
            owner.live_queued.set(owner.live_queued.get().saturating_sub(1));
            admit.resolve(());
            Ok(())
        });
        turn.track_live(work);
        let _ = admitted.promise().await;
        true
    }

    /// Pi still holds queued input although no run is going: it arrived after
    /// the run had finished. Pi would deliver it into the next, unrelated run,
    /// so it is taken back and returned to the owner instead.
    pub(super) async fn hand_back_parked(self: &Rc<Self>, turn: &Rc<Turn>) -> Res {
        let worker = turn.worker();
        if !worker.is_live() {
            return Ok(());
        }
        let Ok(state) = self.refresh_state(&worker).await else { return self.drop_unconfirmed_queue(turn).await };
        // A run that is going (an extension's own) owns its queue.
        if state.is_streaming || state.pending_message_count == 0.0 {
            return Ok(());
        }
        let Ok(cleared) = worker.client.request(command("clear_queue"), timeout(3_000)).await else { return self.drop_unconfirmed_queue(turn).await };
        *worker.queue.borrow_mut() = PiQueue::default();
        self.publish_state(&worker);
        self.hand_back(turn, &read_queue(&cleared), false).await
    }

    pub(super) fn hand_back_note(&self, turn: &Turn, locale: Locale) -> Option<String> {
        let mut parts = Vec::new();
        match turn.handed_back.get() {
            0 => {}
            1 => parts.push(host_t!(locale, "[Pi] 有 1 条补充没有送达模型，已收回，全文见本轮运行过程，未自动重发。")),
            count => parts.push(host_t!(locale, "[Pi] 有 {0} 条补充没有送达模型，已收回，全文见本轮运行过程，未自动重发。", count)),
        }
        if turn.queue_unconfirmed.get() {
            parts.push(host_t!(locale, "[Pi] Pi 没有确认是否还留有本轮的补充，已结束该 Pi 进程，未自动重发；请核对补充是否已被采纳。"));
        }
        (!parts.is_empty()).then(|| parts.join("\n"))
    }

    /// Pi did not confirm what it still holds. Its queue lives only in this
    /// process, so the process is ended: nothing can reach the next turn. This
    /// says what is known and does not claim the input was never applied.
    pub(super) async fn drop_unconfirmed_queue(self: &Rc<Self>, turn: &Rc<Turn>) -> Res {
        let worker = turn.worker();
        turn.queue_unconfirmed.set(true);
        let text = host_t!(
            turn.locale(),
            "[Pi] Pi 没有确认它是否还留有本轮的补充。为避免带入下一轮，已结束这个 Pi 进程（会话记录保留）。请核对本轮回复，确认补充是否已被采纳。"
        );
        let notice = turn.emit(assistant_text(text, worker.session_id()));
        self.terminate_worker(&worker).await;
        if turn.stop_requested.get() { Ok(()) } else { turn.unless_stopped(notice).await }
    }

    /// Show undelivered queued input to the owner, in full, exactly as Pi's
    /// `clear_queue` reports it (a template or skill appears expanded, as Pi held
    /// it). It is never sent again on its own.
    pub(super) async fn hand_back(self: &Rc<Self>, turn: &Rc<Turn>, cleared: &PiQueue, stopped: bool) -> Res {
        let worker = turn.worker();
        let texts: Vec<&str> = cleared.steering.iter().chain(&cleared.follow_up).map(String::as_str).filter(|text| !trim(text).is_empty()).collect();
        if texts.is_empty() {
            return Ok(());
        }
        turn.handed_back.set(turn.handed_back.get() + texts.len());
        let shown = texts.iter().map(|text| format!("- {text}")).collect::<Vec<_>>().join("\n");
        let head = if stopped {
            host_t!(turn.locale(), "[Pi] 停止时这些补充还没有送达模型，已收回，不会自动重发：")
        } else {
            host_t!(turn.locale(), "[Pi] 这些补充在本轮回复结束后才到达，没有送达模型，已收回，不会自动重发：")
        };
        let text = texts.join("\n\n");
        worker.propose_editor_text(&text);
        self.publish(&worker.session_id(), &PiNativeEvent::EditorText(text));
        // Taken-back input is shown, never acted on, should the Host take this block as the answer.
        let notice = turn.emit(assistant_text(self.shown_not_executed(&format!("{head}\n{shown}"), turn.input.locale), worker.session_id()));
        // The native queue is already cleared and the editor text is published.
        // A blocked stream observer must not delay the following native abort.
        if stopped { Ok(()) } else { turn.unless_stopped(notice).await }
    }
}

/// How Pi took a message: started, queued or handled.
pub(super) fn disposition(reply: &Value) -> Option<String> {
    use tb_js::json::ValueExt;
    reply.str_prop("disposition").map(str::to_owned)
}
