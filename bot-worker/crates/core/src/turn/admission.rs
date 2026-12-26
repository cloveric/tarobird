//! From the start of the queued job to the request that goes to the engine:
//! access, session and workspace of the conversation, commands. Also the
//! cleanup every admitted turn ends with.
use std::cell::RefCell;
use std::rc::Rc;

use crate::shared::engine_commands::is_command_stop;
use tb_cards::turn_termination::{CoreTurnTermination, classify_core_turn_termination};
use tb_core_api::{ActiveRun, RECEIPT_DEFERRED_ERROR, RunController, ServiceRuntime};
use tb_delivery::errors::{ErrorPhase, render_core_user_facing_error};
use tb_engine_api::{Engine, Locale};
use tb_engine_kit::env::Env;
use tb_js::{AbortController, JsError, Res, json, obj, path, time};
use tb_locale::core_locale::resolve_core_locale;
use tb_locale::host_t;
use tb_media::message_normalizer::{NormalizedBridgeMessage, build_core_conversation_key};
use tb_state::file_workflow_store::FileWorkflowStore;
use tb_state::session_store::{ResumeState, SessionRecord, SessionStore};
use tb_state::timeline_log::TimelineEventType;

use super::{Entry, Turn, TurnContext, TurnHooks, Workflow, record_outcome};
use crate::commands::{CommandInput, extract_core_message_body, handle_core_simple_command, is_core_local_engine_command};
use crate::shared_turn::{defer_core_queued_turn, denied_core_access_reply, settle_lingering_core_queue_card, transition_queued_core_card_to_started};
use tb_bus::bus::{BusCommandInput, RunSlot, claim_core_run_slot, handle_core_agent_bus_run, handle_core_crew_workflow};
use tb_config::instance_config::{InstanceConfig, load_instance_config};
use tb_delivery::files::{cleanup_core_message_artifacts, core_inbound_retention_days};
use tb_delivery::redaction::redact_core_error_detail;
use tb_runtime::conversation_resume::{
    config_resume, delete_legacy_resume, has_conversation_resume, migrate_legacy_conversation_resume, resolve_conversation_resume,
    resolve_conversation_turn_workspace, session_resume,
};

/// `resolveEngineWorkspace`: asked again right before the engine starts.
pub(super) struct EngineWorkspace {
    state_dir: String,
    config: InstanceConfig,
    configured: Option<String>,
    workspace_override: Option<String>,
}

impl EngineWorkspace {
    pub(super) async fn resolve(&self) -> Res<Option<String>> {
        let configured = || async { Ok(self.configured.clone()) };
        resolve_conversation_turn_workspace(&self.state_dir, &self.config, configured, self.workspace_override.as_deref()).await
    }

    /// What commands use when they need no engine folder of their own.
    fn for_commands(&self, cfg: &InstanceConfig) -> Option<String> {
        let resumed = self.config.resume.as_ref().map(|resume| resume.workspace_path.clone());
        self.workspace_override.clone().or(resumed).or_else(|| self.configured.clone()).or_else(|| cfg.workspace_path.clone())
    }
}

/// What a message that may run knows about its conversation.
struct Admitted {
    cfg: InstanceConfig,
    conversation_resume: Option<ResumeState>,
    workspace: Rc<EngineWorkspace>,
    command_text: String,
}

/// Claim the conversation's activeRuns slot — or, when a live /goal pursuit
/// holds it, ATTACH this turn to the pursuit instead (`claim_core_run_slot` /
/// `CoreGoalRunController` document the full design). An ordinary message used
/// to abort the goal watcher here, whose abort path cleared the goal — a casual
/// "how's it going?" silently killed the pursuit. Now:
/// - the pursuit keeps the slot and its goalWatch handle for its whole life;
/// - this turn runs on its OWN controller (attached, not slotted);
/// - /stop or a stop button abort() the slot's controller, which routes to
///   this attached turn first and to the pursuit only when nothing else runs;
/// - /goal clear (abortGoal) still always ends the pursuit.
struct TurnSlot {
    runtime: ServiceRuntime,
    conversation_key: String,
    message_id: String,
    task_controller: Option<AbortController>,
    claimed: RefCell<Option<(Rc<ActiveRun>, RunSlot)>>,
}

