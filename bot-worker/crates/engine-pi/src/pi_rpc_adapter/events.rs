//! What Pi and its extensions report, as it reaches the owner.
use std::collections::VecDeque;
use std::rc::Rc;

use tb_engine_api::{ApprovalDecision, ApprovalRequest, Engine, EngineStreamEvent, Locale, ToolUse};
use tb_engine_kit::abort_race::race_abort;
use tb_engine_kit::literal_command_output::literal_command_output;
use tb_js::json::ValueExt;
use tb_js::string::{group_digits, len16, trim};
use tb_js::timer::set_timeout;
use tb_js::{AbortController, AbortSignal, Promise, Value, json, path, spawn};
use tb_locale::host_t;

use super::state::{Turn, Worker};
use super::steer::assistant_text;
use super::{Adapter, EDITOR_PREFILL_LIMIT, NOTICE_BACKLOG_LIMIT, is_thinking_level, locale_or_en};
use crate::pi_native_types::{PiExtensionError, PiNativeEvent, PiQueue, widget_value};
use crate::pi_rpc_protocol::{PiExtensionUiRequest, PiExtensionUiResponse, PiSessionEvent, PiUiMethod, pi_display_text, sanitize_pi_error_text};
use crate::pi_turn_mapper::{is_pi_dialog, pi_dialog_question, pi_dialog_response};

/// Who shows something.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum UiSource {
    Extension,
    Host,
}

/// A notice of the adapter itself.
pub(super) fn warning(text: String) -> PiNativeEvent {
    PiNativeEvent::Notify { level: "warning".to_owned(), text }
}

fn keep_last<T>(kept: &mut VecDeque<T>, entry: T) {
    kept.push_back(entry);
    while kept.len() > NOTICE_BACKLOG_LIMIT {
        kept.pop_front();
    }
}

/// `{ questions: [question] }`
pub(super) fn questions(question: &Value) -> Value {
    json!({ "questions": [question] })
}

impl Adapter {
    pub(super) fn handle_event(self: &Rc<Self>, worker: &Rc<Worker>, event: &PiSessionEvent) {
        let turn = worker.turn();
        let raw = &event.raw;
        let text = |key: &str| raw.str_prop(key).unwrap_or_default();
        match event.kind() {
            "tool_execution_start" if raw.prop("args").and_then(|args| args.str_prop("command")).is_some() => {
                worker.children.started(text("toolCallId"), false)
            }
            "tool_execution_end" => worker.children.finished(text("toolCallId")),
            "agent_start" => worker.state.borrow_mut().is_streaming = true,
            "agent_settled" => worker.state.borrow_mut().is_streaming = false,
            "queue_update" => {
                let texts = |key: &str| raw.arr_prop(key).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
                *worker.queue.borrow_mut() = PiQueue { steering: texts("steering"), follow_up: texts("followUp") };
                self.publish_state(worker);
            }
            "thinking_level_changed" => {
                if is_thinking_level(text("level")) {
                    worker.state.borrow_mut().thinking_level = Some(text("level").to_owned());
                }
                self.publish_state(worker);
            }
            "session_info_changed" => {
                worker.state.borrow_mut().session_name = raw.str_prop("name").map(str::to_owned);
                self.publish_state(worker);
            }
            "compaction_start" => {
                worker.state.borrow_mut().is_compacting = true;
                self.publish_state(worker);
            }
            "compaction_end" => {
                worker.state.borrow_mut().is_compacting = false;
                self.publish_state(worker);
            }
            "extension_error" => {
                let diagnostic = PiExtensionError {
                    extension_path: path::basename(text("extensionPath")).to_owned(),
                    event: sanitize_pi_error_text(text("event"), 100),
                    error: sanitize_pi_error_text(text("error"), crate::pi_rpc_protocol::PI_ERROR_TEXT_LIMIT),
                };
                self.publish(&worker.session_id(), &PiNativeEvent::ExtensionError(diagnostic.clone()));
                match turn.as_ref().filter(|turn| !turn.done.is_settled()) {
                    Some(turn) => self.emit_extension_error(turn, &diagnostic),
                    None => keep_last(&mut worker.extension_errors.borrow_mut(), diagnostic),
                }
            }
            _ => {}
        }
        let Some(turn) = turn else { return };
        self.note_activity(&turn);
        let message = raw.prop("message");
        let assistant = || message.and_then(|message| message.str_prop("role")) == Some("assistant");
        match event.kind() {
            "compaction_start" => turn.auto_compacting.set(matches!(text("reason"), "threshold" | "overflow")),
            "compaction_end" | "agent_settled" => turn.auto_compacting.set(false),
            _ => {}
        }
        // A reply that ends without tool calls is the last one unless Pi continues (a queued message, a retry, an extension).
        match event.kind() {
            "message_end" if assistant() => turn.wrapping_up.set(message.and_then(|message| message.str_prop("stopReason")) != Some("toolUse")),
            "agent_start" | "turn_start" => turn.wrapping_up.set(false),
            "message_start" if assistant() => turn.wrapping_up.set(false),
            _ => {}
        }
        let mapped = turn.mapper.borrow_mut().apply(event);
        for mapped in mapped {
            turn.events.push(mapped);
        }
        if event.kind() == "message_update"
            && raw.prop("assistantMessageEvent").and_then(|update| update.str_prop("type")) == Some("text_delta")
            && let Some(progress) = &turn.input.on_progress
        {
            // Lent out, not copied: this runs for every piece of a long reply.
            let current = std::mem::take(&mut turn.mapper.borrow_mut().current_text);
            progress(&current);
            turn.mapper.borrow_mut().current_text = current;
        }
        // Pi defers a prompt sent while it settles another run (an extension's own), so that settle can come first.
        if event.kind() == "agent_settled" && turn.prompt_answered.get() {
            turn.done.resolve(());
        }
    }

