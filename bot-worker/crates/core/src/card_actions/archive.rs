//! The button that goes on with an uploaded archive.
use std::rc::Rc;
use tb_core_api::RunController;
use tb_engine_api::{EngineStreamEvent, Locale};
use tb_js::string::len16;
use tb_js::{JsError, Map, Res, Value, fs, obj};
use tb_locale::host_t;
use tb_media::message_normalizer::stable_core_numeric_id;
use tb_state::file_workflow::{ArchiveContinueInput, FileWorkflowResult, prepare_archive_continue_workflow};
use tb_state::file_workflow_store::{FileWorkflowOutcome, FileWorkflowStatus, FileWorkflowStore};

use super::CardActionInput;
use super::choice::{Progress, card_turn, claim_core_choice_card, final_text, receipt_card, settle_tapped_card};
use super::common::{ActionEvent, object};
use super::turn::{CardTurn, RunningTurn, event_sink, report_exhausted_budget, user_facing};
use crate::run_card::FinishOptions;
use tb_cards::card_renderer::clean_card_text;
use tb_cards::scoped_run_presentation::ScopedRunPresentation;
use tb_cards::turn_termination::{CoreTurnTermination, classify_core_turn_termination};
use tb_delivery::delivery::{deliver_core_response, has_core_post_turn_delivery, reply_options, send_core_markdown};
use tb_delivery::engine_question::{EngineQuestion, deliver_engine_question};
use tb_delivery::redaction::redact_core_error_detail;
use tb_runtime::bridge_turn::{check_budget_availability, record_bridge_turn_usage, record_failed_turn_usage};
use tb_runtime::timeline_events::should_persist_engine_timeline_event;

const ACTION: &str = "continue_archive";

fn render_core_archive_continuation_submitted_card(locale: Locale) -> Value {
    let body = "✅ 请求已进入队列，正在检查压缩包状态。无需再次点击或输入 `/continue`；若可继续分析，结果会随后自动回复。";
    receipt_card(&host_t!(locale, "已收到继续请求"), host_t!(locale, body))
}

pub(super) async fn handle_continue_archive(
    input: &CardActionInput,
    upload_id: &str,
    conversation_key: &str,
    group: bool,
    locale: Locale,
    reply_in_thread: bool,
) -> Res<bool> {
    let Some(turn) = card_turn(input, conversation_key, group, reply_in_thread, locale) else { return Ok(false) };
    if !input.ensure_access(conversation_key, group, reply_in_thread, ACTION).await? {
        return Ok(true);
    }
    let Some(card) = claim_core_choice_card(&input.runtime, &input.event.message_id, &host_t!(locale, "继续分析")) else {
        // The first tap already owns this archive continuation. Acknowledge any
        // repeated callback without enqueueing a duplicate analysis turn.
        return Ok(true);
    };
    turn.scope.input_received(ACTION, obj! { "uploadId": upload_id }).await;
    let fallback = host_t!(locale, "已收到继续请求，正在检查压缩包状态；无需再次输入 /continue。");
    settle_tapped_card(input, &card, render_core_archive_continuation_submitted_card(locale), fallback, reply_in_thread, locale);

    // The callback must return before the archive turn finishes. Otherwise the
    // tap times out, leaves the button live, and the user reasonably sends a
    // second /continue that only queues behind this already-running turn. The
    // conversation queue still preserves execution order.
    let upload_id = upload_id.to_owned();
    turn.enqueue(ACTION, move |turn| Box::pin(run_core_archive_continue_card_action(turn, upload_id)));
    Ok(true)
}

/// What the end of an archive turn needs, however far the turn got.
struct ArchiveProgress {
    turn: Progress,
    run_card_finished: bool,
    budget_usd: Option<f64>,
    scoped_runs: Option<Rc<ScopedRunPresentation>>,
    workflow_record_id: Option<String>,
    workflow_outcome: FileWorkflowOutcome,
}

async fn run_core_archive_continue_card_action(turn: CardTurn, upload_id: String) {
    let controller = RunController::default();
    let mut progress = ArchiveProgress {
        turn: Progress::default(),
        run_card_finished: false,
        budget_usd: None,
        scoped_runs: None,
        workflow_record_id: None,
        workflow_outcome: FileWorkflowOutcome::NotStarted,
    };
    if let Err(error) = archive_turn(&turn, &upload_id, &controller, &mut progress).await {
        if let Some(generated) = &progress.turn.generated {
            report_undelivered(&turn, &upload_id, &progress, generated, &error).await;
        } else {
            report_engine_failure(&turn, &upload_id, &controller, &progress, &error).await;
        }
    }
    if let Some(scoped_runs) = &progress.scoped_runs {
        scoped_runs.mark_foreground_ended();
    }
    if let Some(record_id) = &progress.workflow_record_id {
        let _ = FileWorkflowStore::new(&turn.scope.state_dir).settle_processing(record_id, progress.workflow_outcome).await;
    }
    // Release the slot only if a newer run hasn't already replaced it.
    drop(progress.turn.slot);
}

