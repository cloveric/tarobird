//! The autonomous pursuit of a goal, beside the ordinary turns of its
//! conversation.
use std::cell::RefCell;
use std::rc::Rc;

use tb_cards::timeline::{CoreTimelineInput, append_core_timeline_event};
use tb_config::instance_config::load_instance_config;
use tb_core_api::{ActiveRun, BridgeWatchGoal, GoalScope, RunController};
use tb_delivery::delivery::{UserInputRequest, deliver_core_user_input_request};
use tb_delivery::errors::{ErrorPhase, render_core_user_facing_error};
use tb_delivery::redaction::redact_core_error_detail;
use tb_engine_api::{ApprovalDecision, ApprovalRequest, Engine, EngineStreamEvent, GoalStatus, GoalWatchMode, Locale};
use tb_js::string::trim;
use tb_js::time::now_ms;
use tb_js::{Deferred, JsError, Promise, Res, Value, json, spawn};
use tb_locale::host_t;
use tb_media::message_normalizer::{BridgeChatType, NormalizedBridgeMessage};
use tb_state::timeline_log::TimelineEventType;

use super::super::CommandInput;
use super::super::reply::note_command;
use super::{GoalCall, render_core_goal, retains_native_goal};
use crate::card_actions::ApprovalInput;
use crate::run_card::{CreateRunCard, FinishOptions, RunCard, RunCardInput, RunPhase};

#[derive(Clone)]
pub(super) struct PursuitInput {
    pub mode: GoalWatchMode,
    /// The native thread of a resumed goal.
    pub session_id: Option<String>,
    pub objective: String,
    pub token_budget: Option<u64>,
}

pub(super) struct Pursuit {
    input: CommandInput,
    normalized: NormalizedBridgeMessage,
    engine: Engine,
    locale: Locale,
    scope: GoalScope,
    run_card: RunCard,
    /// Register the autonomous goal as the conversation's active run so /stop (and the
    /// run card's stop button) can abort it.
    /// A goal controller rather than a plain one: ordinary
    /// turns arriving DURING the pursuit attach to it instead of
    /// stealing the slot, and abort() routes to the attached turn first so the pursuit
    /// survives everything except /stop-with-nothing-else-running and /goal clear.
    abort: RunController,
    /// The engine is done with the goal; its card may still be written.
    native_done: Deferred<()>,
    /// The engine has accepted the goal, or never will.
    startup: Deferred<()>,
    goal_session_id: RefCell<Option<String>>,
    final_answer: RefCell<String>,
}

