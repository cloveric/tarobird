//! From the engine's answer to what the user has: the durable obligation, the
//! run card, usage, files and the end of the recovery task.
use tb_js::string::len16;
use tb_js::{JsError, Promise, Res, obj};
use tb_locale::host_t;
use tb_media::channel_profile::{FinalDelivery, with_final_delivery};
use tb_state::delivery_obligation_store::{
    delivery_ledger_enabled, mark_delivery_attempting, mark_delivery_delivered, mark_delivery_failed, record_delivery_obligation,
};
use tb_state::file_workflow_store::{FileWorkflowOutcome, FileWorkflowStatus, FileWorkflowStore};
use tb_state::timeline_log::TimelineEventType;

use super::Entry;
use super::engine_turn::{Answer, EngineTurn};
use super::repair::paragraphs;
use crate::run_card::{FinishOptions, RunCard, RunFinishReason, RunFinishResult};
use crate::shared_turn::claude_goal_receipt_text;
use tb_cards::card_renderer::clean_card_text;
use tb_delivery::delivery::{DeliverResponse, DeliveryResult, deliver_core_response, has_core_post_turn_delivery, reply_to_message};
use tb_delivery::errors::{ErrorPhase, render_core_user_facing_error};
use tb_runtime::bridge_turn::record_bridge_turn_usage;

fn reason_name(reason: RunFinishReason) -> &'static str {
    match reason {
        RunFinishReason::Fit => "fit",
        RunFinishReason::TooBig => "too-big",
        RunFinishReason::FreshCard => "fresh-card",
        RunFinishReason::UpdateFailed => "update-failed",
    }
}

impl EngineTurn {
    /// Ids of the files published on their own in this turn, for its card.
    fn confirmed_file_ids(&self) -> Option<Vec<String>> {
        self.confirmed_files.borrow().as_ref().map(|files| files.iter().cloned().collect())
    }

    pub(super) async fn deliver(&self, answer: Answer) -> Res<bool> {
        let (turn, progress) = (&self.turn, &self.progress);
        let (input, normalized) = (&turn.input, &turn.normalized);
        let Answer { response, recovered_error, delivery_preflight_failed } = answer;
        let mut text = response.text;
        let (goal_turn_ended, goal_receipt) = (progress.goal.turn_ended(), progress.goal.receipt());
        if goal_turn_ended || goal_receipt.is_some() {
            // Ending a Claude turn does not prove the native condition was met.
            // Keep receipts in the delivered answer, including the no-card path.
            if let Some(run_card) = &self.run_card {
                run_card.set_goal_objective("");
            }
            text = paragraphs([&text, &claude_goal_receipt_text(goal_receipt.as_ref(), turn.locale)]);
        }
        progress.completed_engine_text.replace(Some(text.clone()));
        if delivery_ledger_enabled() {
            // Durable delivery obligation: the engine's answer now exists only in
            // memory. If the process dies before platform ACK, the next boot
            // redelivers it (state/delivery-obligation-store.ts).
            let id = record_delivery_obligation(&input.state_dir, self.obligation(&reply_to_message(normalized), text.clone())).await;
            progress.obligation_id.replace(id);
        }
        let obligation = progress.obligation_id.borrow().clone();
        // The card shows the CLEANED text (tags stripped, headings downgraded);
        // the delivery below still gets the raw text so file/image tags are
        // actually processed.
        let card_text = if self.run_card.is_some() { clean_card_text(&text, turn.locale) } else { text.clone() };
        let post_turn_delivery = has_core_post_turn_delivery(&text);
        // Anything after this point can fail before the artifact pipeline runs
        // (for example usage-ledger persistence). Keep the obligation recoverable
        // until every requested post-turn delivery has a definite acknowledgement.
        progress.obligation_requires_recovery.set(post_turn_delivery);
        if let Some(id) = &obligation {
            // From here on the platform may have (part of) the answer — a crash
            // past this point redelivers WITH the recovered-reply marker.
            mark_delivery_attempting(&input.state_dir, id).await;
        }
        // The model calls were billed, also when the delivery fails or the Bot stops meanwhile.
        let usage_recorded = Promise::start({
            let (state_dir, usage, budget_usd) = (input.state_dir.clone(), response.usage.clone(), turn.cfg.budget_usd);
            async move { record_bridge_turn_usage(&state_dir, usage.as_ref(), budget_usd).await.map(drop) }
        });
        let shown = match &self.run_card {
            None => None,
            Some(run_card) if post_turn_delivery => Some(run_card.begin_delivery(&card_text).await),
            Some(run_card) => {
                let options = FinishOptions { goal_turn_ended, file_message_ids: Some(self.confirmed_file_ids().unwrap_or_default()) };
                Some(run_card.finish(&card_text, options).await)
            }
        };
        let shown = match shown.transpose() {
            Ok(shown) => shown,
            Err(card_error) => {
                // Keep the slot until the write finishes. Preserve the original
                // delivery error if the write also fails.
                let _ = usage_recorded.await;
                return Err(card_error);
            }
        };
        progress.run_card_finished.set(self.run_card.is_some() && !post_turn_delivery);
        let shown_in_card = shown.as_ref().is_some_and(|result| result.shown);
        if shown_in_card {
            progress.answer_visible_to_user.set(true);
        }
        usage_recorded.await?;

        let (delivery, file_message_ids) = self.deliver_attachments(&text, !shown_in_card).await?;
        progress.obligation_requires_recovery.set(!delivery.ok);
        if delivery.text_delivered {
            progress.answer_visible_to_user.set(true);
        }
        if let Some(id) = &obligation {
            if delivery.ok {
                mark_delivery_delivered(&input.state_dir, id).await;
            } else {
                mark_delivery_failed(&input.state_dir, id, Some("post-turn delivery remained unconfirmed")).await;
            }
        }
        let failed = delivery_preflight_failed || !delivery.ok;
        turn.workflow.outcome.set(if failed { FileWorkflowOutcome::Failed } else { FileWorkflowOutcome::Delivered });
        if !delivery.ok {
            let entry = Entry::outcome("error").detail("post_turn_delivery_unconfirmed").metadata(obj! { "phase": "post-engine" });
            turn.timeline(TimelineEventType::EngineEventDeliveryFailed, entry).await;
        }
        self.settle_workflow(failed).await?;

        let finished = match (&self.run_card, shown) {
            (Some(run_card), Some(_)) if post_turn_delivery => {
                let options = FinishOptions { goal_turn_ended, file_message_ids: Some(file_message_ids) };
                Some(self.finish_after_delivery(run_card, &card_text, delivery.ok, recovered_error.as_ref(), options).await?)
            }
            (_, shown) => shown,
        };
        progress.run_card_finished.set(self.run_card.is_some());
        if let Some(finished) = finished {
            if finished.shown {
                progress.answer_visible_to_user.set(true);
            }
            // This event now marks end-to-end delivery completion, not merely the
            // earlier engine result. Until this patch lands, the card remains in
            // "delivering" and the serial conversation queue remains occupied.
            let reason = reason_name(finished.reason);
            let entry = Entry::default().detail(reason).metadata(obj! {
                "shown": finished.shown, "reason": reason, "answerChars": len16(&card_text), "answerBytes": card_text.len()
            });
            turn.timeline(TimelineEventType::EngineEventCardFinish, entry).await;
        }
        let recovered = recovered_error.is_some();
        let partial = failed || recovered;
        turn.record_outcome(if partial { "failed" } else { "completed" });
        let mut entry = Entry::outcome(if partial { "partial" } else { "success" });
        if partial {
            entry = entry.detail(if delivery_preflight_failed {
                "engine completed; artifact delivery preflight failed"
            } else if !delivery.ok {
                "engine completed; post-turn delivery unconfirmed"
            } else {
                "engine interrupted after recoverable artifact response"
            });
        }
        let entry = entry.metadata(obj! {
            "responseChars": len16(&text), "attachments": normalized.attachments.len(), "recoveredEnginePartial" ?: recovered.then_some(true)
        });
        turn.timeline(TimelineEventType::TurnCompleted, entry).await;
        Ok(true)
    }

