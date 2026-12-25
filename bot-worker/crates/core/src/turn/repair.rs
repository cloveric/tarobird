//! Follow-up turns when an answer claims a delivery that did not happen, or
//! names a file that cannot be sent.
use std::collections::HashSet;
use std::rc::Rc;

use tb_core_api::{AppDeliveryReceipt, TurnInput};
use tb_js::string::trim;
use tb_js::{Res, obj};
use tb_media::delivery_preflight::{CoreDeliveryPreflightInput, CoreFileRejectReason};
use tb_state::timeline_log::TimelineEventType;

use super::Entry;
use super::engine_turn::{Answer, EngineTurn};
use crate::shared_turn::merge_core_turn_usage;
use tb_delivery::delivery_followup::{
    DeliveryDirectivePreflight, DeliveryRepairFailure, DirectiveIssueReason, build_core_delivery_repair_base, core_delivery_followup_repair_prompt,
    core_delivery_preflight_repair_prompt, core_delivery_repair_failure, exclude_already_accepted_core_delivery_repairs,
    preflight_core_response_delivery_directives, render_core_delivery_preflight_failure, render_core_merged_delivery_repair_directives,
    render_unverified_core_delivery_claim, should_repair_core_delivery_followup,
};
use tb_delivery::stale_response_guard::{SuspectedStaleResponse, is_suspected_stale_core_response};

/// `[…].filter((part) => part.trim()).join("\n\n")`
pub(super) fn paragraphs(parts: [&str; 2]) -> String {
    parts.into_iter().filter(|part| !trim(part).is_empty()).collect::<Vec<_>>().join("\n\n")
}

/// One version of a file, wherever it was published.
fn version(receipt: &AppDeliveryReceipt) -> (String, String) {
    (receipt.path.clone(), receipt.sha256.clone())
}

impl EngineTurn {
    /// Text similarity also matches valid short answers. Preserve the actual
    /// returned answer/session; only adapter identity checks can reject a
    /// mismatched turn. Never replay work on this heuristic.
    pub(super) async fn note_stale_answer(&self, text: &str) {
        let normalized = &self.turn.normalized;
        if self.has_app_deliveries() {
            return;
        }
        let stale = is_suspected_stale_core_response(SuspectedStaleResponse {
            state_dir: &self.turn.input.state_dir,
            conversation_key: &normalized.conversation_key,
            reply_to: &normalized.message_id,
            response_text: text,
            saw_tool_activity: self.stream.saw_tool(),
            saw_unsafe_tool_activity: self.stream.saw_unsafe_tool(),
        });
        if stale.await {
            let metadata = obj! { "phase": "stale-response-guard", "automaticReplay": false, "sessionPreserved": true };
            let entry = Entry::outcome("observed").detail("response_matches_previous_prefix").metadata(metadata);
            self.turn.timeline(TimelineEventType::EngineEvent, entry).await;
        }
    }

    /// The prompt of the Host in place of the user's message.
    fn repair_turn_input(self: &Rc<Self>, turn_input: &TurnInput, prompt: String) -> TurnInput {
        TurnInput {
            allow_pre_engine_defer: false,
            native_review_admission: false,
            native_input: None,
            text: prompt,
            reply_context: None,
            on_engine_event: Some(self.event_sink()),
            ..turn_input.clone()
        }
    }

    /// Use the sender's complete root set and preflight, not only an optional
    /// workspace override. Most instances use the default state workspace.
    pub(super) async fn repair_delivery_followup(self: &Rc<Self>, answer: &mut Answer, turn_input: &TurnInput, preflight: &CoreDeliveryPreflightInput) -> Res {
        let command_text = &self.turn.command_text;
        if self.has_app_deliveries() || !should_repair_core_delivery_followup(command_text, &answer.response.text, preflight).await {
            return Ok(());
        }
        let entry = Entry::outcome("retry").detail("delivery_followup_unverified_claim").metadata(obj! { "phase": "delivery-followup-guard" });
        self.turn.timeline(TimelineEventType::EngineEvent, entry).await;
        self.begin_answer_attempt();
        let mut repaired = self.run_bridge_turn(self.repair_turn_input(turn_input, core_delivery_followup_repair_prompt().to_owned())).await?;
        let text = self.resolve_final_text(&repaired).await?;
        let unverified = !self.has_app_deliveries() && should_repair_core_delivery_followup(command_text, &text, preflight).await;
        repaired.text = if unverified { render_unverified_core_delivery_claim(self.turn.locale) } else { text };
        repaired.usage = merge_core_turn_usage(answer.response.usage.take(), repaired.usage);
        answer.response = repaired;
        Ok(())
    }