    /// What an extension shows. Notices and editor text are put in front of the
    /// owner: in the running turn's stream, or at the start of the next turn.
    /// Status lines, widgets and the title are standing state, kept for
    /// `get_state` and subscribers.
    pub(super) fn publish_ui(&self, worker: &Rc<Worker>, event: PiNativeEvent, source: UiSource) {
        self.publish(&worker.session_id(), &event);
        let turn = worker.turn();
        let locale = turn.as_ref().and_then(|turn| turn.input.locale);
        let loc = locale_or_en(locale);
        let (shown, notice) = match event {
            PiNativeEvent::Status { key, text } => {
                let mut ui = worker.ui.borrow_mut();
                match text.filter(|text| !text.is_empty()) {
                    Some(text) => drop(ui.status.insert(key, text.into())),
                    None => drop(ui.status.shift_remove(&key)),
                }
                return;
            }
            PiNativeEvent::Widget { key, lines, placement } => {
                let mut ui = worker.ui.borrow_mut();
                match lines.filter(|lines| !lines.is_empty()) {
                    Some(lines) => drop(ui.widgets.insert(key, widget_value(&lines, &placement))),
                    None => drop(ui.widgets.shift_remove(&key)),
                }
                return;
            }
            PiNativeEvent::Title(title) => {
                worker.ui.borrow_mut().title = Some(title);
                return;
            }
            PiNativeEvent::EditorText(text) => {
                worker.propose_editor_text(&text);
                (format!("{}:\n{text}", host_t!(loc, "[Pi 扩展] 建议的输入")), false)
            }
            PiNativeEvent::Notify { text, .. } => {
                let from = if source == UiSource::Host { "[Pi]".to_owned() } else { host_t!(loc, "[Pi 扩展]") };
                (format!("{from} {text}"), true)
            }
            PiNativeEvent::State(_) | PiNativeEvent::ExtensionError(_) | PiNativeEvent::SessionReplaced { .. } => return,
        };
        // Marked as coming from Pi or one of its extensions, so it is never read as something the model wrote.
        // The Host can take an earlier text block as the answer (an empty or placeholder result) and act on its
        // delivery tags; an extension's words are shown as written, never executed.
        let line = self.shown_not_executed(&shown, locale);
        if let Some(turn) = turn.filter(|turn| !turn.done.is_settled()) {
            if notice {
                turn.noticed.set(true);
            }
            turn.events.push(assistant_text(line, worker.session_id()));
            return;
        }
        keep_last(&mut worker.backlog.borrow_mut(), line);
    }