impl Pursuit {
    /// Ends when the engine has accepted the goal; the pursuit goes on. `false`:
    /// no card could be shown, and nothing was started.
    pub async fn start(call: &GoalCall, create_run_card: &CreateRunCard, goal: PursuitInput) -> Res<bool> {
        let GoalCall { input, normalized, locale, .. } = call;
        let key = normalized.conversation_key.as_str();
        let settings = load_instance_config(&input.state_dir).await;
        let abort = RunController::goal();
        let run_card = create_run_card(RunCardInput {
            channel: input.channel.clone(),
            chat_id: normalized.chat_id.clone(),
            conversation_key: key.to_owned(),
            group: normalized.bridge_chat_type == BridgeChatType::Group,
            group_discussion: false,
            teamwork_input: false,
            reply_to: Some(normalized.message_id.clone()),
            reply_in_thread: normalized.in_thread(),
            locale: *locale,
            existing_card: None,
            goal_objective: Some(goal.objective.clone()),
            element_stream: settings.element_stream != Some(false),
            abort_signal: Some(abort.signal()),
            settled_by_delivery_ack: false,
        })
        .await?;
        let Some(run_card) = run_card else { return Ok(false) };

        // From here to the start of the pursuit nothing may wait: the slot changes
        // hands in one step.
        // Active protection: the watcher runs detached (outside the chat queue), so abort
        // any run already active for this conversation before claiming the slot —
        // otherwise overwriting activeRuns would orphan it (untracked; /stop can't reach
        // it). A replaced PURSUIT is ended entirely (goal + any attached ordinary turn:
        // both would be orphaned by the overwrite). Guarantees exactly one tracked
        // active run per conversation.
        let runtime = &input.runtime;
        let previous_pursuit = runtime.goal_pursuits.get(key);
        match runtime.active_runs.get(key) {
            Some(previous) if previous.abort_controller.is_goal() => previous.abort_controller.abort_all(),
            Some(previous) if goal.mode == GoalWatchMode::Resume && !previous.abort_controller.signal().is_aborted() => {
                // Resuming an existing goal does not cancel an ordinary turn already
                // using this conversation. Its original release detaches this handle.
                abort.attach_concurrent_turn(&previous);
                runtime.add_concurrent_run(key, previous);
            }
            Some(previous) => previous.abort_controller.abort(),
            None => {}
        }
        let shown = run_card.clone();
        let run = ActiveRun { abort_controller: abort.clone(), ..ActiveRun::default() };
        run.has_run_card.set(true);
        run.goal_watch.set(true);
        run.goal_message_id.replace(Some(normalized.message_id.clone()));
        run.mark_steer.replace(Some(crate::run_card::marks_steers(&run_card)));
        crate::run_card::bind_goal_stop(&run, &run_card);
        run.started_at.set(Some(now_ms()));
        run.update_goal_objective.replace(Some(Rc::new(move |objective| shown.set_goal_objective(objective))));
        runtime.active_runs.set(key, Rc::new(run));
        input.channel.record_turn_outcome(Value::Null);

        let pursuit = Rc::new(Self {
            input: input.clone(),
            normalized: normalized.clone(),
            engine: call.config.engine,
            locale: *locale,
            scope: call.scope(),
            run_card,
            abort,
            native_done: Deferred::new(),
            startup: Deferred::new(),
            goal_session_id: RefCell::new(None),
            final_answer: RefCell::new(String::new()),
        });
        runtime.goal_pursuits.set(key, pursuit.native_done.promise());
        let started = pursuit.startup.promise();
        spawn(async move {
            let _ = pursuit.run(previous_pursuit, goal).await;
            // Release our slot only if a newer run hasn't already replaced it.
            pursuit.release();
        });
        started.await?;
        Ok(true)
    }

    /// If an ordinary turn is still attached (it ran alongside the pursuit and the
    /// pursuit ended first), PROMOTE it into the slot so /stop and the stop
    /// buttons can still reach it for the rest of its run — its own guarded
    /// release then cleans the promoted slot up.
    fn release(&self) {
        self.native_done.resolve(());
        self.startup.resolve(());
        let (runtime, key) = (&self.input.runtime, self.normalized.conversation_key.as_str());
        if runtime.goal_pursuits.get(key).is_some_and(|last| last.same(&self.native_done.promise())) {
            runtime.goal_pursuits.delete(key);
        }
        if !runtime.active_runs.get(key).is_some_and(|run| run.abort_controller.same(&self.abort)) {
            return;
        }
        match self.abort.live_concurrent_turn() {
            Some(turn) => runtime.active_runs.set(key, turn),
            None => {
                runtime.active_runs.delete(key);
            }
        }
    }

    fn stopped(&self) -> bool {
        self.abort.signal().is_aborted()
    }

    /// Best effort: other engines than Codex and OMP go on with the goal until it
    /// is cleared.
    async fn clear_ended_goal(&self) {
        let session_id = self.goal_session_id.borrow().clone().filter(|id| !id.is_empty());
        if retains_native_goal(self.engine) || session_id.is_none() {
            return;
        }
        let _ = self.input.bridge.clear_thread_goal(GoalScope { session_id, ..self.scope.clone() }, true).await;
    }