    /// Repair rejected artifacts before sending any sibling. The first answer,
    /// its actions and verified files are preserved while the retry supplies
    /// only replacements for rejected artifacts.
    pub(super) async fn repair_rejected_artifacts(self: &Rc<Self>, answer: &mut Answer, turn_input: &TurnInput, preflight: &CoreDeliveryPreflightInput) -> Res {
        let initial = preflight_core_response_delivery_directives(&answer.response.text, preflight).await;
        let repairable = |reason| {
            use CoreFileRejectReason::{OutsideWorkspace, TooLarge};
            matches!(reason, DirectiveIssueReason::InvalidDirective | DirectiveIssueReason::Rejected(OutsideWorkspace | TooLarge))
        };
        if !initial.saw_directive || !initial.issues.iter().any(|issue| repairable(issue.reason)) {
            return Ok(());
        }
        self.log_rejected_artifacts(&initial).await;
        let repair_base = build_core_delivery_repair_base(&answer.response.text, &initial);
        let delivered_before = self.app_deliveries.borrow().clone();
        self.begin_answer_attempt();
        let (mut repaired, mut repaired_text, mut interrupted) = (None, String::new(), false);
        match self.repair_attempt(turn_input, &initial, &mut repaired).await {
            Ok(text) => repaired_text = text,
            Err(error) => {
                let teamwork = self.turn.normalized.teamwork_controller.as_ref();
                if self.turn.signal.is_aborted() || teamwork.is_some_and(|controller| controller.signal().is_aborted()) || !self.is_current_turn() {
                    return Err(error);
                }
                // Keep the first answer and its valid deliveries even if the
                // attachment-only repair turn fails before returning a replacement.
                interrupted = true;
            }
        }
        let repaired_preflight =
            exclude_already_accepted_core_delivery_repairs(&initial, preflight_core_response_delivery_directives(&repaired_text, preflight).await);
        let (native_repairs, confirmed) = {
            let known: HashSet<_> = delivered_before.iter().map(version).collect();
            let deliveries = self.app_deliveries.borrow();
            let added = deliveries.iter().filter(|receipt| !delivered_before.contains(receipt)).map(version);
            (added.filter(|version| !known.contains(version)).collect::<HashSet<_>>().len(), deliveries.len())
        };
        let replacements = repaired_preflight.accepted_artifacts.len() + native_repairs;
        let succeeded = replacements >= initial.issues.len() && repaired_preflight.issues.is_empty();
        let failure = if interrupted { DeliveryRepairFailure::Interrupted } else { core_delivery_repair_failure(&repaired_preflight, replacements) };
        let verified = render_core_merged_delivery_repair_directives(&initial, &repaired_preflight);
        let repair_result = if succeeded {
            verified
        } else {
            let explanation = render_core_delivery_preflight_failure(self.turn.locale, &repaired_preflight, &initial, failure, confirmed);
            paragraphs([&verified, &explanation])
        };
        let first_usage = answer.response.usage.take();
        if let Some(repaired) = repaired {
            answer.response = repaired;
        }
        answer.response.text = self.clean_app_delivery_text(&paragraphs([&repair_base, &repair_result])).await;
        // Without a repaired answer there is no second usage.
        answer.response.usage = merge_core_turn_usage(first_usage, answer.response.usage.take());
        if !succeeded {
            answer.delivery_preflight_failed = true;
            let entry = Entry::outcome("error").detail("delivery_preflight_retry_rejected").metadata(obj! {
                "phase": "delivery-preflight-guard", "sawDirective": repaired_preflight.saw_directive,
                "artifactCount": repaired_preflight.artifact_count, "rejectedPaths": repaired_preflight.issues.len(),
                "repairFailure": failure.as_str(), "replacementCount": replacements, "confirmedAttachments": confirmed
            });
            self.turn.timeline(TimelineEventType::EngineEventDeliveryFailed, entry).await;
        }
        Ok(())
    }

    /// Keeps the response in `repaired` also when its text cannot be resolved.
    async fn repair_attempt(
        self: &Rc<Self>,
        turn_input: &TurnInput,
        initial: &DeliveryDirectivePreflight,
        repaired: &mut Option<tb_engine_api::AdapterResponse>,
    ) -> Res<String> {
        let prompt = core_delivery_preflight_repair_prompt(initial);
        let response = repaired.insert(self.run_bridge_turn(self.repair_turn_input(turn_input, prompt)).await?);
        self.resolve_final_text(response).await
    }

    async fn log_rejected_artifacts(&self, initial: &DeliveryDirectivePreflight) {
        for issue in &initial.issues {
            let reason = issue.reason.as_str();
            let entry = Entry::outcome("rejected").detail(reason).metadata(obj! {
                "path": issue.path.as_str(), "realPath" ?: issue.real_path.as_deref().filter(|path| !path.is_empty()), "reason": reason,
                "kind" ?: issue.kind.map(|kind| kind.as_str()), "via": "preflight"
            });
            self.turn.timeline(TimelineEventType::FileRejected, entry).await;
        }
        let entry = Entry::outcome("retry").detail("delivery_preflight_rejected_path").metadata(obj! {
            "phase": "delivery-preflight-guard", "rejectedPaths": initial.issues.len()
        });
        self.turn.timeline(TimelineEventType::EngineEvent, entry).await;
    }
}
