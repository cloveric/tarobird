//! Cards on their way to the Hub: the App's own card format, plus the record
//! of the run that a card shows.

use tb_core_api::{Card, RunBundle};
use tb_engine_kit::recorded_diff::summarize_recorded_changes;
use tb_js::json::{ValueExt, assign};
use tb_js::{JsError, Map, Res, Value, number, obj, schema, z};
use tb_protocol::background_task::background_task_schema;
use tb_protocol::background_task_group::{BACKGROUND_TASK_GROUP_CAPABILITY, background_task_group_source_schema};
use tb_protocol::engine_tasks::scoped_task_label_schema;
use tb_protocol::index::id_schema;
use tb_protocol::queue_notice::queue_notice_schema;
use tb_protocol::run::{
    RUN_CAPABILITY, RUN_SCOPES_CAPABILITY, RunPhase, RunSummary, ScopedJournal, any_run, is_run_active, native_run, run_outcome_hint_schema,
    run_summary_schema, scoped_journal,
};
use tb_protocol::run_changes::RUN_CHANGES_CAPABILITY;
use tb_protocol::run_plan::{public_plan_preview, run_plan_activity};
use tb_protocol::run_steer_marks::run_steer_marks_schema;
use tb_protocol::run_thinking::public_thinking_preview;
use tb_protocol::voice_presentation::transcription_state_schema;

use super::{GatewayChannel, blocks, is_type};
use crate::card_translator::translate_card;
use crate::run_writer::RunTarget;

/// What only the producer of a card may say about it. Always consumed:
/// translation would otherwise keep it as an unknown property and bypass the
/// Hub capability gate.
const PRODUCER_KEYS: [&str; 7] = ["appRunSegment", "appSteerMarks", "appBackgroundTask", "appScopedTask", "appScopedGroup", "appQueue", "appTranscription"];

schema! {
    fn run_segment_anchor() = z::object([
        ("afterMessageId", id_schema().optional()),
        ("afterActionId", id_schema().optional()),
        ("afterClientMsg", z::object([("userId", id_schema()), ("requestId", id_schema())]).strict().optional()),
    ])
    .strict();
    fn run_segment_schema() = run_segment_anchor()
        .extend([
            ("index", z::number().int().nonnegative()),
            ("continued", z::boolean().optional()),
            ("priorAnchors", z::array(run_segment_anchor()).max(64).optional()),
            ("fileMessageIds", z::array(id_schema()).optional()),
        ])
        .strict();
}

/// Lets the journal of a run continue once the card has been published, or
/// once that has failed.
#[derive(Default)]
pub(super) struct AfterPublish(Vec<Box<dyn FnOnce()>>);

impl Drop for AfterPublish {
    fn drop(&mut self) {
        for step in std::mem::take(&mut self.0) {
            step();
        }
    }
}

/// A card as a message block. Drop `after_publish` after publishing.
pub(super) struct PreparedCard {
    pub block: Value,
    pub after_publish: AfterPublish,
}

fn with_extra(block: &mut Value, extra: Map<String, Value>) {
    if extra.is_empty() {
        return;
    }
    match block.get_mut("extra").and_then(Value::as_object_mut) {
        Some(known) => assign(known, &extra),
        None => block["extra"] = Value::Object(extra),
    }
}

fn json_of<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or_default()
}

/// The summary, if it is one the App understands.
fn valid_summary(run: &RunBundle) -> Option<RunSummary> {
    run_summary_schema().accepts(&json_of(&run.summary)).then(|| run.summary.clone())
}

