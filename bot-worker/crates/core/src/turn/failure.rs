//! Turns that do not end with a delivered answer.
use tb_core_api::RECEIPT_DEFERRED_ERROR;
use tb_engine_api::Engine;
use tb_engine_api::errors::{CANCELLATION_UNCONFIRMED, NATIVE_INPUT_UNSENT};
use tb_engine_kit::turn_cancellation::is_teamwork_stop;
use tb_js::json::number_text;
use tb_js::string::{len16, trim};
use tb_js::{JsError, Res, number, obj, re};
use tb_locale::host_t;
use tb_locale::locale::is_chinese_locale;
use tb_state::delivery_obligation_store::{mark_delivery_delivered, mark_delivery_failed};
use tb_state::timeline_log::TimelineEventType;

use super::engine_turn::Progress;
use super::repair::paragraphs;
use super::{Entry, Turn};
use crate::shared_turn::defer_core_queued_turn;
use tb_cards::turn_termination::{CoreTurnTermination, classify_core_turn_termination};
use tb_delivery::errors::{ErrorPhase, render_core_user_facing_error};
use tb_delivery::redaction::redact_core_error_detail;
use tb_delivery::teamwork_background_answer::TEAMWORK_BACKGROUND_ANSWER_ERROR;
use tb_runtime::bridge_turn::record_failed_turn_usage;

impl Turn {
    /// The engine already completed successfully. A failure in card finishing,
    /// file upload, usage recording, or workflow cleanup must not rewrite that
    /// completed run as "execution failed" and encourage a duplicate rerun.
    /// Preserve/finish the card and record a partial delivery. Without a
    /// completed answer the error goes on.
    pub(super) async fn salvage(&self, progress: &Progress, error: JsError) -> Res<bool> {
        let Some(text) = progress.completed_engine_text() else { return Err(error) };
        let mut salvaged = progress.answer_visible_to_user.get();
        if let Some(run_card) = progress.run_card().filter(|_| !progress.run_card_finished.get()) {
            let kept = run_card.fail_delivery(&text, &host_t!(self.locale, "结果已生成，但附件或后续内容交付失败。")).await;
            salvaged |= kept.is_ok_and(|result| result.shown);
        }
        let detail = redact_core_error_detail(&error);
        let obligation = progress.obligation_id.borrow().clone();
        if let Some(id) = obligation {
            // The user already has the full answer, or the salvage finish just
            // showed it → settle delivered; otherwise leave the obligation
            // failed so the next boot redelivers.
            if salvaged && !progress.obligation_requires_recovery.get() {
                mark_delivery_delivered(&self.input.state_dir, &id).await;
            } else {
                mark_delivery_failed(&self.input.state_dir, &id, Some(&detail)).await;
            }
        }
        let entry = Entry::outcome("error").detail(detail).metadata(obj! { "phase": "post-engine" });
        self.timeline(TimelineEventType::EngineEventDeliveryFailed, entry).await;
        self.record_outcome("failed");
        let entry = Entry::outcome("partial").detail("engine completed; post-engine delivery failed").metadata(obj! { "responseChars": len16(&text) });
        self.timeline(TimelineEventType::TurnCompleted, entry).await;
        Ok(true)
    }