impl TurnSlot {
    /// `activateRun`
    fn activate(&self) -> Rc<ActiveRun> {
        if let Some((run, _)) = &*self.claimed.borrow() {
            return run.clone();
        }
        let run = Rc::new(ActiveRun { abort_controller: self.task_controller.clone().unwrap_or_default().into(), ..ActiveRun::default() });
        run.started_at.set(Some(time::now_ms()));
        run.source_message_id.replace(Some(self.message_id.clone()));
        let slot = claim_core_run_slot(&self.runtime, &self.conversation_key, run.clone(), false);
        self.claimed.replace(Some((run.clone(), slot)));
        run
    }

    /// Guarded release: detaches from a /goal pursuit when attached, and
    /// deletes the slot only while this turn still owns it (a newer claim is
    /// never clobbered).
    fn release(&self) {
        let claim = self.claimed.take();
        drop(claim);
    }
}

/// `chatQueue.pausedUntil`: the conversation is held while it is changed.
async fn wait_while_paused(runtime: &ServiceRuntime, conversation_key: &str) -> Res {
    while let Some(pause) = runtime.chat_queue.paused_until(conversation_key) {
        pause.await?;
    }
    Ok(())
}

pub(super) async fn run(input: TurnContext, normalized: NormalizedBridgeMessage, hooks: TurnHooks) -> Res<bool> {
    let group_task = normalized.group_task.as_ref().map(|task| task.controller.clone());
    let task_controller = group_task.or_else(|| normalized.teamwork_controller.clone());
    let cancelled = |input: &TurnContext| {
        let cancelled = task_controller.as_ref().is_some_and(|controller| controller.signal().is_aborted());
        if cancelled {
            record_outcome(&input.channel, "cancelled");
        }
        cancelled
    };
    if cancelled(&input) {
        return Ok(true);
    }
    input.timeline(&normalized, TimelineEventType::TurnStarted, Entry::default().metadata(obj! { "phase": "queued-job" })).await;
    let cfg = load_instance_config(&input.state_dir).await;
    let locale = resolve_core_locale(&input.state_dir).await;
    if !has_access(&input, &normalized, locale).await? {
        return Ok(true);
    }
    let admitted = admit(&input, &normalized, cfg).await?;
    // Final admission boundary after all async startup preparation (config,
    // access, conversation prepare RPC, session reads) and before any command
    // or engine side effect starts.
    input.defer_new_input(&normalized).await?;
    if cancelled(&input) {
        return Ok(true);
    }

    let slot = Rc::new(TurnSlot {
        runtime: input.runtime.clone(),
        conversation_key: normalized.conversation_key.clone(),
        message_id: normalized.message_id.clone(),
        task_controller,
        claimed: RefCell::default(),
    });
    let workflow = Rc::new(Workflow::default());
    let message_id = normalized.message_id.clone();
    let (channel, runtime, state_dir) = (input.channel.clone(), input.runtime.clone(), input.state_dir.clone());
    let result = run_admitted(input, normalized, hooks, admitted, locale, &slot, &workflow).await;

    let record_id = workflow.record_id.take();
    if let Some(record_id) = record_id.filter(|id| !id.is_empty()) {
        let _ = FileWorkflowStore::new(&state_dir).settle_processing(&record_id, workflow.outcome.get()).await;
    }
    slot.release();
    // A "queued" card is normally taken over by the run card, whose creation
    // deletes this entry. If it's still tracked, the task finished via an
    // early-return path that never reached that hand-off — most commonly a queued
    // slash command (e.g. /effort max) — so settle the now-stale card instead of
    // leaving it stuck on "排队中" with dead Cancel/Wait buttons. The task's real
    // outcome was already posted as its own message.
    if let Some(queued) = runtime.queue_cards.take(&message_id) {
        settle_lingering_core_queue_card(&channel, &queued).await;
    }
    let _ = cleanup_core_message_artifacts(&state_dir, &message_id, core_inbound_retention_days(&Env::current())).await;
    result
}

