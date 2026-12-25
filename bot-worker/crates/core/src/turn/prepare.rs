//! From the message to the request for the engine: attachments, media, archive
//! continuation, output folder.
use indexmap::IndexSet;
use tb_engine_api::Locale;
use tb_js::string::len16;
use tb_js::{JsError, Res, fs, obj, path};
use tb_media::artifact_paths::{ArtifactKind, workspace_artifact_root};
use tb_media::asr_cloud::is_cloud_asr_cancelled_error;
use tb_media::message_normalizer::{AttachmentKind, NormalizedBridgeMessage};
use tb_state::file_workflow::{FileWorkflowReplyStatus, FileWorkflowResult};
use tb_state::timeline_log::TimelineEventType;

use super::media::{is_transcribable_core_media, is_video_core_media};
use super::{Entry, Turn};
use tb_delivery::delivery::{reply_to_message, send_core_markdown};
use tb_delivery::errors::{ErrorPhase, render_core_user_facing_error};
use tb_delivery::files::{DownloadAttachments, DownloadedCoreAttachment, FileWorkflow, download_core_attachments, prepare_core_file_workflow, safe_segment};
use tb_delivery::redaction::redact_core_error_detail;
use tb_runtime::bridge_turn::check_budget_availability;

/// What goes to the engine.
pub(super) struct Request {
    pub text: String,
    pub files: Vec<String>,
    pub output_dir: String,
}

impl Turn {
    /// `None`: the message is answered, or the user knows why it is not.
    pub(super) async fn prepare(&self) -> Res<Option<Request>> {
        match self.prepare_request().await {
            Err(error) => self.preparation_failed(&error).await.map(|()| None),
            prepared => prepared,
        }
    }

    async fn prepare_request(&self) -> Res<Option<Request>> {
        let (input, normalized) = (&self.input, &self.normalized);
        let mut text = normalized.text.clone();
        let downloaded = download_core_attachments(DownloadAttachments {
            channel: &input.channel,
            state_dir: &input.state_dir,
            message_id: &normalized.message_id,
            attachments: &normalized.attachments,
        })
        .await?;
        let any_downloads = !downloaded.is_empty();
        let (media, others): (Vec<_>, Vec<_>) = downloaded.into_iter().partition(is_transcribable_core_media);
        let Some(video_paths) = self.prepare_media(&media, &mut text).await? else { return Ok(None) };
        // A PROMOTED audio file (an .m4a sent as a document, not as a voice
        // message) is transcribed above, but it is still a file the user handed
        // over. Videos are handled separately: every engine gets the original
        // path, plus sampled frames when the clip is short enough.
        let promoted = media.iter().filter(|media| media.attachment.kind == AttachmentKind::File && !is_video_core_media(media));
        let paths = others.iter().chain(promoted).map(|download| download.local_path.clone()).chain(video_paths);
        let mut files: Vec<String> = paths.collect::<IndexSet<_>>().into_iter().collect();
        self.signal.throw_if_aborted()?;
        match self.file_workflow(&text, &others, any_downloads).await? {
            Some(FileWorkflowResult::Reply { text, status, .. }) => {
                self.answer_from_workflow(&text, status).await?;
                return Ok(None);
            }
            Some(FileWorkflowResult::Direct { text: prompt, files: paths, workflow_record_id, .. }) => {
                text = prompt;
                files = paths;
                self.workflow.record_id.replace(Some(workflow_record_id));
            }
            None => {}
        }
        let output_dir = path::join(&[&workspace_artifact_root(&input.state_dir, ArtifactKind::Output), &safe_segment(&normalized.message_id)]);
        fs::mkdir_all(&output_dir, None).await?;
        self.signal.throw_if_aborted()?;
        Ok(Some(Request { text, files, output_dir }))
    }