    pub(super) fn flush_backlog(&self, turn: &Rc<Turn>) {
        let worker = turn.worker();
        for line in worker.backlog.take() {
            turn.events.push(assistant_text(line, worker.session_id()));
        }
        for error in worker.extension_errors.take() {
            self.emit_extension_error(turn, &error);
        }
    }

    fn emit_extension_error(&self, turn: &Turn, error: &PiExtensionError) {
        turn.extension_errors.set(turn.extension_errors.get() + 1);
        if turn.extension_errors.get() > NOTICE_BACKLOG_LIMIT {
            return;
        }
        let label = host_t!(turn.locale(), "[Pi 扩展错误]");
        let line = format!("{label} {} ({}): {}", error.extension_path, error.event, error.error);
        turn.events.push(assistant_text(self.shown_not_executed(&line, turn.input.locale), turn.worker().session_id()));
    }

    pub(super) fn with_extension_error_notice(&self, turn: &Turn, text: String) -> String {
        // Extension diagnostics can contain text that resembles a delivery directive.
        // Keep their details in the process; only a fixed count belongs in the final answer.
        let warning = match turn.extension_errors.get() {
            0 => return text,
            1 => host_t!(turn.locale(), "[Pi] 本轮出现 1 个扩展错误；详情见本轮运行过程。"),
            count => host_t!(turn.locale(), "[Pi] 本轮出现 {0} 个扩展错误；详情见本轮运行过程。", count),
        };
        if trim(&text).is_empty() { warning } else { format!("{text}\n\n{warning}") }
    }

    /// A native command's reply can echo anything: the last reply (`/copy`), a
    /// session name, a typed argument, an entry's text. When the Host would act
    /// on something in it, the whole reply goes out as one literal block, which
    /// every Host parser reads as displayed text; nothing is hidden or rewritten.
    /// Should even that still read as an instruction, the text is withheld.
    pub(super) fn shown_not_executed(&self, text: &str, locale: Option<Locale>) -> String {
        literal_command_output(text, self.options.carries_host_directives.as_deref(), || {
            host_t!(locale_or_en(locale), "[Pi] 这条命令的回复里有会被当作投递指令的文本，没有在这里显示。")
        })
    }