/// `false`: the conversation or user has no access and was told so.
async fn has_access(input: &TurnContext, normalized: &NormalizedBridgeMessage, locale: Locale) -> Res<bool> {
    let Some(text) = denied_core_access_reply(&input.bridge, normalized, locale).await? else { return Ok(true) };
    input.defer_new_input(normalized).await?;
    record_outcome(&input.channel, "failed");
    input.reply_text(normalized, text).await?;
    input.timeline(normalized, TimelineEventType::TurnCompleted, Entry::outcome("denied").detail("access denied")).await;
    Ok(false)
}

/// Prepares the conversation and finds out which session and workspace its
/// turn continues.
async fn admit(input: &TurnContext, normalized: &NormalizedBridgeMessage, mut cfg: InstanceConfig) -> Res<Admitted> {
    let (state_dir, conversation_key) = (input.state_dir.as_str(), normalized.conversation_key.as_str());
    let store = SessionStore::new(&path::join(&[state_dir, "session.json"]));
    let mut legacy = cfg.resume.take().as_ref().map(session_resume);
    if let Some(resume) = &legacy
        && migrate_legacy_conversation_resume(&store, Some(resume)).await?
    {
        delete_legacy_resume(state_dir, resume.session_id.clone()).await?;
        legacy = None;
    }
    wait_while_paused(&input.runtime, conversation_key).await?;
    let prepared = match input.channel.prepare_conversation(&normalized.chat_id).await {
        Ok(prepared) => prepared,
        Err(error) => return Err(conversation_not_prepared(input, normalized, error).await),
    };
    let session = store.find_by_conversation_key_safe(conversation_key).await?;
    let conversation_resume = match session.warning {
        Some(_) => None,
        None => resolve_conversation_resume(session.record.as_ref(), legacy.as_ref()),
    };
    if let (Some(resume), Some(record)) = (&conversation_resume, session.record)
        && !has_conversation_resume(Some(&record))
    {
        store.upsert(SessionRecord { resume: Some(Some(resume.clone())), ..record }).await?;
        delete_legacy_resume(state_dir, resume.session_id.clone()).await?;
    }
    cfg.resume = conversation_resume.clone().map(config_resume);
    let bound = prepared.filter(|_| cfg.engine == Engine::Claude);
    let (turn_config, configured) = match bound {
        None => (cfg.clone(), normalized.workspace_override.clone()),
        Some(bound) => {
            let session = store.find_by_conversation_key_safe(&build_core_conversation_key(&bound.conversation_id, None)).await?;
            let resume = match session.warning {
                Some(_) => None,
                None => resolve_conversation_resume(session.record.as_ref(), None),
            };
            (InstanceConfig { resume: resume.map(config_resume), ..cfg.clone() }, bound.workspace_path)
        }
    };
    let workspace =
        Rc::new(EngineWorkspace { state_dir: state_dir.to_owned(), config: turn_config, configured, workspace_override: input.workspace_override.clone() });
    wait_while_paused(&input.runtime, conversation_key).await?;
    Ok(Admitted { cfg, conversation_resume, workspace, command_text: extract_core_message_body(&normalized.text) })
}

/// The Hub could not open the conversation. Nothing has started, so the queued
/// card and the downloads go as well.
async fn conversation_not_prepared(input: &TurnContext, normalized: &NormalizedBridgeMessage, error: JsError) -> JsError {
    if error.is(RECEIPT_DEFERRED_ERROR) {
        return defer_core_queued_turn(input, normalized).await;
    }
    record_outcome(&input.channel, "failed");
    let entry = Entry::outcome("error").detail(redact_core_error_detail(&error)).metadata(obj! { "phase": "conversation-prepare" });
    input.timeline(normalized, TimelineEventType::TurnCompleted, entry).await;
    if let Some(queued) = input.runtime.queue_cards.take(&normalized.message_id) {
        settle_lingering_core_queue_card(&input.channel, &queued).await;
    }
    let _ = cleanup_core_message_artifacts(&input.state_dir, &normalized.message_id, core_inbound_retention_days(&Env::current())).await;
    error
}

