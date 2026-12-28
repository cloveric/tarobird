//! What a message is: a command that runs beside the queue, a member of a
//! batch, or an ordinary task for the queue.
use std::rc::Rc;

use tb_config::instance_config::load_instance_config;
use tb_core_api::{SendInput, receipt_deferred};
use tb_engine_api::{Engine, Locale};
use tb_js::string::trim;
use tb_js::{Res, Value, bail, obj, re};
use tb_locale::core_locale::resolve_core_locale;
use tb_media::message_normalizer::{BridgeChatType, NormalizedBridgeMessage};
use tb_media::platform_policy::{GroupModeRequest, apply_gateway_group_mode, gateway_native_command_help};
use tb_protocol::bot_messages::is_bot_control;
use tb_state::timeline_log::TimelineEventType::{CommandHandled, InputReceived, TurnCompleted};

use super::batch::{queue_pending_core_batch_now, schedule_batched_core_turn, should_batch_core_message};
use super::queue::{
    QueueEscape, enqueue_core_turn, parse_core_queue_escape, preempt_active_core_turn_if_enabled, show_conversation_queue_wait, strip_core_queue_prefix,
};
use crate::card_actions::{
    ApprovalTextCommand, handle_core_approval_text_command, is_core_approval_text_command, render_core_conversation_stop, request_core_approval,
    stop_core_conversation,
};
use crate::commands::{
    CommandInput, extract_core_message_body, handle_core_bg_command_text, handle_core_group_command_before_access, handle_core_restart, is_core_bg_command,
    is_native_goal_control, is_restart_command, is_stop_command, try_handle_core_goal_control_before_queue,
};
use crate::run_card::{CreateRunCard, create_run_card_controller};
use crate::shared_turn::{append_turn_event, defer_core_queued_turn, denied_core_access_reply};
use crate::turn::TurnContext;
use tb_cards::id_map::verify_core_numeric_ids;
use tb_cards::known_chats::CoreKnownChatStore;
use tb_delivery::delivery::{reply_to_message, send_core_markdown};

/// One accepted message with what answering it needs.
struct Accepted {
    input: Rc<TurnContext>,
    message: Rc<NormalizedBridgeMessage>,
    /// The message without mentions before a command.
    command_text: String,
    locale: Locale,
}

pub(super) async fn run_accepted_core_message(input: Rc<TurnContext>, message: NormalizedBridgeMessage) -> Res<bool> {
    let command_text = extract_core_message_body(&message.text);
    if input.channel.should_defer_new_input() && !is_stop_command(&command_text) {
        return Err(receipt_deferred());
    }
    if message.group_task.is_none() {
        // Chat labels are diagnostic metadata; never let them block message handling.
        let _ = CoreKnownChatStore::new(&input.state_dir).record(&message).await;
    }
    let metadata = obj! { "messageId": message.message_id.as_str(), "attachments": message.attachments.len() };
    append_turn_event(&input.state_dir, &message, InputReceived, "accepted", "", metadata).await;
    verify_core_numeric_ids(&input.state_dir, &message).await?;

    let locale = resolve_core_locale(&input.state_dir).await;
    let accepted = Accepted { input, message: Rc::new(message), command_text, locale };
    if accepted.is_hub_owned()? {
        return accepted.enqueue_hub_owned().await;
    }
    if is_stop_command(&accepted.command_text) {
        return accepted.stop().await;
    }
    if let Some(handled) = accepted.run_command_before_queue().await? {
        return Ok(handled);
    }
    accepted.enter_queue().await
}

impl Accepted {
    /// Inputs of the Hub are always a new queued task. Never run card-answer,
    /// approval, steering, batching, /stop or other pre-queue control handlers.
    ///
    /// - Agent Bus: the saved mode (not the text) selects the delegation or crew
    ///   command.
    /// - Group discussion: the text is the user's topic, never a slash command,
    ///   card answer, approval, steering input or part of an attachment batch.
    /// - Another Bot: a sender's explicit live-turn steer (issue #62) is decided
    ///   by the Hub and Gateway before any delivery exists and never reaches this
    ///   handler.
    fn is_hub_owned(&self) -> Res<bool> {
        let message = &self.message;
        if message.agent_bus.is_some() || message.group_discussion.is_some() {
            return Ok(true);
        }
        if message.bot_source.is_some() && is_bot_control(&self.command_text) {
            bail!("bot_message_control_forbidden");
        }
        Ok(message.bot_source.is_some())
    }