impl GatewayChannel {
    pub(super) async fn run_card(&self, card: Card, message_id: &str, conversation_id: &str) -> Res<PreparedCard> {
        let transport = &self.0.transport;
        let Value::Object(mut fallback) = card.body else { return Err(JsError::class(&["ZodError"], "Invalid card")) };
        let mut producer = Map::new();
        for key in PRODUCER_KEYS {
            if let Some(value) = fallback.shift_remove(key) {
                producer.insert(key.to_owned(), value);
            }
        }
        let known = |key: &str, schema: &z::Schema| producer.get(key).and_then(|value| schema.ok(value));
        // One diagnostic per card, not one stderr write for each nested property.
        let mut preserved = 0usize;
        let translated = translate_card(&Value::Object(fallback), |_| preserved += 1);
        if preserved > 0
            && let Some(warn) = &transport.options().on_warning
        {
            warn(&format!("card_property_preserved count={preserved}"));
        }
        let mut block = translated?;
        let mut extra = Map::new();
        if let Some(queue) = producer.get("appQueue") {
            // Do not reinterpret an unknown version as a historical queue notice.
            extra.insert("appQueue".into(), queue_notice_schema().ok(queue).unwrap_or_default());
        }
        if let Some(transcription) = producer.get("appTranscription") {
            extra.insert("appTranscription".into(), transcription_state_schema().ok(transcription).unwrap_or_default());
        }
        let background = known("appBackgroundTask", &background_task_schema());
        if let Some(background) = &background {
            extra.insert("backgroundTask".into(), background.clone());
        }
        if let Some(label) = known("appScopedTask", &scoped_task_label_schema()) {
            extra.insert("scopedTask".into(), label);
        }
        let mut after_publish = AfterPublish::default();
        let run = card.run.filter(|_| transport.supports(RUN_CAPABILITY));
        let scopes_supported = transport.supports(RUN_SCOPES_CAPABILITY);
        // Old clients must keep the static background report: nativeRun exposes
        // conversation-level stop controls that could cancel a newer foreground turn.
        let run = run.filter(|run| !run.background || scopes_supported);
        // Native process metadata is optional. Keep the original readable card if
        // it is malformed.
        let Some((run, mut summary)) = run.and_then(|run| valid_summary(&run).map(|summary| (run, summary))) else {
            with_extra(&mut block, extra);
            return Ok(PreparedCard { block, after_publish });
        };
        let active = is_run_active(summary.phase);
        let target = RunTarget { message_id: message_id.to_owned(), conversation_id: conversation_id.to_owned(), run_id: summary.id.clone() };
        // Malformed optional evidence must not swallow a readable response: the
        // details are then marked as unavailable.
        let writer = self.run_writer();
        match writer.capture(&target, run.entries.iter().filter(|entry| entry.scope.is_none())) {
            Ok(entries) => {
                let available = if active { !writer.unavailable(&target) } else { writer.flush(&target, entries.clone()).await };
                if !available {
                    summary.details_unavailable = Some(true);
                }
                if active {
                    let held = writer.hold_for_publication(&target, entries);
                    after_publish.0.push(Box::new(move || held.release()));
                }
            }
            Err(_) => summary.details_unavailable = Some(true),
        }
        let mut sync = None;
        if scopes_supported {
            let writer = self.scoped_run_writer();
            match writer.capture(&target, run.entries.iter().filter(|entry| entry.scope.is_some())) {
                Ok(scoped) => {
                    if writer.unavailable(&target) {
                        summary.details_unavailable = Some(true);
                    }
                    // Scope evidence never delays the final answer or blocks the primary
                    // writer. Its own durable queue drains after the body is published.
                    if !active && (!scoped.is_empty() || writer.has_pending(&target)) {
                        sync = Some(ScopedJournal { run_id: summary.id.clone(), revision: summary.revision, pending: true });
                    }
                    let held = writer.hold_for_publication(&target, scoped);
                    let (channel, target, revision) = (self.clone(), target.clone(), summary.revision);
                    after_publish.0.push(Box::new(move || {
                        held.release();
                        if active {
                            return;
                        }
                        // An acknowledgement updates only sync metadata, even after the UI's
                        // bounded catch-up window. Slow success is never reported as failure.
                        let completing = channel.clone();
                        channel.0.tasks.add(tb_js::Promise::start(async move {
                            let ok = writer.flush(&target, Vec::new()).await;
                            let _ = completing.settle_scoped_journal(&target, revision, ok).await;
                            Ok(())
                        }));
                    }));
                }
                Err(_) => summary.details_unavailable = Some(true),
            }
        }
        if !run.background {
            self.describe_run(&run, &summary, &mut extra);
        }
        if let Some(sync) = &sync {
            extra.insert("scopedJournal".into(), json_of(sync));
        }
        // A presentation hint for bound background reports only, bound to this
        // scoped summary. Each member keeps its own message, journal and status.
        let bound = run.background && background.as_ref().is_some_and(|task| task.str_prop("origin") == Some("bound"));
        if bound
            && transport.supports(BACKGROUND_TASK_GROUP_CAPABILITY)
            && let Some(mut group) = known("appScopedGroup", &background_task_group_source_schema())
        {
            group["runId"] = summary.id.as_str().into();
            extra.insert("backgroundTaskGroup".into(), group);
        }
        if !run.background {
            if let Some(segment) = known("appRunSegment", &run_segment_schema()) {
                extra.insert("nativeRunSegment".into(), segment);
            }
            // Where the owner's steers were taken in this live reply (see markSteer).
            if let Some(marks) = known("appSteerMarks", &run_steer_marks_schema()).filter(|marks| marks.as_array().is_some_and(|marks| !marks.is_empty())) {
                extra.insert("runSteerMarks".into(), marks);
            }
        }
        extra.insert(if run.background { "scopedRun" } else { "nativeRun" }.into(), json_of(&summary));
        with_extra(&mut block, extra);
        Ok(PreparedCard { block, after_publish })
    }