    async fn file_workflow(&self, request_text: &str, downloads: &[DownloadedCoreAttachment], any_downloads: bool) -> Res<Option<FileWorkflowResult>> {
        // A discussion turn always reaches the engine: an archive summary card or
        // an "archive continue" match would replace the speaker's answer.
        if self.normalized.group_discussion.is_some() {
            return Ok(None);
        }
        let normalized = NormalizedBridgeMessage { text: request_text.to_owned(), ..self.normalized.clone() };
        let result = prepare_core_file_workflow(FileWorkflow {
            state_dir: &self.input.state_dir,
            normalized: &normalized,
            command_text: &self.command_text,
            locale: Some(self.locale),
            downloaded_attachments: downloads,
        })
        .await?;
        let prepared = result.as_ref().and_then(|result| match result {
            FileWorkflowResult::Direct { workflow_record_id, .. } => Some((workflow_record_id.as_str(), "direct")),
            FileWorkflowResult::Reply { workflow_record_id, .. } => workflow_record_id.as_deref().map(|id| (id, "reply")),
        });
        if let Some((record_id, kind)) = prepared.filter(|(id, _)| !id.is_empty()) {
            let detail = if any_downloads { "attachment workflow prepared" } else { "workflow prepared" };
            let entry = Entry::default().detail(detail).metadata(obj! { "workflowRecordId": record_id, "kind": kind });
            self.timeline(TimelineEventType::WorkflowPrepared, entry).await;
        }
        Ok(result)
    }

    /// `/continue` without an archive that waits for it. The App reads archives
    /// itself, so there is no summary with its card any more.
    async fn answer_from_workflow(&self, text: &str, status: FileWorkflowReplyStatus) -> Res {
        send_core_markdown(&self.input.channel, &self.normalized.chat_id, text, reply_to_message(&self.normalized)).await?;
        let rejected = status == FileWorkflowReplyStatus::Rejected;
        let entry = Entry::outcome(if rejected { "denied" } else { "success" }).metadata(obj! {
            "responseChars": len16(text), "attachments": self.normalized.attachments.len(), "workflowStatus": status.as_str()
        });
        self.timeline(TimelineEventType::TurnCompleted, entry).await;
        self.record_outcome(match status {
            FileWorkflowReplyStatus::Rejected => "failed",
            FileWorkflowReplyStatus::Completed => "completed",
            FileWorkflowReplyStatus::AwaitingContinue => "incomplete",
        });
        Ok(())
    }

    async fn preparation_failed(&self, error: &JsError) -> Res {
        let stopped = is_cloud_asr_cancelled_error(error) || self.signal.is_aborted();
        self.record_outcome(if stopped { "cancelled" } else { "failed" });
        let entry = Entry::outcome(if stopped { "interrupted" } else { "error" }).detail(redact_core_error_detail(error));
        self.timeline(TimelineEventType::TurnCompleted, entry.metadata(obj! { "phase": "prepare" })).await;
        if !stopped {
            return self.reply_text(render_core_user_facing_error(error, ErrorPhase::Prepare, self.locale)).await;
        }
        if self.run.has_run_card.get() {
            return Ok(());
        }
        self.reply_text(if self.locale == Locale::Zh { "已停止。" } else { "Stopped." }.to_owned()).await
    }

    /// Enforce the spend budget before running the engine — parity with the bus
    /// entry points, which gate here as well. Without this the channel only
    /// recorded usage after the fact and silently ignored the configured
    /// budgetUsd. Slash commands (handled above) are not gated.
    pub(super) async fn within_budget(&self) -> Res<bool> {
        let Some(exhausted) = check_budget_availability(&self.input.state_dir, self.cfg.budget_usd, self.locale).await? else { return Ok(true) };
        self.record_outcome("failed");
        self.reply_text(exhausted.message).await?;
        let entry = Entry::outcome("noop").detail("budget exhausted").metadata(obj! {
            "phase": "budget", "budgetUsd": exhausted.budget_usd, "totalCostUsd": exhausted.usage.totals.total_cost_usd
        });
        self.timeline(TimelineEventType::TurnCompleted, entry).await;
        Ok(false)
    }
}