    async fn enqueue_hub_owned(&self) -> Res<bool> {
        queue_pending_core_batch_now(&self.input, &self.message.conversation_key, self.locale);
        enqueue_core_turn(&self.input, &self.message, self.locale, None).await
    }

    /// `Some`: the message was a command that does not wait for the queue, with
    /// the result for the caller.
    async fn run_command_before_queue(&self) -> Res<Option<bool>> {
        let Self { input, message, command_text, locale } = self;
        if is_restart_command(command_text) {
            if self.access_allowed("/restart").await? {
                handle_core_restart(&input.channel, &input.bridge, &input.runtime, &input.state_dir, message, *locale).await?;
            }
            return Ok(Some(true));
        }

        // Native goal controls must remain reachable while an ordinary turn runs.
        // Native Claude commands still execute through its serialized input stream.
        // Never switch the App's selected session underneath a live turn here.
        if is_native_goal_control(command_text)
            && matches!(load_instance_config(&input.state_dir).await.engine, Engine::Codex | Engine::Omp | Engine::Opencode)
            && input.channel.can_steer_conversation(&message.chat_id).await?
        {
            if !self.access_allowed("/goal").await? {
                return Ok(Some(true));
            }
            let create_run_card: CreateRunCard = Rc::new(|input| Box::pin(create_run_card_controller(input)));
            if try_handle_core_goal_control_before_queue(&self.command_input(Some(create_run_card)), message, command_text).await? {
                return Ok(Some(true));
            }
        }

        // /bg is instance-scoped process control, independent of the conversation
        // session — run it pre-queue like /stop so it is never serialized behind the
        // running turn (a wedged engine turn must not block "what's running / kill it").
        if is_core_bg_command(command_text) {
            if self.access_allowed("/bg").await?
                && let Some(text) = handle_core_bg_command_text(command_text, *locale).await?
            {
                self.answer_command(&text, "/bg", Value::Null).await?;
            }
            return Ok(Some(true));
        }

        // Commands that the App replaces by something of its own, before the
        // handlers below that could change shared access settings.
        if let Some(found) = re!(r"^\/([a-z][a-z0-9_-]*)(?:\s|$)", "i").exec(trim(command_text)) {
            let command = found.at(1).to_lowercase();
            if let Some(explanation) = gateway_native_command_help(&command, *locale) {
                let detail = format!("/{command}");
                if self.access_allowed(&detail).await? {
                    let text = if command == "group" { self.set_group_mode().await? } else { explanation };
                    self.answer_command(&text, &detail, obj! { "surface": "gateway", "alternative": "native" }).await?;
                }
                return Ok(Some(true));
            }
        }

        // The App has no video meetings: reply with how to enable them instead of
        // silently treating the command as a normal message.
        if re!(r"^\/meeting\b", "i").test(command_text) {
            if self.access_allowed("/meeting").await? {
                self.answer_command(meeting_disabled_text(*locale), "/meeting", Value::Null).await?;
            }
            return Ok(Some(true));
        }

        if handle_core_group_command_before_access(&self.command_input(None), message, command_text, *locale).await? {
            return Ok(Some(true));
        }
        if is_core_approval_text_command(command_text) {
            return self.answer_approval().await.map(Some);
        }

        // Reject/pair before batching or entering the conversation queue. Otherwise
        // an unknown DM sender can occupy the single-chat queue during the pairing
        // window and delay the actual owner even though the turn will never run.
        if !self.access_allowed("message").await? {
            return Ok(Some(true));
        }
        Ok(None)
    }