fn upload_metadata(upload_id: &str, workflow_record_id: Option<&str>) -> Map<String, Value> {
    object(obj! { "uploadId": upload_id, "workflowRecordId" ?: workflow_record_id })
}

/// The engine answered, but not all of the answer was delivered.
async fn report_undelivered(turn: &CardTurn, upload_id: &str, progress: &ArchiveProgress, generated: &str, error: &JsError) {
    let (card, locale) = (progress.turn.run_card.as_ref(), turn.locale);
    if let Some(card) = card.filter(|_| !progress.run_card_finished) {
        let notice = host_t!(locale, "结果已生成，但附件或后续内容交付失败。");
        let _ = card.fail_delivery(&clean_card_text(generated, locale), &notice).await;
    }
    let mut metadata = upload_metadata(upload_id, progress.workflow_record_id.as_deref());
    metadata.insert("phase".to_owned(), "post-engine".into());
    let detail = Some(redact_core_error_detail(error));
    turn.scope.turn_completed(ActionEvent { action: ACTION, outcome: Some("partial"), detail, metadata }).await;
    if card.is_none() {
        let _ = turn.send(user_facing(error, locale)).await;
    }
}

async fn report_engine_failure(turn: &CardTurn, upload_id: &str, controller: &RunController, progress: &ArchiveProgress, error: &JsError) {
    record_failed_turn_usage(&turn.scope.state_dir, error, progress.budget_usd).await;
    let card = progress.turn.run_card.as_ref();
    let outcome = match classify_core_turn_termination(error, Some(&controller.signal())) {
        CoreTurnTermination::Interrupted => {
            if let Some(card) = card {
                let _ = card.interrupt(None).await;
            }
            "interrupted"
        }
        CoreTurnTermination::RuntimeLimit { minutes } => {
            if let Some(card) = card {
                let _ = card.runtime_limit(minutes).await;
            }
            "runtime_limit"
        }
        CoreTurnTermination::IdleTimeout { minutes } => {
            if let Some(card) = card {
                let _ = card.idle_timeout(minutes).await;
            }
            "idle_timeout"
        }
        CoreTurnTermination::Error => {
            let partial = match card {
                Some(card) => card.fail(&user_facing(error, turn.locale)).await.unwrap_or(false),
                None => false,
            };
            if partial { "partial" } else { "error" }
        }
    };
    let metadata = upload_metadata(upload_id, progress.workflow_record_id.as_deref());
    let detail = Some(redact_core_error_detail(error));
    turn.scope.turn_completed(ActionEvent { action: ACTION, outcome: Some(outcome), detail, metadata }).await;
    if card.is_none() {
        let _ = turn.send(user_facing(error, turn.locale)).await;
    }
}

/// The archive waits for nothing: says so without an engine turn.
async fn answer_without_turn(turn: &CardTurn, upload_id: &str, detail: &str, text: &str) {
    let scope = &turn.scope;
    let metadata = upload_metadata(upload_id, None);
    scope.turn_completed(ActionEvent { action: ACTION, outcome: Some("noop"), detail: Some(detail.to_owned()), metadata }).await;
    let options = reply_options(Some(&scope.reply_to), turn.reply_in_thread);
    let _ = send_core_markdown(&turn.channel, &scope.chat_id, text, options).await;
}