    /// The hints that a foreground card carries next to its summary.
    fn describe_run(&self, run: &RunBundle, summary: &RunSummary, extra: &mut Map<String, Value>) {
        let (id, revision, phase) = (summary.id.as_str(), summary.revision, summary.phase);
        if run.goal_turn_ended && phase == RunPhase::Done {
            extra.insert("goalTurnEnded".into(), obj! { "runId": id, "revision": revision });
        }
        if let Some(outcome) = &run.run_outcome {
            let hint = obj! {
                "runId": id, "revision": revision, "reason": outcome.reason.as_str(), "limitMinutes" ?: outcome.limit_minutes.map(number::to_value)
            };
            let stopped = if outcome.reason == "cancelled" { RunPhase::Stopped } else { RunPhase::Interrupted };
            if let Some(hint) = run_outcome_hint_schema().ok(&hint).filter(|_| phase == stopped) {
                extra.insert("runOutcome".into(), hint);
            }
        }
        if let Some(thinking) = public_thinking_preview(&run.entries, summary) {
            extra.insert("nativeRunThinking".into(), thinking);
        }
        if let Some(plan) = public_plan_preview(&run.entries, summary) {
            extra.insert("nativeRunPlan".into(), plan);
        }
        let complete = !is_run_active(phase) && summary.details_unavailable != Some(true);
        if complete && self.0.transport.supports(RUN_CHANGES_CAPABILITY) {
            let recorded = summarize_recorded_changes(&run.entries);
            let mut changes = obj! { "v": 1, "runId": id, "revision": revision, ..recorded.as_object().cloned().unwrap_or_default() };
            let unfinished = matches!(phase, RunPhase::Stopped | RunPhase::Error | RunPhase::Interrupted | RunPhase::Partial);
            if summary.truncated || unfinished {
                changes["partial"] = true.into();
            }
            extra.insert("runChanges".into(), changes);
        }
    }