    async fn enter_queue(self) -> Res<bool> {
        let Self { input, message, command_text, locale } = &self;
        let channel = &input.channel;
        let show_wait = show_conversation_queue_wait(input, message, *locale);
        let escape = parse_core_queue_escape(command_text);
        if escape == Some(QueueEscape::Bare) {
            // Gate the usage reply behind access like every other post-accept handler:
            // an unauthorized sender must not be able to probe the bot with a bare /q.
            if self.access_allowed("/q").await? {
                self.reply(if *locale == Locale::Zh {
                    "用法：/q <消息> — 强制作为独立任务排队执行（不注入当前正在运行的任务）。"
                } else {
                    "Usage: /q <message> — force the message to run as its own queued turn (never steered into the running one)."
                })
                .await?;
                self.note(CommandHandled, "success", "/q", Value::Null).await;
            }
            return Ok(true);
        }
        let queue_escape = escape.is_some();
        let effective = if queue_escape {
            Rc::new(NormalizedBridgeMessage { text: strip_core_queue_prefix(&message.text), ..(**message).clone() })
        } else {
            message.clone()
        };
        if channel.should_defer_new_input() {
            return Err(defer_core_queued_turn(input, &effective).await);
        }

        // FIFO: /q and quoted replies deliberately never JOIN an attachment burst
        // (should_batch_core_message excludes both), so with a burst still parked in
        // its quiet window they used to enqueue AHEAD of images the user sent earlier —
        // inverting send order and answering the caption before the pictures exist.
        // Flush the burst first; this message then queues behind it.
        if (queue_escape || message.reply_context.is_some()) && queue_pending_core_batch_now(input, &message.conversation_key, *locale) && queue_escape {
            self.reply(if *locale == Locale::Zh {
                "已先提交上一批附件；这条消息已紧接着排队。"
            } else {
                "Submitted the earlier attachment batch first; this message is queued immediately after it."
            })
            .await?;
        }

        // A /q message must never batch (preempt-batch mode would merge it into another
        // turn and break its "runs as its own queued turn" guarantee). Treat it like a
        // command for the batch decision, so it always lands on the single-turn queued
        // path with preempt suppressed (which gets the original slash-shaped command
        // text below, so is_slash_command keeps it a no-op).
        if !queue_escape
            && !channel.owns_message_queue_slot(&message.chat_id, &message.message_id)
            && should_batch_core_message(&input.runtime, &effective, command_text)
        {
            let pending = schedule_batched_core_turn(input, &effective, command_text, *locale, show_wait);
            channel.release_message_admission();
            channel.mark_turn_config_ready();
            return pending.await;
        }

        // App users choose steering explicitly (`src/gateway/steering.ts`); ordinary
        // sends always use the queue.
        if channel.should_defer_new_input() {
            return Err(defer_core_queued_turn(input, &effective).await);
        }

        // Pass the ORIGINAL command text: a /q message stays slash-shaped here so an
        // explicit preempt policy does not abort the turn the user asked to queue behind.
        preempt_active_core_turn_if_enabled(input, &effective, command_text, *locale).await?;
        enqueue_core_turn(input, &effective, *locale, Some(show_wait)).await
    }

    async fn stop(&self) -> Res<bool> {
        let Self { input, message, locale, .. } = self;
        if let Some(refusal) = denied_core_access_reply(&input.bridge, message, *locale).await? {
            return self.refuse_command(&refusal, "/stop").await;
        }
        let task_stopped = input.channel.stop_group_task_turns(&message.chat_id, None);
        let stopped = stop_core_conversation(&input.runtime, &message.conversation_key, Some(&input.state_dir), Some(&input.bridge), Some(*locale)).await;
        if let Some(text) = render_core_conversation_stop(&stopped, *locale, task_stopped) {
            self.reply(&text).await?;
        }
        let anything = stopped.active.is_some() || stopped.dropped_burst.is_some() || stopped.background_stopped || task_stopped;
        let metadata = stopped.dropped_burst.map_or(Value::Null, |burst| obj! { "cancelledPendingBurst": burst.members.borrow().len() });
        self.note(CommandHandled, if anything { "success" } else { "noop" }, "/stop", metadata).await;
        Ok(true)
    }

    /// The result says whether an approval was meant.
    async fn answer_approval(&self) -> Res<bool> {
        let Self { input, message, command_text, locale } = self;
        if let Some(refusal) = denied_core_access_reply(&input.bridge, message, *locale).await? {
            return self.refuse_command(&refusal, "approval").await;
        }
        let answered = handle_core_approval_text_command(ApprovalTextCommand {
            channel: input.channel.clone(),
            runtime: input.runtime.clone(),
            chat_id: message.chat_id.clone(),
            message_id: message.message_id.clone(),
            conversation_key: message.conversation_key.clone(),
            group: message.bridge_chat_type == BridgeChatType::Group,
            user_id: Some(message.bridge_user_id),
            reply_in_thread: message.in_thread(),
            text: command_text.clone(),
            locale: Some(*locale),
        })
        .await?;
        let Some(answered) = answered else { return Ok(false) };
        let metadata = obj! { "command": "approval", "choice": answered.choice, "requestId" ?: answered.request_id, "reason" ?: answered.reason };
        self.note(CommandHandled, if answered.success { "success" } else { "noop" }, "approval", metadata).await;
        Ok(true)
    }