    async fn run(self: &Rc<Self>, previous: Option<Promise<()>>, goal: PursuitInput) -> Res {
        let Err(error) = self.pursue(previous, goal).await else { return Ok(()) };
        if self.stopped() {
            self.clear_ended_goal().await;
            self.release();
            return self.run_card.interrupt(None).await;
        }
        self.release();
        // Record the real reason so "详细原因已记录到日志" is actually true and the
        // failure is diagnosable from the timeline (the run card stays redacted).
        let detail = format!("{}: {}", error.name(), error.message());
        note_command(&self.input, &self.normalized, "/goal", "error", json!({ "error": detail })).await;
        self.run_card.fail(&render_core_user_facing_error(&error, ErrorPhase::Engine, self.locale)).await.map(drop)
    }

    async fn pursue(self: &Rc<Self>, previous: Option<Promise<()>>, goal: PursuitInput) -> Res {
        if let Some(previous) = previous {
            let _ = previous.await;
        }
        if self.stopped() {
            self.release();
            return self.run_card.interrupt(None).await;
        }
        let resumed = goal.mode == GoalWatchMode::Resume;
        let (events, approvals) = (self.clone(), self.clone());
        let result = self.input.bridge.watch_thread_goal(BridgeWatchGoal {
            source_message_id: Some(self.normalized.message_id.clone()),
            scope: GoalScope { session_id: goal.session_id, ..self.scope.clone() },
            mode: resumed.then_some(GoalWatchMode::Resume),
            objective: goal.objective,
            token_budget: (!resumed).then_some(goal.token_budget),
            on_engine_event: Some(Rc::new(move |event| {
                events.on_event(event);
                Promise::resolved(())
            })),
            on_approval_request: Some(Rc::new(move |request| {
                let pursuit = approvals.clone();
                Box::pin(async move { pursuit.request_approval(request).await })
            })),
            abort_signal: Some(self.abort.signal()),
        });
        let result = result.await?;
        let watched = result.goal;
        if self.goal_session_id.borrow().is_none() {
            self.goal_session_id.replace(result.session_id.or_else(|| watched.as_ref().map(|goal| goal.thread_id.clone())));
        }
        let status = watched.as_ref().map(|goal| goal.status);
        let retains = retains_native_goal(self.engine);
        if self.stopped() || (!retains && !matches!(status, None | Some(GoalStatus::Complete | GoalStatus::BudgetLimited))) {
            // Stopped: clear the goal so the engine halts its autonomous pursuit
            // (aborting the watcher alone only stops us listening), then flip the card to "已中断".
            self.clear_ended_goal().await;
            self.release();
            return self.run_card.interrupt(None).await;
        }
        let summary = |ended: &'static str| watched.as_ref().map_or_else(|| host_t!(self.locale, ended), |goal| render_core_goal(goal, self.locale));
        if retains && status != Some(GoalStatus::Complete) {
            self.release();
            // This run ended; the goal may still be resumable. Never mark the
            // objective completed or destroy its native state and usage.
            return self.run_card.interrupt(Some(&with_answer(self.answer(), summary("目标已清除。")))).await;
        }
        // Codex and omp retain completed state for native status/edit/resume. Keep
        // the existing cleanup contract for other structured adapters.
        self.clear_ended_goal().await;
        self.release();
        // The card already carries the objective and completion state.
        // Keep a successful answer primary instead of repeating the entire
        // goal definition and raw runtime metadata underneath it.
        let text = match self.answer() {
            answer if !answer.is_empty() && status == Some(GoalStatus::Complete) => answer,
            answer => with_answer(answer, summary("Goal 已结束。")),
        };
        self.run_card.finish(&text, FinishOptions::default()).await.map(drop)
    }

    fn answer(&self) -> String {
        let answer = trim(&self.final_answer.borrow()).to_owned();
        if answer.is_empty() { trim(&self.run_card.resolve_final_text("", None)).to_owned() } else { answer }
    }

