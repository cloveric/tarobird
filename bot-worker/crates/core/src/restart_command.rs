//! `src/core/restart-command.ts`: `/restart` ends the engine process of one
//! conversation and says what really happened.
use std::cell::Cell;
use std::rc::Rc;

use tb_cards::restart_command::{restart_question, restart_reply};
use tb_cards::timeline::{CoreTimelineInput, append_core_timeline_event};
use tb_config::instance_config::load_instance_config;
use tb_core_api::{ApprovalInput, Bridge, Channel, ConversationScope, RestartInput, RestartResult, SendInput, SendOptions, ServiceRuntime};
use tb_delivery::approval_hook::request_core_approval;
use tb_engine_api::{ApprovalDecision, ApprovalRequest, EngineTask, Locale};
use tb_js::json::ValueExt;
use tb_js::{AbortSignal, Res, json};
use tb_locale::host_t;
use tb_media::chat_queue::ChatPause;
use tb_media::message_normalizer::{BridgeChatType, NormalizedBridgeMessage};
use tb_state::timeline_log::TimelineEventType;

use crate::card_actions::abort_core_conversation;

pub async fn handle_core_restart(
    channel: &Channel,
    bridge: &Bridge,
    runtime: &ServiceRuntime,
    state_dir: &str,
    message: &NormalizedBridgeMessage,
    locale: Locale,
) -> Res {
    let command = Restart {
        channel: channel.clone(),
        bridge: bridge.clone(),
        runtime: runtime.clone(),
        state_dir: state_dir.to_owned(),
        message: message.clone(),
        locale,
        stop_requested: Cell::new(false),
    };
    Rc::new(command).run().await
}

struct Restart {
    channel: Channel,
    bridge: Bridge,
    runtime: ServiceRuntime,
    state_dir: String,
    message: NormalizedBridgeMessage,
    locale: Locale,
    stop_requested: Cell<bool>,
}

/// The queue of the conversation goes on when this ends, however it ends.
struct Paused(ChatPause);

impl Drop for Paused {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl Restart {
    async fn run(self: Rc<Self>) -> Res {
        let supported = self.bridge.supports_conversation_restart();
        let pause = if supported { self.runtime.chat_queue.pause(&self.message.conversation_key).map(Paused) } else { None };
        let result = match &pause {
            Some(pause) => self.restart(pause.0.signal()).await,
            None if supported => RestartResult::Busy,
            None => RestartResult::Unsupported,
        };
        let stop_requested = self.stop_requested.get();
        let reply = SendOptions { reply_to: Some(self.message.message_id.clone()), reply_in_thread: self.message.in_thread() };
        self.channel.send(&self.message.chat_id, SendInput::Text(restart_reply(result, self.locale, stop_requested)), reply).await?;
        let outcome = match result {
            RestartResult::Closed => "success",
            RestartResult::Failed | RestartResult::ExitUnconfirmed => "error",
            _ => "noop",
        };
        let metadata = json!({ "result": result.as_str(), "stopRequested": stop_requested });
        let event = CoreTimelineInput {
            outcome: Some(outcome.to_owned()),
            detail: Some("/restart".to_owned()),
            metadata: metadata.as_object().cloned().unwrap_or_default(),
        };
        append_core_timeline_event(&self.state_dir, &self.message, TimelineEventType::CommandHandled, event).await;
        Ok(())
    }

    async fn restart(self: &Rc<Self>, signal: AbortSignal) -> RestartResult {
        self.channel.release_message_admission();
        let (binding, asking, stopping, stop_signal) = (self.clone(), self.clone(), self.clone(), signal.clone());
        let result = self.bridge.restart_conversation_session(RestartInput {
            scope: ConversationScope::new(self.message.bridge_chat_id, self.message.conversation_key.as_str()),
            signal: signal.clone(),
            is_current_binding: Rc::new(move || {
                let command = binding.clone();
                Box::pin(async move { command.channel.can_steer_conversation(&command.message.chat_id).await })
            }),
            confirm: Rc::new(move |tasks| {
                let (command, signal) = (asking.clone(), stop_signal.clone());
                Box::pin(async move { command.confirm(tasks, signal).await })
            }),
            // The same stop /stop uses, swarms included; attachment bursts are kept.
            // The adapter waits for it before it closes the engine process.
            on_stopping: Rc::new(move || {
                let command = &stopping;
                command.stop_requested.set(true);
                let stop = abort_core_conversation(&command.runtime, &command.message.conversation_key, Some(&command.bridge), Some(command.locale));
                Box::pin(async move {
                    match stop.background_stop {
                        Some(background) => background.await.map(drop),
                        None => Ok(()),
                    }
                })
            }),
        });
        match result.await {
            Ok(result) => result,
            Err(_) if signal.is_aborted() && !self.stop_requested.get() => RestartResult::Cancelled,
            Err(_) => RestartResult::Failed,
        }
    }

    async fn confirm(&self, tasks: Vec<EngineTask>, abort_signal: AbortSignal) -> Res<bool> {
        let (locale, message) = (self.locale, &self.message);
        let (confirm, cancel) = (host_t!(locale, "确认重启"), host_t!(locale, "取消重启"));
        let question = restart_question(&tasks, locale);
        let request = ApprovalRequest {
            engine: load_instance_config(&self.state_dir).await.engine,
            tool_name: "AskUserQuestion".to_owned(),
            tool_input: json!({
                "questions": [{ "header": host_t!(locale, "重启引擎"), "question": question, "options": [{ "label": confirm }, { "label": cancel }] }]
            }),
            worker_name: None,
            cwd: None,
            session_id: None,
            abort_signal: None,
            permission_suggestions: None,
            approval_scopes: None,
            supports_answer_progress: false,
        };
        let decision = request_core_approval(ApprovalInput {
            channel: self.channel.clone(),
            runtime: self.runtime.clone(),
            chat_id: message.chat_id.clone(),
            conversation_key: Some(message.conversation_key.clone()),
            group: Some(message.bridge_chat_type == BridgeChatType::Group),
            requester_user_id: Some(message.bridge_user_id),
            reply_to: Some(message.message_id.clone()),
            reply_in_thread: message.in_thread(),
            locale: Some(locale),
            request,
            async_question: None,
            on_presented: None,
            on_submitted: None,
            abort_signal: Some(abort_signal),
        });
        let ApprovalDecision::Allow { updated_input: Some(input), .. } = decision.await? else { return Ok(false) };
        Ok(input.prop("answers").and_then(|answers| answers.str_prop(&question)) == Some(&confirm))
    }
}