async fn archive_turn(turn: &CardTurn, upload_id: &str, controller: &RunController, progress: &mut ArchiveProgress) -> Res {
    let (scope, locale) = (&turn.scope, turn.locale);
    let state_dir = &scope.state_dir;
    let workflow = prepare_archive_continue_workflow(ArchiveContinueInput {
        state_dir,
        chat_id: stable_core_numeric_id(&scope.conversation_key),
        text: &format!("/continue --upload {upload_id}"),
        locale: Some(locale.as_str()),
        reply_message_id: None,
    })
    .await?;
    let (text, files, workflow_record_id) = match workflow {
        None => {
            let text = host_t!(locale, "这个压缩包已不在等待继续分析。");
            answer_without_turn(turn, upload_id, "archive no longer awaiting continuation", &text).await;
            return Ok(());
        }
        Some(FileWorkflowResult::Reply { text, .. }) => {
            answer_without_turn(turn, upload_id, "archive continuation returned without engine turn", &text).await;
            return Ok(());
        }
        Some(FileWorkflowResult::Direct { text, files, workflow_record_id, .. }) => (text, files, workflow_record_id),
    };
    progress.workflow_record_id = Some(workflow_record_id.clone());
    let metadata = upload_metadata(upload_id, Some(&workflow_record_id));
    let settings = turn.settings().await?;
    progress.budget_usd = settings.config.budget_usd;
    // Enforce the spend budget before running the engine (parity with the
    // message-turn and bus entry points).
    if let Some(exhausted) = check_budget_availability(state_dir, progress.budget_usd, locale).await? {
        report_exhausted_budget(turn, ACTION, exhausted.message, metadata).await;
        return Ok(());
    }
    fs::mkdir_all(turn.output_dir(), None).await?;
    progress.turn.slot = Some(turn.claim(controller));
    let running = turn.clone().start(ACTION, metadata.clone(), controller, settings).await?;
    progress.turn.run_card = running.run_card.clone();
    progress.scoped_runs = Some(running.scoped_runs.clone());
    controller.signal().throw_if_aborted()?;
    let card = running.run_card.as_ref();
    if let Some(card) = card {
        card.begin_answer_attempt();
    }
    progress.workflow_outcome = FileWorkflowOutcome::Failed;
    let handler = running.clone();
    let on_engine_event = event_sink(move |event| handle_engine_event(handler.clone(), event));
    let result = turn.bridge.handle_authorized_message(running.input(text, files, on_engine_event)).await?.response;
    progress.turn.generated = Some(result.text.clone());
    record_bridge_turn_usage(state_dir, result.usage.as_ref(), progress.budget_usd).await?;
    let generated = final_text(&running, &result.text, result.segment).await?;
    progress.turn.generated = Some(generated.clone());
    let response_chars = len16(&generated);

    // The App shows an answer of any length in one card, so there are no
    // continuation cards.
    let needs_delivery_phase = has_core_post_turn_delivery(&generated);
    let card_text = if card.is_some() { clean_card_text(&generated, locale) } else { String::new() };
    let shown = match card {
        Some(card) if needs_delivery_phase => card.begin_delivery(&card_text).await?.shown,
        Some(card) => {
            let finished = card.finish(&card_text, FinishOptions::default()).await?;
            progress.run_card_finished = true;
            finished.shown
        }
        None => false,
    };
    let delivery = deliver_core_response(running.delivery(Some(scope.reply_to.clone()), generated, !shown)).await?;
    if let Some(card) = card.filter(|_| needs_delivery_phase) {
        if delivery.ok {
            card.finish(&card_text, FinishOptions::default()).await?;
        } else {
            card.fail_delivery(&card_text, &host_t!(locale, "结果已生成，但附件或后续内容未确认送达。")).await?;
        }
        progress.run_card_finished = true;
    }
    progress.workflow_outcome = if delivery.ok { FileWorkflowOutcome::Delivered } else { FileWorkflowOutcome::Failed };
    let mut metadata = metadata;
    metadata.insert("responseChars".to_owned(), response_chars.into());
    let outcome = Some(if delivery.ok { "success" } else { "partial" });
    scope.turn_completed(ActionEvent { action: ACTION, outcome, detail: None, metadata }).await;
    let status = if delivery.ok { FileWorkflowStatus::Completed } else { FileWorkflowStatus::Failed };
    FileWorkflowStore::new(state_dir).update(&workflow_record_id, move |record| record.status = status).await?;
    Ok(())
}

async fn handle_engine_event(running: RunningTurn, event: EngineStreamEvent) -> Res {
    if let EngineStreamEvent::Scoped(_) = &event {
        return running.apply_scoped(&event).await;
    }
    let stored = should_persist_engine_timeline_event(&event);
    if let Some(card) = &running.run_card {
        if matches!(&event, EngineStreamEvent::EngineRetry { status, .. } if status == "retrying") {
            card.begin_answer_attempt();
        }
        // Nothing but the card wants the parts of a stream.
        if !stored {
            return card.apply(event).await;
        }
        if !matches!(&event, EngineStreamEvent::TaskNotification(task) if task.suppress_user_delivery == Some(true)) {
            card.apply(event.clone()).await?;
        }
    }
    if stored {
        running.persist(&event).await;
    }
    let turn = &running.turn;
    if let EngineStreamEvent::UserInputRequest { .. } = &event {
        let question = EngineQuestion {
            bridge: turn.bridge.clone(),
            channel: turn.channel.clone(),
            runtime: turn.runtime.clone(),
            chat_id: turn.scope.chat_id.clone(),
            conversation_key: turn.scope.conversation_key.clone(),
            group: Some(turn.scope.group),
            reply_to: Some(turn.scope.reply_to.clone()),
            reply_in_thread: turn.reply_in_thread,
            locale: turn.locale,
            is_current_turn: running.is_current_turn(),
            abort_signal: Some(running.controller.signal()),
        };
        return deliver_engine_question(&event, question).await.map(drop);
    }
    let EngineStreamEvent::TaskNotification(task) = &event else { return Ok(()) };
    if task.settles_current_turn == Some(true) || task.suppress_user_delivery == Some(true) {
        running.finish_scoped(task).await;
    } else {
        running.deliver_background(task).await;
    }
    Ok(())
}