    fn on_event(&self, event: EngineStreamEvent) {
        match &event {
            EngineStreamEvent::Session { session_id: Some(id) } if !id.is_empty() => {
                self.goal_session_id.borrow_mut().get_or_insert_with(|| id.clone());
                self.startup.resolve(());
            }
            EngineStreamEvent::Result(result) if !trim(&result.text).is_empty() => {
                self.final_answer.replace(result.text.clone());
            }
            _ => {}
        }
        let question = match &event {
            EngineStreamEvent::UserInputRequest { tool_input, request_id, session_id, .. } => {
                Some((tool_input.clone(), request_id.clone(), session_id.clone()))
            }
            _ => None,
        };
        drop(self.run_card.apply(event));
        if let Some((tool_input, request_id, session_id)) = question {
            // An autonomous goal turn has no host-side pending turn, and steering
            // could land in an ordinary turn attached to this pursuit. Present the
            // form without a steer path so the answer is admitted through the
            // conversation queue; the pursuit's own signal closes it on stop/replace.
            self.ask(UserInputRequest {
                request_id,
                session_id,
                abort_signal: Some(self.abort.signal()),
                is_current_turn: None,
                channel: self.input.channel.clone(),
                runtime: self.input.runtime.clone(),
                chat_id: self.normalized.chat_id.clone(),
                tool_input,
                answer_active_turn: None,
                conversation_key: Some(self.normalized.conversation_key.clone()),
                group: Some(self.normalized.bridge_chat_type == BridgeChatType::Group),
                reply_to: Some(self.normalized.message_id.clone()),
                reply_in_thread: self.normalized.in_thread(),
                locale: self.locale,
            });
        }
    }

    fn ask(&self, question: UserInputRequest) {
        let (state_dir, normalized, request_id) = (self.input.state_dir.clone(), self.normalized.clone(), question.request_id.clone());
        spawn(async move {
            let Err(error) = deliver_core_user_input_request(question).await else { return };
            let metadata = tb_js::obj! { "eventType": "user_input_request", "requestId" ?: request_id };
            let event = CoreTimelineInput {
                outcome: Some("error".to_owned()),
                detail: Some(redact_core_error_detail(&error)),
                metadata: metadata.as_object().cloned().unwrap_or_default(),
            };
            append_core_timeline_event(&state_dir, &normalized, TimelineEventType::EngineEventDeliveryFailed, event).await;
        });
    }

    async fn request_approval(&self, request: ApprovalRequest) -> Result<ApprovalDecision, JsError> {
        /// The run works again when the request ends, however it ends.
        struct Waiting(RunCard);
        impl Drop for Waiting {
            fn drop(&mut self) {
                self.0.set_phase(RunPhase::Working);
            }
        }
        self.run_card.set_phase(if request.tool_name == "AskUserQuestion" { RunPhase::WaitingAnswer } else { RunPhase::WaitingApproval });
        let _waiting = Waiting(self.run_card.clone());
        let normalized = &self.normalized;
        (self.input.request_approval)(ApprovalInput {
            channel: self.input.channel.clone(),
            runtime: self.input.runtime.clone(),
            chat_id: normalized.chat_id.clone(),
            conversation_key: Some(normalized.conversation_key.clone()),
            group: Some(normalized.bridge_chat_type == BridgeChatType::Group),
            requester_user_id: Some(normalized.bridge_user_id),
            reply_to: Some(normalized.message_id.clone()),
            reply_in_thread: normalized.in_thread(),
            locale: Some(self.locale),
            abort_signal: Some(request.abort_signal.clone().unwrap_or_else(|| self.abort.signal())),
            request,
            async_question: None,
            on_presented: None,
            on_submitted: None,
        })
        .await
    }
}

fn with_answer(answer: String, summary: String) -> String {
    if answer.is_empty() { summary } else { format!("{answer}\n\n---\n\n{summary}") }
}
