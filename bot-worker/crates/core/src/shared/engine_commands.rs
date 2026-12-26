//! `src/core/shared/engine-commands.ts`: `/compact`, `/context`,
//! `/ultrareview` and `/swarm`, which the running engine answers.
//!
//! Its `/engine` is left out: the only caller lets just these four through and
//! answers `/engine` itself.
use std::cell::Cell;
use std::rc::Rc;

use tb_cards::turn_termination::{CoreTurnTermination, classify_core_turn_termination};
use tb_core_api::{Bridge, ConversationScope, TurnInput};
use tb_delivery::errors::{ErrorPhase, render_core_user_facing_error};
use tb_delivery::shared::turn_bookkeeping::{CommandSuccess, append_command_success_audit_event_best_effort};
use tb_engine_api::errors::{CANCELLATION_UNCONFIRMED, STOP_TOO_LATE};
use tb_engine_api::{ContextUsage, Engine, EngineStreamEvent, EventSink, Locale, event_sink};
use tb_engine_kit::error_classification::{FailureCategory, classify_failure};
use tb_js::string::{group_digits, to_fixed, trim};
use tb_js::{AbortSignal, Res, Value, json, re};
use tb_locale::{host_t, is_chinese_locale};
use tb_protocol::approval_mode::render_antigravity_legacy_command_unavailable;

use super::{CommandMessage, Reply, turn_context};

/// A stop belongs to the run slot, even when the engine could not confirm it.
/// The caller decides the outcome before sending a receipt or recording success.
pub(crate) fn is_command_stop(error: &tb_js::JsError, signal: Option<&AbortSignal>) -> bool {
    signal.is_some_and(AbortSignal::is_aborted)
        || error.is(CANCELLATION_UNCONFIRMED)
        || error.is(STOP_TOO_LATE)
        || classify_core_turn_termination(error, signal) == CoreTurnTermination::Interrupted
}

fn is_compact_command(text: &str) -> bool {
    re!(r"^\/compact(?:@\w+)?(?:\s|$)", "i").test(trim(text))
}

/// The command as the engine reads it, with what the reader wrote after it.
fn native_command(text: &str) -> String {
    re!(r"^(\/\w+)(?:@\w+)?").replace_with(trim(text), |found| found.at(1).to_ascii_lowercase())
}

fn is_ultrareview_command(text: &str) -> bool {
    re!(r"^\/ultrareview(?:@\w+)?(?:\s|$)", "i").test(trim(text))
}

fn is_context_command(text: &str) -> bool {
    re!(r"^\/context(?:@\w+)?(?:\s|$)", "i").test(trim(text))
}

fn is_swarm_command(text: &str) -> bool {
    re!(r"^\/swarm(?:@\w+)?(?:\s|$)", "i").test(trim(text))
}

fn render_context_usage(usage: Option<&ContextUsage>, locale: Locale, engine_name: &str) -> String {
    let used = usage.and_then(|usage| usage.projected_tokens.or(usage.pressure_tokens));
    let window = usage.and_then(|usage| usage.context_window).filter(|window| *window > 0);
    let Some((used, window)) = used.zip(window) else {
        return host_t!(locale, "当前还没有可用的上下文统计。先发送一条消息，让 {0} 获得 provider 用量样本后再试。", engine_name);
    };
    let format = |tokens: u64| group_digits(tokens as f64);
    let percent = to_fixed((used as f64 / window as f64 * 100.0).clamp(0.0, 100.0), 1);
    let summary = host_t!(locale, "上下文：约 {0} / {1} token（{2}%）", format(used), format(window), percent);
    match usage.and_then(|usage| usage.pressure_tokens) {
        Some(sample) => format!("{summary}\n{}", host_t!(locale, "最近一次 provider 样本：{0} token", format(sample))),
        None => summary,
    }
}

#[derive(Clone)]
pub struct LocalEngineCommand {
    pub state_dir: String,
    pub started_at: i64,
    pub locale: Locale,
    pub engine: Engine,
    /// The Antigravity transport is ACP, the only one with a native `/compact`
    /// and context usage.
    pub antigravity_acp: bool,
    pub antigravity_legacy_normal: bool,
    pub disable_runtime_timeout: bool,
    pub workspace_path: Option<String>,
    /// The folder of the session the conversation resumed.
    pub resume_workspace: Option<String>,
    pub message: CommandMessage,
    pub instance_name: String,
    pub reply: Reply,
    pub abort_signal: Option<AbortSignal>,
    pub bridge: Bridge,
}

