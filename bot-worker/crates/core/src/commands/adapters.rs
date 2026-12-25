//! Hands a message to the commands that do not know the channel.
use std::rc::Rc;

use tb_cards::command_cards::{ResumeScanCardInput, render_core_resume_scan_card};
use tb_cards::timeline::{CoreTimelineInput, append_core_timeline_event};
use tb_config::instance_config::{InstanceConfig, load_instance_config, resolve_instance_workspace_path};
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};
use tb_delivery::delivery::reply_to_message;
use tb_delivery::errors::{ErrorPhase, render_core_user_facing_error};
use tb_delivery::redaction::redact_core_error_detail;
use tb_engine_api::{Engine, Locale};
use tb_js::path::join;
use tb_js::time::{iso, now_ms};
use tb_js::{Res, Value};
use tb_locale::core_locale::render_core_cron_runtime_missing;
use tb_locale::host_t;
use tb_media::message_normalizer::{BridgeChatType, NormalizedBridgeMessage};
use tb_media::session_scanner::ScannedSession;
use tb_runtime::conversation_resume::{resolve_conversation_resume, session_resume};
use tb_state::cron_store::CronStore;
use tb_state::session_store::{ResumeState, SessionStore};
use tb_state::timeline_log::TimelineEventType;

use super::parse::is_core_local_engine_command;
use super::reply::{markdown_reply, note_command, send_command_markdown};
use super::{CommandInput, outside};
use crate::shared::CommandMessage;
use crate::shared::cron_commands::{CronCommandContext, handle_cron_command};
use crate::shared::engine_commands::{LocalEngineCommand, handle_local_engine_core_command};
use crate::shared::session_commands::{LocalSessionCommand, SendResumeScanResult, handle_local_session_core_command};

fn session_store(input: &CommandInput) -> SessionStore {
    SessionStore::new(&join(&[&input.state_dir, "session.json"]))
}

/// What the turn found out about the resumed session; `None` when it did not look.
pub(super) fn given_resume(input: &CommandInput) -> Option<Option<ResumeState>> {
    let given = input.conversation_resume.as_ref()?;
    Some(given.as_ref().and_then(|resume| serde_json::from_value(resume.clone()).ok()))
}

async fn conversation_resume(input: &CommandInput, normalized: &NormalizedBridgeMessage, config: &InstanceConfig) -> Res<Option<ResumeState>> {
    if let Some(given) = given_resume(input) {
        return Ok(given);
    }
    let session = session_store(input).find_by_conversation_key_safe(&normalized.conversation_key).await?;
    let legacy = config.resume.as_ref().map(session_resume);
    Ok(resolve_conversation_resume(session.record.as_ref(), legacy.as_ref()))
}

fn command_message(normalized: &NormalizedBridgeMessage, command_text: &str) -> CommandMessage {
    CommandMessage {
        chat_id: normalized.bridge_chat_id,
        user_id: normalized.bridge_user_id,
        chat_type: if normalized.bridge_chat_type == BridgeChatType::Private { "private" } else { "supergroup" }.to_owned(),
        message_thread_id: None,
        conversation_key: normalized.conversation_key.clone(),
        text: command_text.to_owned(),
    }
}

fn instance_name(input: &CommandInput) -> String {
    input.instance_name.clone().unwrap_or_else(|| "lark".to_owned())
}

pub(super) async fn handle_core_local_engine_command(
    input: &CommandInput,
    normalized: &NormalizedBridgeMessage,
    command_text: &str,
    locale: Locale,
) -> Res<bool> {
    if !is_core_local_engine_command(command_text) {
        return Ok(false);
    }
    let config = load_instance_config(&input.state_dir).await;
    let mut resume = conversation_resume(input, normalized, &config).await?;
    let mut workspace_path = input.workspace_override.clone().or_else(|| normalized.workspace_override.clone()).or_else(|| config.workspace_path.clone());
    if let Some(resolve) = input.resolve_engine_workspace.as_ref().filter(|_| config.engine == Engine::Claude) {
        match resolve().await {
            Ok(resolved) => {
                workspace_path = resolved;
                // The command receives a resolved cwd. The Bridge still reads the
                // existing session ID from the conversation binding.
                resume = None;
            }
            Err(error) => {
                send_command_markdown(input, normalized, command_text, &render_core_user_facing_error(&error, ErrorPhase::Engine, locale)).await?;
                let event =
                    CoreTimelineInput { outcome: Some("error".to_owned()), detail: Some(redact_core_error_detail(&error)), ..CoreTimelineInput::default() };
                append_core_timeline_event(&input.state_dir, normalized, TimelineEventType::TurnCompleted, event).await;
                return Ok(true);
            }
        }
    }
    let command = LocalEngineCommand {
        state_dir: input.state_dir.clone(),
        started_at: now_ms(),
        locale,
        engine: config.engine,
        antigravity_acp: config.antigravity_acp,
        antigravity_legacy_normal: config.antigravity_legacy_normal,
        disable_runtime_timeout: config.disable_runtime_timeout == Some(true),
        workspace_path,
        resume_workspace: resume.map(|resume| resume.workspace_path),
        message: command_message(normalized, command_text),
        instance_name: instance_name(input),
        reply: markdown_reply(&input.channel, normalized),
        abort_signal: input.abort_signal.clone(),
        bridge: input.bridge.clone(),
    };
    handle_local_engine_core_command(&command).await
}