    /// Files, tools and schedules of the answer. The run card is normally the
    /// single canonical reply: a separate message carries the text only when
    /// there is no card, or it could not show the answer, so the full text is
    /// never lost. Also returns the ids of all files published on their own.
    async fn deliver_attachments(&self, text: &str, send_text: bool) -> Res<(DeliveryResult, Vec<String>)> {
        let normalized = &self.turn.normalized;
        let mut file_message_ids = self.confirmed_file_ids();
        let scope = file_message_ids.as_ref().map(|_| FinalDelivery::new(&normalized.chat_id, &normalized.message_id));
        let delivery = DeliverResponse { send_text, ..self.response_delivery(text.to_owned(), Some(normalized.message_id.clone())) };
        let result = with_final_delivery(scope.clone(), deliver_core_response(delivery)).await?;
        if let (Some(ids), Some(scope)) = (&mut file_message_ids, scope) {
            ids.extend(scope.files());
        }
        Ok((result, file_message_ids.unwrap_or_default()))
    }

    async fn settle_workflow(&self, failed: bool) -> Res {
        let record_id = self.turn.workflow.record_id.borrow().clone().filter(|id| !id.is_empty());
        let Some(record_id) = record_id else { return Ok(()) };
        let status = if failed { FileWorkflowStatus::Failed } else { FileWorkflowStatus::Completed };
        FileWorkflowStore::new(&self.turn.input.state_dir).update(&record_id, move |record| record.status = status).await?;
        let (kind, outcome, detail) = if failed {
            (TimelineEventType::WorkflowFailed, "error", "workflow delivery failed")
        } else {
            (TimelineEventType::WorkflowCompleted, "success", "workflow marked completed")
        };
        self.turn.timeline(kind, Entry::outcome(outcome).detail(detail).metadata(obj! { "workflowRecordId": record_id })).await;
        Ok(())
    }

    async fn finish_after_delivery(
        &self,
        run_card: &RunCard,
        card_text: &str,
        delivered: bool,
        recovered: Option<&JsError>,
        options: FinishOptions,
    ) -> Res<RunFinishResult> {
        let locale = self.turn.locale;
        if !delivered {
            return run_card.fail_delivery(card_text, &host_t!(locale, "结果已生成，但附件或后续内容未确认送达。")).await;
        }
        match recovered {
            Some(error) => run_card.finish_partial(card_text, &render_core_user_facing_error(error, ErrorPhase::Engine, locale)).await,
            None => run_card.finish(card_text, options).await,
        }
    }
}