    pub(super) fn handle_extension_ui(self: &Rc<Self>, worker: &Rc<Worker>, request: &PiExtensionUiRequest) {
        let show = |event| self.publish_ui(worker, event, UiSource::Extension);
        match &request.method {
            PiUiMethod::Notify { message, kind } => {
                let text = sanitize_pi_error_text(message, 2_000);
                if !text.is_empty() {
                    show(PiNativeEvent::Notify { level: kind.clone().unwrap_or_else(|| "info".to_owned()), text });
                }
                return;
            }
            PiUiMethod::SetStatus { key, text } => {
                let text = text.as_deref().filter(|text| !text.is_empty()).map(pi_display_text);
                return show(PiNativeEvent::Status { key: key.clone(), text });
            }
            PiUiMethod::SetWidget { key, lines, placement } => {
                let lines = lines.as_ref().map(|lines| lines.iter().map(|line| pi_display_text(line)).collect());
                let placement = placement.clone().unwrap_or_else(|| "aboveEditor".to_owned());
                return show(PiNativeEvent::Widget { key: key.clone(), lines, placement });
            }
            PiUiMethod::SetTitle { title } => return show(PiNativeEvent::Title(pi_display_text(title))),
            PiUiMethod::SetEditorText { text } => return show(PiNativeEvent::EditorText(pi_display_text(text))),
            PiUiMethod::Select { .. } | PiUiMethod::Confirm { .. } | PiUiMethod::Input { .. } | PiUiMethod::Editor { .. } => {}
        }
        if !is_pi_dialog(request) {
            return;
        }
        let cancel = || worker.client.respond_extension_ui(&PiExtensionUiResponse::cancelled(&request.id));
        let turn = worker.turn();
        let locale = locale_or_en(turn.as_ref().and_then(|turn| turn.input.locale));
        let (Some(turn), Some(question)) = (turn.filter(|turn| !turn.stop_requested.get()), pi_dialog_question(request, locale)) else { return cancel() };
        let Some(ask) = turn.input.on_approval_request.clone() else { return cancel() };
        if let PiUiMethod::Editor { prefill: Some(prefill), .. } = &request.method
            && len16(prefill) > EDITOR_PREFILL_LIMIT
        {
            // Cancelling keeps the extension's original text; a truncated "edit" would silently destroy the rest.
            cancel();
            let size = group_digits(len16(prefill) as f64);
            let text = host_t!(
                locale,
                "一个扩展要求编辑 {0} 个字符的文本，超过了这里编辑卡片能容纳的 16,000 个字符。这次编辑已取消，原文没有改动；这类编辑请在 Pi 的终端界面里做。",
                size
            );
            return self.publish_ui(worker, warning(text), UiSource::Host);
        }
        worker.add_dialog(request);
        turn.begin_wait();
        // Pi resolves a timed dialog on its own and sends no "closed" record, so withdraw the card at the same moment.
        let withdraw = AbortController::new();
        let expiry = request.timeout.filter(|ms| *ms > 0.0).map(|ms| {
            let withdraw = withdraw.clone();
            // Beyond the range of a timer Node fires at once.
            set_timeout(if ms > 2_147_483_647.0 { 1 } else { (ms as u64).max(1) }, move || withdraw.abort())
        });
        let signal = AbortSignal::any([turn.signal(), withdraw.signal()]);
        let (adapter, worker, request) = (self.clone(), worker.clone(), request.clone());
        spawn(async move {
            // Held until the answer: the signals above depend on it.
            let _withdraw = withdraw;
            let asked = {
                let (turn, worker, signal, input) = (turn.clone(), worker.clone(), signal.clone(), questions(&question));
                move || {
                    Promise::start(async move {
                        let session_id = worker.session_id();
                        let _ = turn.emit(permission_request("AskUserQuestion", &input, None, &session_id)).await;
                        if signal.is_aborted() {
                            return Ok(ApprovalDecision::Deny);
                        }
                        ask(question_request(&worker, input, signal)).await
                    })
                }
            };
            let decision = race_abort(asked, &signal, || ApprovalDecision::Deny).await.unwrap_or(ApprovalDecision::Deny);
            drop(expiry);
            turn.end_wait();
            adapter.note_activity(&turn);
            if worker.dialogs.remove(&request.id).is_none() {
                return; // already cancelled by a stop
            }
            let answer = match decision {
                ApprovalDecision::Allow { updated_input, .. } if !signal.is_aborted() => {
                    pi_dialog_response(&request, question.str_prop("question").unwrap_or_default(), updated_input.as_ref(), locale)
                }
                _ => PiExtensionUiResponse::cancelled(&request.id),
            };
            worker.client.respond_extension_ui(&answer);
        });
    }
}

pub(super) fn permission_request(tool_name: &str, input: &Value, tool_use_id: Option<&str>, session_id: &str) -> EngineStreamEvent {
    EngineStreamEvent::PermissionRequest(ToolUse {
        tool_name: tool_name.to_owned(),
        tool_input: Some(input.clone()),
        tool_use_id: tool_use_id.map(str::to_owned),
        session_id: Some(session_id.to_owned()),
    })
}

pub(super) fn approval_request(worker: &Worker, tool_name: &str, input: Value, signal: AbortSignal) -> ApprovalRequest {
    ApprovalRequest {
        engine: Engine::Pi,
        tool_name: tool_name.to_owned(),
        tool_input: input,
        worker_name: None,
        cwd: Some(worker.cwd.clone()),
        session_id: Some(worker.session_id()),
        abort_signal: Some(signal),
        permission_suggestions: None,
        approval_scopes: None,
        supports_answer_progress: false,
    }
}

pub(super) fn question_request(worker: &Worker, input: Value, signal: AbortSignal) -> ApprovalRequest {
    approval_request(worker, "AskUserQuestion", input, signal)
}