    /// The engine gave no answer.
    pub(super) async fn failed(&self, progress: &Progress, error: JsError) -> Res<bool> {
        let run_card = progress.run_card();
        if error.is(RECEIPT_DEFERRED_ERROR) {
            if let Some(run_card) = &run_card {
                let _ = run_card.discard(false).await;
            }
            return Err(defer_core_queued_turn(&self.input, &self.normalized).await);
        }
        if error.is(NATIVE_INPUT_UNSENT) {
            let reason = error.get_str("reason").unwrap_or_default();
            if let Some(run_card) = &run_card {
                run_card.discard(reason == "withdrawn").await?;
            }
            self.record_outcome("cancelled");
            self.timeline(TimelineEventType::TurnCompleted, Entry::outcome("interrupted").detail(format!("native_input_{reason}"))).await;
            return Ok(true);
        }
        // The engine did not complete, but model calls it made before failing were billed.
        record_failed_turn_usage(&self.input.state_dir, &error, self.cfg.budget_usd).await;
        let termination = classify_core_turn_termination(&error, Some(&self.signal));
        let stop_note = self.stop_note(progress);
        let record = |outcome| self.input.channel.record_turn_outcome(outcome);
        let outcome = match termination {
            CoreTurnTermination::Interrupted => {
                self.record_outcome("cancelled");
                if let Some(run_card) = &run_card {
                    let text = (!stop_note.is_empty()).then(|| paragraphs([&run_card.resolve_final_text("", None), &stop_note]));
                    run_card.interrupt(text.as_deref()).await?;
                }
                "interrupted"
            }
            CoreTurnTermination::RuntimeLimit { minutes } => {
                record(obj! { "outcome": "runtime_limit", "limitMinutes": number::to_value(minutes) });
                if let Some(run_card) = &run_card {
                    run_card.runtime_limit(minutes).await?;
                }
                "runtime_limit"
            }
            CoreTurnTermination::IdleTimeout { minutes } => {
                record(obj! { "outcome": "inactivity_timeout", "limitMinutes": number::to_value(minutes) });
                if let Some(run_card) = &run_card {
                    run_card.idle_timeout(minutes).await?;
                }
                "idle_timeout"
            }
            CoreTurnTermination::Error => {
                let unconfirmed = is_teamwork_stop(Some(&self.signal)) && error.is(CANCELLATION_UNCONFIRMED);
                record(obj! {
                    "outcome": if error.is(TEAMWORK_BACKGROUND_ANSWER_ERROR) { "incomplete" } else { "failed" },
                    "cancellationUnconfirmed" ?: unconfirmed.then_some(true)
                });
                let partial = match &run_card {
                    Some(run_card) => run_card.fail(&render_core_user_facing_error(&error, ErrorPhase::Engine, self.locale)).await?,
                    None => false,
                };
                if partial { "partial" } else { "error" }
            }
        };
        // The run card (or active transcription card) already surfaces the terminal state;
        // only send a separate message when no card is present (fallback) so we don't duplicate it.
        let interrupted = termination == CoreTurnTermination::Interrupted;
        if run_card.is_none() && !(interrupted && self.run.has_run_card.get()) {
            let text = match termination {
                CoreTurnTermination::Interrupted if stop_note.is_empty() => host_t!(self.locale, "已停止。"),
                CoreTurnTermination::Interrupted => stop_note,
                CoreTurnTermination::IdleTimeout { minutes } => {
                    host_t!(
                        self.locale,
                        "{0} 分钟无响应，任务已自动终止。原会话和已完成工作已保留，请先核对已完成步骤，再在本对话继续剩余工作。",
                        number_text(minutes)
                    )
                }
                _ => render_core_user_facing_error(&error, ErrorPhase::Engine, self.locale),
            };
            self.reply_text(text).await?;
        }
        self.timeline(TimelineEventType::TurnCompleted, Entry::outcome(outcome).detail(redact_core_error_detail(&error))).await;
        Ok(true)
    }

    /// What a stop leaves behind, `""` when there is nothing to say.
    fn stop_note(&self, progress: &Progress) -> String {
        let goal = if progress.goal.involved() {
            host_t!(self.locale, "停止本轮不会清除原生目标。可用 /goal 查询，或用 /goal clear 清除。")
        } else {
            String::new()
        };
        let swarm = self.cfg.engine == Engine::Antigravity && re!(r"^\/swarm(?:\s|$)", "i").test(trim(&self.normalized.text));
        let swarm = match (swarm, is_chinese_locale(self.locale)) {
            (false, _) => "",
            (true, false) => "Stopped the active swarm and ended all running workers.",
            (true, true) => "已停止当前 Swarm，并结束所有运行中的 worker。",
        };
        paragraphs([&goal, swarm])
    }
}