    /// Shared access gate for the pre-queue command fast paths: a denied sender
    /// gets the standard denial reply, an allowed one proceeds. Mirrors the inline
    /// checks the /stop and approval blocks run.
    async fn access_allowed(&self, detail: &str) -> Res<bool> {
        let Self { input, message, locale, .. } = self;
        let Some(refusal) = denied_core_access_reply(&input.bridge, message, *locale).await? else { return Ok(true) };
        if input.channel.should_defer_new_input() {
            return Err(defer_core_queued_turn(input, message).await);
        }
        if detail == "message" {
            self.reply(&refusal).await?;
            self.note(TurnCompleted, "denied", "access denied", Value::Null).await;
        } else {
            self.refuse_command(&refusal, detail).await?;
        }
        Ok(false)
    }

    async fn refuse_command(&self, refusal: &str, detail: &str) -> Res<bool> {
        self.reply(refusal).await?;
        self.note(CommandHandled, "denied", detail, obj! { "rejected": "unauthorized-user" }).await;
        Ok(true)
    }

    async fn set_group_mode(&self) -> Res<String> {
        let Self { input, message, command_text, locale } = self;
        let arguments: Vec<&str> = re!(r"\s+").split(trim(command_text)).into_iter().skip(1).collect();
        apply_gateway_group_mode(GroupModeRequest {
            state_dir: input.state_dir.clone(),
            chat_id: Some(message.chat_id.clone()),
            group: message.bridge_chat_type == BridgeChatType::Group,
            action: arguments.join(" ").to_lowercase(),
            locale: *locale,
            default_mention: Some(input.require_mention_in_group != Some(false)),
        })
        .await
    }

    fn command_input(&self, create_run_card: Option<CreateRunCard>) -> CommandInput {
        let input = &self.input;
        CommandInput {
            channel: input.channel.clone(),
            bridge: input.bridge.clone(),
            runtime: input.runtime.clone(),
            state_dir: input.state_dir.clone(),
            instance_name: input.instance_name.clone(),
            request_approval: Rc::new(|input| Box::pin(request_core_approval(input))),
            require_mention_in_group: input.require_mention_in_group,
            abort_signal: None,
            conversation_resume: None,
            is_current_goal_session: None,
            workspace_override: input.workspace_override.clone(),
            resolve_engine_workspace: None,
            create_run_card,
        }
    }

    async fn answer_command(&self, text: &str, detail: &str, metadata: Value) -> Res {
        send_core_markdown(&self.input.channel, &self.message.chat_id, text, reply_to_message(&self.message)).await?;
        self.note(CommandHandled, "success", detail, metadata).await;
        Ok(())
    }

    async fn reply(&self, text: &str) -> Res {
        self.input.channel.send(&self.message.chat_id, SendInput::Text(text.to_owned()), reply_to_message(&self.message)).await.map(drop)
    }

    async fn note(&self, kind: tb_state::timeline_log::TimelineEventType, outcome: &str, detail: &str, metadata: Value) {
        append_turn_event(&self.input.state_dir, &self.message, kind, outcome, detail, metadata).await;
    }
}

fn meeting_disabled_text(locale: Locale) -> &'static str {
    if locale == Locale::Zh {
        "VC 入会功能未启用。在 `~/.cctb/<instance>/config.json` 中设置 `\"meeting\": {\"enabled\": true}` 并重启后可用。注意：机器人入会接口需要飞书侧 beta 白名单，详见 docs/full-reference.md。"
    } else {
        "VC meeting support is disabled. Set `\"meeting\": {\"enabled\": true}` in `~/.cctb/<instance>/config.json` and restart. Note: the bot-join API additionally requires Feishu-side beta allowlisting; see docs/full-reference.md."
    }
}