/// Whether the command was answered; otherwise the engine gets the text.
pub async fn handle_local_engine_core_command(input: &LocalEngineCommand) -> Res<bool> {
    let text = &input.message.text;
    let (compact, swarm) = (is_compact_command(text), is_swarm_command(text));
    if input.antigravity_legacy_normal && (compact || swarm) {
        let (name, command) = if compact { ("compact", "/compact") } else { ("swarm", "/swarm") };
        let text = render_antigravity_legacy_command_unavailable(input.locale, command);
        return input.refuse(name, &text, "legacy-normal-approval").await;
    }
    if compact {
        return input.compact().await;
    }
    if is_ultrareview_command(text) {
        return input.ultrareview().await;
    }
    if is_context_command(text) {
        return input.context().await;
    }
    if swarm && input.engine == Engine::Antigravity && !input.antigravity_acp {
        let text = if is_chinese_locale(input.locale) {
            "当前 Antigravity Bot 运行在 print 模式，不支持 `/swarm`（仅 `agy acp` 交互运行时支持 `/swarm`）。本次未向模型发送任何内容；请新建使用 ACP 运行时的 Antigravity Bot 后重试。"
        } else {
            "`/swarm` is not available on Antigravity's print runtime (only the `agy acp` interactive runtime supports `/swarm`). Nothing was sent to the model; create a new Antigravity Bot on the ACP runtime to use `/swarm`."
        };
        return input.refuse("swarm", text, "print-runtime").await;
    }
    Ok(false)
}

impl LocalEngineCommand {
    async fn send(&self, text: &str) -> Res {
        (self.reply)(text.to_owned()).await
    }

    async fn audit(&self, command: &str, text: &str, metadata: Value) {
        let done = CommandSuccess { started_at: self.started_at, command, response_text: Some(text), metadata };
        let context = turn_context(&self.instance_name, &self.reply);
        append_command_success_audit_event_best_effort(&self.state_dir, &context, &self.message, done).await;
    }

    async fn refuse(&self, command: &str, text: &str, reason: &str) -> Res<bool> {
        self.send(text).await?;
        self.audit(command, text, json!({ "rejected": reason })).await;
        Ok(true)
    }

    fn workspace(&self) -> Option<String> {
        self.resume_workspace.clone().or_else(|| self.workspace_path.clone())
    }

    /// Gives the engine its own command and returns what it said.
    async fn native(&self, command: &str, on_engine_event: Option<EventSink>) -> Res<String> {
        let turn = TurnInput {
            chat_id: self.message.chat_id,
            user_id: self.message.user_id,
            chat_type: self.message.chat_type.clone(),
            conversation_key: Some(self.message.conversation_key.clone()),
            locale: Some(self.locale),
            text: command.to_owned(),
            workspace_override: self.workspace(),
            disable_runtime_timeout: self.disable_runtime_timeout,
            abort_signal: self.abort_signal.clone(),
            on_engine_event,
            ..TurnInput::default()
        };
        Ok(self.bridge.handle_authorized_message(turn).await?.response.text)
    }

    async fn compact(&self) -> Res<bool> {
        let locale = self.locale;
        match self.engine {
            // Keep Pi/OMP's native command suffix, extension callbacks and turn scope.
            Engine::Pi | Engine::Omp => return Ok(false),
            Engine::Claude | Engine::Kimi | Engine::Deepseek | Engine::Opencode => {}
            Engine::Antigravity if self.antigravity_acp => {}
            _ => {
                let text = host_t!(
                    locale,
                    "/compact 仅支持 Claude、Kimi、DeepSeek 与 OpenCode 引擎。当前引擎不会执行本地上下文压缩；如需清空当前会话，请使用 /reset。"
                );
                return self.refuse("compact", &text, "wrong-engine").await;
            }
        }
        self.send(&host_t!(locale, "正在压缩会话上下文...")).await?;
        // Claude takes what follows the command as instructions for the summary, and states a finished
        // compaction in an event of its own. Its text is empty then, and otherwise says why there was none.
        let claude = self.engine == Engine::Claude;
        let confirmed = Rc::new(Cell::new(false));
        let compacted: Res<String> = async {
            let command = if claude { native_command(&self.message.text) } else { "/compact".to_owned() };
            let seen = confirmed.clone();
            let observer = claude.then(|| {
                event_sink(move |event| {
                    if matches!(event, EngineStreamEvent::ContextCompaction { status, .. } if status == "completed") {
                        seen.set(true);
                    }
                })
            });
            let answer = self.native(&command, observer).await?;
            let text = self.compact_receipt(&answer, confirmed.get());
            self.send(&text).await?;
            Ok(text)
        }
        .await;
        let text = match compacted {
            Ok(text) => text,
            Err(error) if is_command_stop(&error, self.abort_signal.as_ref()) => return Err(error),
            Err(error) => {
                // Do NOT reset the session on a compact failure. Compaction is NOT the
                // same as a reset: it would have kept the conversation (summarized), while
                // a reset throws it away. Silently resetting here destroyed the very
                // conversation the user was trying to preserve. Leave the session intact
                // and let the user decide whether to /reset.
                // commands/execute reports summary rejection as text, without an error code.
                // It does not say whether the summary was too long or unusable for another reason.
                let summary_rejected = self.engine == Engine::Deepseek
                    && trim(error.message()) == "Compaction could not produce a useful summary. The attempt is recorded in the session log.";
                let text = if classify_failure(&error) == FailureCategory::Auth {
                    render_core_user_facing_error(&error, ErrorPhase::Engine, locale)
                } else if summary_rejected {
                    host_t!(locale, "这次没有压缩上下文。DeepSeek 没能生成有效的摘要，原有内容已保留。可以继续对话，有新内容后再试。")
                } else {
                    host_t!(locale, "这次没能压缩上下文，会话保持不变。如果想清空、重新开始，请发送 /reset。")
                };
                self.send(&text).await?;
                text
            }
        };
        self.audit("compact", &text, json!({})).await;
        Ok(true)
    }