/// Everything the cleanup of `run` follows.
async fn run_admitted(
    input: TurnContext,
    mut normalized: NormalizedBridgeMessage,
    hooks: TurnHooks,
    admitted: Admitted,
    locale: Locale,
    slot: &Rc<TurnSlot>,
    workflow: &Rc<Workflow>,
) -> Res<bool> {
    let Admitted { cfg, conversation_resume, workspace, command_text } = admitted;
    let bus_input = BusCommandInput {
        channel: input.channel.clone(),
        bridge: input.bridge.clone(),
        runtime: input.runtime.clone(),
        state_dir: input.state_dir.clone(),
        instance_name: input.instance_name.clone(),
        request_approval: hooks.request_approval(),
    };
    // Never falls through to slash commands or an ordinary chat turn.
    if normalized.agent_bus.is_some() {
        let slot = slot.clone();
        let activate_run: Rc<dyn Fn() -> RunController> = Rc::new(move || slot.activate().abort_controller.clone());
        let handled = handle_core_agent_bus_run(bus_input, &normalized, activate_run).await?;
        record_outcome(&input.channel, "completed");
        return Ok(handled);
    }
    let own_input = normalized.bot_source.is_none() && normalized.group_discussion.is_none();
    let command_signal = is_core_local_engine_command(&command_text).then(|| slot.activate().abort_controller.signal());
    if own_input {
        let engine_workspace = workspace.clone();
        let command = CommandInput {
            channel: input.channel.clone(),
            bridge: input.bridge.clone(),
            runtime: input.runtime.clone(),
            state_dir: input.state_dir.clone(),
            instance_name: input.instance_name.clone(),
            request_approval: hooks.request_approval(),
            require_mention_in_group: input.require_mention_in_group,
            abort_signal: command_signal,
            conversation_resume: Some(conversation_resume.map(|resume| json!(resume))),
            is_current_goal_session: None,
            workspace_override: workspace.for_commands(&cfg),
            resolve_engine_workspace: Some(Rc::new(move || {
                let workspace = engine_workspace.clone();
                Box::pin(async move { workspace.resolve().await })
            })),
            create_run_card: Some(hooks.create_run_card()),
        };
        // `/goal` may turn the message into the native command and go on.
        match handle_core_simple_command(&command, &mut normalized, &command_text).await {
            Ok(false) => {}
            Ok(true) => {
                record_outcome(&input.channel, "completed");
                return Ok(true);
            }
            Err(error) => {
                let signal = command.abort_signal.as_ref();
                if signal.is_none() || !is_command_stop(&error, signal) {
                    return Err(error);
                }
                let stopped = classify_core_turn_termination(&error, signal) == CoreTurnTermination::Interrupted;
                record_outcome(&input.channel, if stopped { "cancelled" } else { "failed" });
                let outcome = if stopped { "interrupted" } else { "error" };
                input.timeline(&normalized, TimelineEventType::TurnCompleted, Entry::outcome(outcome)).await;
                let text = if stopped { host_t!(locale, "已停止。") } else { render_core_user_facing_error(&error, ErrorPhase::Engine, locale) };
                input.reply_text(&normalized, text).await?;
                return Ok(true);
            }
        }
    }
    input.defer_new_input(&normalized).await?;

    let run = slot.activate();
    transition_queued_core_card_to_started(&input.channel, &input.runtime, &normalized, locale).await;
    let signal = run.abort_controller.signal();
    if own_input && handle_core_crew_workflow(bus_input, Some(signal.clone()), &normalized, &command_text).await? {
        record_outcome(&input.channel, "completed");
        return Ok(true);
    }

    let teamwork_input = normalized.teamwork_controller.is_some() || normalized.teamwork_turn.is_some() || normalized.teamwork_background;
    let workflow = workflow.clone();
    let turn = Rc::new(Turn { input, hooks, normalized, cfg, locale, teamwork_input, command_text, workspace, workflow, run, signal });
    turn.answer().await
}