pub(super) async fn handle_core_session_command(input: &CommandInput, normalized: &NormalizedBridgeMessage, command_text: &str, locale: Locale) -> Res<bool> {
    let config = load_instance_config(&input.state_dir).await;
    let resume = conversation_resume(input, normalized, &config).await?;
    let configured = InstanceConfig { resume: None, ..config.clone() };
    let configured = resolve_instance_workspace_path(&configured).map(str::to_owned).or_else(|| resume.as_ref().map(|resume| resume.workspace_path.clone()));
    let workspace = input.workspace_override.clone().or_else(|| normalized.workspace_override.clone()).or(configured);
    handle_local_session_core_command(LocalSessionCommand {
        state_dir: input.state_dir.clone(),
        started_at: now_ms(),
        locale,
        engine: config.engine,
        resume,
        workspace_override: workspace,
        message: command_message(normalized, command_text),
        instance_name: instance_name(input),
        reply: markdown_reply(&input.channel, normalized),
        session_store: session_store(input),
        bridge: input.bridge.clone(),
        local_sessions: outside::local_sessions(),
        send_resume_scan_result: show_sessions(input, normalized, locale),
    })
    .await
}

fn show_sessions(input: &CommandInput, normalized: &NormalizedBridgeMessage, locale: Locale) -> SendResumeScanResult {
    let (channel, normalized) = (input.channel.clone(), Rc::new(normalized.clone()));
    Rc::new(move |kind, sessions| {
        let (channel, normalized) = (channel.clone(), normalized.clone());
        Box::pin(async move {
            let card = render_core_resume_scan_card(&ResumeScanCardInput {
                kind,
                sessions: &sessions,
                locale,
                conversation_key: &normalized.conversation_key,
                bridge_chat_type: normalized.bridge_chat_type,
                reply_in_thread: normalized.in_thread(),
            });
            send_core_card_with_fallback(CardWithFallback {
                channel: &channel,
                chat_id: &normalized.chat_id,
                card: card.into(),
                fallback_text: &render_core_resume_fallback(kind, &sessions, locale),
                options: reply_to_message(&normalized),
                locale,
            })
            .await
            .map(drop)
        })
    })
}

pub(super) fn render_core_resume_fallback(kind: Engine, sessions: &[ScannedSession], locale: Locale) -> String {
    if sessions.is_empty() {
        return host_t!(locale, "未找到最近的 {0} session。", kind.as_str());
    }
    let mut lines = vec![host_t!(locale, "最近的 {0} session", kind.as_str())];
    lines.extend((1..=10).zip(sessions).map(|(number, session)| {
        let ScannedSession { display_name, session_id, modified_at, .. } = session;
        format!("{number}. {display_name} ({session_id}) @ {}", iso(*modified_at))
    }));
    lines.join("\n")
}

pub(super) async fn handle_core_cron_command(input: &CommandInput, normalized: &NormalizedBridgeMessage, command_text: &str, locale: Locale) -> Res {
    let Some(scheduler) = input.runtime.scheduler() else {
        return send_command_markdown(input, normalized, "/cron", &render_core_cron_runtime_missing(locale)).await;
    };
    let config = load_instance_config(&input.state_dir).await;
    let context = CronCommandContext {
        reply: markdown_reply(&input.channel, normalized),
        store: CronStore::new(&input.state_dir, Some(&config.timezone)),
        scheduler,
        chat_id: normalized.bridge_chat_id,
        user_id: normalized.bridge_user_id,
        chat_type: normalized.bridge_chat_type,
        conversation_key: normalized.conversation_key.clone(),
        lark_chat_id: normalized.chat_id.clone(),
        lark_thread_id: normalized.thread_id.clone(),
        lark_message_id: normalized.message_id.clone(),
        locale,
    };
    handle_cron_command(command_text, &context).await?;
    note_command(input, normalized, "/cron", "success", Value::Null).await;
    Ok(())
}