    /// Some native commands acknowledge a background start or a no-op.
    /// Neither proves compression finished. Keep other engines' receipts intact.
    fn compact_receipt(&self, answer: &str, confirmed: bool) -> String {
        let (locale, receipt) = (self.locale, trim(answer));
        let claude = self.engine == Engine::Claude;
        if self.engine == Engine::Deepseek && receipt == "No compactable history yet."
            || claude && !confirmed && re!(r"^(?:Error: )?(?:No|Not enough) messages to compact\b", "u").test(receipt)
        {
            return host_t!(locale, "当前会话没有足够的内容可压缩。");
        }
        if self.engine == Engine::Kimi && re!(r"^Context compaction started(?:[.\s…]|$)", "u").test(receipt) {
            return host_t!(locale, "Kimi 已开始在后台压缩上下文。完成前发送新消息可能会取消这次压缩。");
        }
        if claude && !confirmed {
            let failed = host_t!(locale, "这次没能压缩上下文，会话保持不变。如果想清空、重新开始，请发送 /reset。");
            return if receipt.is_empty() { failed } else { format!("{failed}\n\n{receipt}") };
        }
        let done = host_t!(locale, "上下文已压缩。");
        if claude || receipt.is_empty() { done } else { format!("{done}\n\n{answer}") }
    }

    async fn ultrareview(&self) -> Res<bool> {
        if self.engine != Engine::Claude {
            return self.refuse("ultrareview", &host_t!(self.locale, "/ultrareview 仅支持 Claude 引擎（Opus 4.7+）。"), "wrong-engine").await;
        }
        self.send(&host_t!(self.locale, "正在进行代码审查...")).await?;
        self.relay("ultrareview", &native_command(&self.message.text)).await
    }

    /// Claude answers a command of its own; its failure reads as after an ordinary message.
    async fn relay(&self, command: &str, text: &str) -> Res<bool> {
        let answer = match self.native(text, None).await {
            Err(error) if is_command_stop(&error, self.abort_signal.as_ref()) => return Err(error),
            Err(error) => render_core_user_facing_error(&error, ErrorPhase::Engine, self.locale),
            Ok(answer) => answer,
        };
        self.send(&answer).await?;
        self.audit(command, &answer, json!({})).await;
        Ok(true)
    }

    async fn context(&self) -> Res<bool> {
        let name = match self.engine {
            Engine::Omp => "oh-my-pi (omp)",
            Engine::Pi => "Pi",
            Engine::Opencode => "OpenCode",
            Engine::Deepseek => "DeepSeek Harness",
            Engine::Antigravity if self.antigravity_acp => "Antigravity",
            Engine::Claude => return self.relay("context", "/context").await,
            _ => {
                let text = host_t!(self.locale, "/context 仅支持 Claude 或 DeepSeek 引擎。当前引擎不暴露本地上下文查询。");
                return self.refuse("context", &text, "wrong-engine").await;
            }
        };
        // Pi and OMP are asked in the folder of the Bot first.
        let workspace = match self.engine {
            Engine::Pi | Engine::Omp => self.workspace_path.clone().or_else(|| self.resume_workspace.clone()),
            _ => self.workspace(),
        };
        let scope = ConversationScope::new(self.message.chat_id, self.message.conversation_key.clone());
        let usage = self.bridge.get_context_usage(scope, workspace.as_deref(), false).await?;
        let text = render_context_usage(usage.as_ref(), self.locale, name);
        self.send(&text).await?;
        self.audit("context", &text, json!({})).await;
        Ok(true)
    }
}