    async fn settle_scoped_journal(&self, target: &RunTarget, revision: i64, ok: bool) -> Res {
        let (channel, target) = (self.clone(), target.clone());
        let message_id = target.message_id.clone();
        self.after_updates(&message_id, async move {
            let old = channel.message(&target.message_id).await?;
            if old.str_prop("conversationId") != Some(&target.conversation_id) || old.str_prop("status") == Some("deleted") {
                return Ok(());
            }
            let mut changed = false;
            let settled: Vec<Value> = blocks(&old).iter().map(|block| settle_block(block, &target.run_id, revision, ok, &mut changed)).collect();
            if !changed {
                return Ok(());
            }
            // Keep the current body and status, never replay the captured terminal
            // card over a newer publication or manufacture another reply.
            let message = channel
                .publish(obj! {
                    "id": old["id"].clone(), "conversationId": old["conversationId"].clone(), "blocks": settled,
                    "version": old.i64_prop("version").unwrap_or(0) + 1, "status": old["status"].clone(),
                    "runPlanRefresh" ?: run_plan_activity(&old).map(|_| true)
                })
                .await?;
            channel.remember_message(message);
            Ok(())
        })
        .await
    }

    pub(super) async fn publish_card_update(&self, message_id: &str, card: Card, run_plan_refresh: bool) -> Res {
        let (channel, id) = (self.clone(), message_id.to_owned());
        self.after_updates(message_id, async move {
            let old = channel.message(&id).await?;
            let status = card_status(&card);
            let prepared = channel.run_card(card, &id, old.str_prop("conversationId").unwrap_or("")).await?;
            let refresh =
                run_plan_refresh && old.str_prop("status") == Some("complete") && is_type(&prepared.block, "card") && native_run(&prepared.block).is_some();
            let message = channel
                .publish(obj! {
                    "id": id, "conversationId": old["conversationId"].clone(), "blocks": Value::Array(vec![prepared.block]),
                    "version": old.i64_prop("version").unwrap_or(0) + 1, "status": status, "runPlanRefresh" ?: refresh.then_some(true)
                })
                .await?;
            channel.remember_message(message);
            drop(prepared.after_publish);
            Ok(())
        })
        .await
    }
}

fn settle_block(block: &Value, run_id: &str, revision: i64, ok: bool, changed: &mut bool) -> Value {
    let run = Some(block).filter(|block| is_type(block, "card")).and_then(any_run);
    let Some(run) = run.filter(|run| run.id == run_id && run.revision == revision && !is_run_active(run.phase)) else {
        return block.clone();
    };
    let sync = scoped_journal(block, &run);
    if !sync.as_ref().is_some_and(|sync| sync.pending) && (ok || run.details_unavailable == Some(true)) {
        return block.clone();
    }
    *changed = true;
    let mut extra = Map::new();
    if let Some(sync) = sync {
        extra.insert("scopedJournal".into(), json_of(&ScopedJournal { pending: false, ..sync }));
    }
    if !ok {
        let key = if block["extra"].prop("scopedRun").is_some() { "scopedRun" } else { "nativeRun" };
        extra.insert(key.into(), json_of(&RunSummary { details_unavailable: Some(true), ..run }));
    }
    let mut block = block.clone();
    with_extra(&mut block, extra);
    block
}

/// `streaming` or `complete`. App delivery/stop confirmation remain active even
/// though the card itself has already ended its streaming presentation.
pub(super) fn card_status(card: &Card) -> &'static str {
    let status = |active: bool| if active { "streaming" } else { "complete" };
    if let Some(run) = &card.run
        && let Some(summary) = valid_summary(run)
    {
        // Read-only process reports must never activate the conversation composer,
        // including on older clients that only inspect the message envelope.
        return status(!run.background && is_run_active(summary.phase));
    }
    if let Some(transcription) = card.body.prop("appTranscription").and_then(|state| transcription_state_schema().ok(state)) {
        return status(transcription["active"] == true);
    }
    status(card.body.prop("config").and_then(|config| config.bool_prop("streaming_mode")) == Some(true))
}
