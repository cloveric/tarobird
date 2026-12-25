//! One host message: which process takes it, with which instructions.
use std::rc::Rc;

use tb_config::instance_config::{ReadOptions, read_validated_config_file, resolve_engine_override};
use tb_engine_api::{AdapterResponse, AppPlatformTools, Engine, EngineStreamEvent, TextEvent, UserMessageInput, errors};
use tb_engine_kit::turn_instructions::{prepend_private_turn_instructions, render_private_turn_instructions};
use tb_js::json::ValueExt;
use tb_js::string::{head16, len16, trim};
use tb_js::{JsError, Res, fs, re};
use tb_locale::host_t;
use tb_protocol::approval_mode::{ApprovalMode, DEFAULT_APPROVAL_MODE, normalize_approval_mode};

use super::ClaudeStreamAdapter;
use super::turn::SendTurn;
use super::types::*;
use super::worker::WorkerRequest;
use crate::app_mcp::{INITIALIZATION_ERROR, claude_app_instructions};
use crate::native_goal::{ClaudeGoalCommand, claude_goal_frame_content, parse_claude_goal_command};
use crate::text::REPLACED_BEFORE_WRITE;

const APP_TOOLS_UNAVAILABLE: &str = "Native App tools are unavailable for this turn. Use this turn's channel delivery procedures instead.";

#[derive(Clone, Debug, Default)]
pub(super) struct EngineOptions {
    pub effort: Option<String>,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    pub approval_mode: Option<ApprovalMode>,
    pub chrome: bool,
    pub fast_mode: Option<bool>,
}

/// `parts.filter(Boolean).join("\n\n")`, or nothing when that is empty.
fn paragraphs(parts: &[Option<&str>]) -> Option<String> {
    let parts: Vec<&str> = parts.iter().filter_map(|part| filled(*part)).collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// The owner of a message that may join a running review of the same conversation.
pub(super) fn review_owner(input: &UserMessageInput) -> Option<&str> {
    filled(input.input_owner_key.as_deref()).filter(|_| input.native_review_admission && !input.engine_recovery_continuation)
}

fn build_prompt(input: &UserMessageInput) -> String {
    let mut prompt = prepend_private_turn_instructions(&input.text, input.turn_instructions.as_deref());
    for file in &input.files {
        prompt.push_str("\nAttachment: ");
        prompt.push_str(file);
    }
    prompt
}

/// `/compact`, `/context` and `/ultrareview`, which the App passes on for Claude to run itself. Claude reads a
/// command only from character 0 and takes all that follows as its arguments, so it goes without this turn's
/// private guidance.
fn host_command(input: &UserMessageInput) -> Option<&str> {
    let text = trim(&input.text);
    (input.files.is_empty() && re!(r"^\/(?:(?:compact|ultrareview)(?:\s[\s\S]*)?|context)$").test(text)).then_some(text)
}

/// The user message for one host turn. An ordinary prompt is one block, as
/// before. Claude reads a slash command only from character 0 of the last
/// text block, and everything after `/goal ` becomes the goal's condition: so
/// a new goal carries this turn's private guidance and attachments in a block
/// of their own, ahead of the bare command. Both reach the model with the
/// goal's first turn; neither enters the condition or the evaluator's rule.
/// A status or clear command runs no model and is written alone.
fn build_turn_content(input: &UserMessageInput, goal_command: Option<&ClaudeGoalCommand>) -> Vec<String> {
    let Some(goal_command) = goal_command else {
        return vec![host_command(input).map_or_else(|| build_prompt(input), str::to_owned)];
    };
    let files: Vec<String> = input.files.iter().map(|file| format!("Attachment: {file}")).collect();
    let instructions = render_private_turn_instructions(input.turn_instructions.as_deref());
    let context = paragraphs(&[instructions.as_deref(), Some(&files.join("\n"))]).unwrap_or_default();
    claude_goal_frame_content(goal_command, &context)
}

impl ClaudeStreamAdapter {
    pub(super) async fn load_instructions(&self) -> Option<String> {
        let content = fs::read_text(filled(self.options.instructions_path.as_deref())?).await.ok()?;
        let trimmed = trim(&content);
        if trimmed.is_empty() {
            return None;
        }
        Some(if trimmed.len() <= MAX_INSTRUCTIONS_CHARS || len16(trimmed) <= MAX_INSTRUCTIONS_CHARS {
            trimmed.to_owned()
        } else {
            format!("{}\n\n[Instructions truncated at {MAX_INSTRUCTIONS_CHARS} characters]", head16(trimmed, MAX_INSTRUCTIONS_CHARS))
        })
    }

    pub(super) async fn load_engine_options(&self) -> Res<EngineOptions> {
        let Some(config_path) = filled(self.options.config_path.as_deref()) else {
            return Ok(EngineOptions { approval_mode: Some(ApprovalMode::Normal), chrome: self.options.enable_chrome_integration, ..EngineOptions::default() });
        };
        // Go through the shared validated reader (read_validated_config_file →
        // sanitize_config_compatibility) like the other adapters, so a stale
        // incompatible effort (e.g. `effort:"ultra"` beside `engine:"claude"`)
        // never reaches the CLI as a raw --effort flag.
        let parsed = read_validated_config_file(config_path, ReadOptions::execution()).await?;
        let parsed = tb_js::Value::Object(parsed);
        let text = |key: &str| parsed.str_prop(key).map(str::to_owned);
        Ok(EngineOptions {
            approval_mode: Some(normalize_approval_mode(parsed.prop("approvalMode")).unwrap_or(DEFAULT_APPROVAL_MODE)),
            permission_mode: Some(text("claudePermissionMode").unwrap_or_else(|| "manual".to_owned())),
            chrome: parsed.bool_prop("claudeChrome").unwrap_or(self.options.enable_chrome_integration),
            fast_mode: parsed.bool_prop("claudeFastMode"),
            effort: text("effort"),
            model: text("model"),
        })
    }

    pub(super) async fn send_message(&self, session_id: String, input: UserMessageInput) -> Res<AdapterResponse> {
        let agent_instructions = self.load_instructions().await;
        let existing_worker = self.worker(&session_id);
        if input.native_review_admission
            && (filled(input.native_input.as_ref().map(|native| native.id.as_str())).is_none()
                || !existing_worker.as_ref().is_some_and(|worker| self.can_admit_review_input(worker, review_owner(&input), None)))
        {
            return Err(self.reject_review_input(&input));
        }
        let requested_tools: Option<AppPlatformTools> =
            if existing_worker.as_ref().is_some_and(|worker| worker.app_mcp_unavailable.get()) { None } else { input.app_platform_tools.clone() };
        let bridge_instructions = match &requested_tools {
            Some(tools) => Some(claude_app_instructions(&tools.instructions)),
            None => input.instructions.clone(),
        };
        // An override changes the worker's options key, so that session gets its own --model/--effort.
        let mut options = self.load_engine_options().await?;
        if let Some((model, effort)) = &input.committed_config {
            options.model = model.clone();
            options.effort = effort.clone();
        }
        if input.engine_override.is_some() {
            let configured = (options.model.take(), options.effort.take());
            (options.model, options.effort) = resolve_engine_override(Engine::Claude, configured, input.engine_override.as_ref())?;
        }
        if let Some(captured) = &input.on_turn_config_captured {
            captured();
        }
        let approval_mode = options.approval_mode.unwrap_or(ApprovalMode::Normal);
        let effective_workspace = input.workspace_override.clone().or_else(|| self.options.workspace_path.clone());
        // The interrupted-turn note tells the model not to resume on its own. The
        // host's automatic continuation is that explicit request, so it omits the
        // note; the receipt is kept for the user's next message until a success clears it.
        let recovery_instructions =
            if input.engine_recovery_continuation { None } else { self.turn_recovery.instructions(&session_id, effective_workspace.as_deref()).await };
        if let Some(existing) = &existing_worker {
            // A soft stop leaves the interrupted native turn settling; this prompt
            // must not be written (or attributed) before that turn's terminal frames.
            self.wait_for_stop_fence(existing, input.abort_signal.as_ref()).await?;
            // A recovery may have replaced the worker meanwhile; the new one is
            // acquired below and nothing was written to the old one.
            if !existing.retired.get() {
                self.advance_task_notification_queue(existing);
                self.wait_for_review_admission(existing, &input).await?;
                self.advance_task_notification_queue(existing);
            }
        }
        if let Some(check) = &input.assert_before_input_commit {
            check()?;
        }
        let acquire = || {
            let request = WorkerRequest {
                agent_instructions: agent_instructions.as_deref(),
                bridge_instructions: bridge_instructions.as_deref(),
                approval_mode,
                workspace_path: effective_workspace.as_deref(),
                options: &options,
                app_tools: requested_tools.as_ref(),
                assert_before_child_spawn: input.assert_before_child_spawn.clone(),
                extra_workspaces: &input.extra_workspaces,
            };
            self.get_or_create_worker(&session_id, request)
        };
        // What the caller throws from here (a deferred receipt) replaces the failure.
        let report_startup_failure = |error: &JsError| -> Res {
            match &input.on_pre_input_startup_failure {
                Some(failed) if !error.is(errors::RECEIPT_DEFERRED) => failed(error),
                _ => Ok(()),
            }
        };
        let mut worker = match acquire().await {
            Ok(worker) => worker,
            Err(error) => {
                report_startup_failure(&error)?;
                return Err(error);
            }
        };
        // Tool configuration can be deferred while background work owns a worker.
        // Use only the contract actually installed on this worker. Claude may keep
        // a system-prompt snapshot on resume, so refresh the short App contract in
        // private turn guidance without resetting native history.
        let app_mcp = worker.app_mcp.read();
        let native_tools = requested_tools.clone().filter(|tools| app_mcp.as_ref().is_some_and(|installed| installed.matches(tools)));
        let turn_instructions = match &native_tools {
            Some(tools) => Some(claude_app_instructions(&paragraphs(&[Some(&tools.instructions), tools.turn_instructions.as_deref()]).unwrap_or_default())),
            None if app_mcp.is_some() || input.app_platform_tools.is_some() => {
                paragraphs(&[input.instructions.as_deref(), Some(APP_TOOLS_UNAVAILABLE), input.turn_instructions.as_deref()])
            }
            None => input.turn_instructions.clone(),
        };
        let turn_input = Rc::new(UserMessageInput {
            app_platform_tools: native_tools,
            turn_instructions: paragraphs(&[turn_instructions.as_deref(), recovery_instructions.as_deref()]),
            ..input.clone()
        });
        // Claude's own `/goal` must stay a slash command; see build_turn_content.
        let goal_command = if input.engine_recovery_continuation { None } else { parse_claude_goal_command(&input.text) };
        // One evidence record per written attempt; only the last one is this turn's.
        let goal_evidence = std::cell::RefCell::new(Vec::<Rc<GoalTurnEvidence>>::new());
        let input_committed = Rc::new(std::cell::Cell::new(false));
        let send_own_turn = |target: &WorkerRef, turn: Rc<UserMessageInput>| {
            let evidence = GoalTurnEvidence::new(false, goal_command.as_ref().map(ClaudeGoalCommand::kind), input.on_native_goal.clone());
            goal_evidence.borrow_mut().push(evidence.clone());
            let (committed, on_committed) = (input_committed.clone(), input.on_engine_input_committed.clone());
            let content = build_turn_content(&turn, goal_command.as_ref());
            let options = SendTurn {
                internal: false,
                host_command: goal_command.is_none() && host_command(&turn).is_some(),
                goal_evidence: Some(evidence),
                on_prompt_commit: Some(Box::new(move || {
                    committed.set(true);
                    if let Some(on_committed) = on_committed {
                        on_committed();
                    }
                })),
            };
            self.send_turn(target, content, turn, options)
        };
        let stopped = || tb_engine_api::is_aborted(input.abort_signal.as_ref()) || self.is_destroyed();

        let work = async {
            // A fence that opened after acquisition can end with the worker replaced
            // (explicit recovery) before this prompt was written: use the new one.
            let mut replaced = 0;
            let first = loop {
                match send_own_turn(&worker, turn_input.clone()).await {
                    Err(error) if error.is(REPLACED_BEFORE_WRITE) && replaced < 2 && !stopped() => {
                        if let Some(check) = &input.assert_before_input_commit
                            && let Err(error) = check()
                        {
                            break Err(error);
                        }
                        match acquire().await {
                            Ok(next) => worker = next,
                            Err(error) => break Err(report_startup_failure(&error).err().unwrap_or(error)),
                        }
                        replaced += 1;
                    }
                    result => break result,
                }
            };
            let response = match first {
                Ok(response) => response,
                Err(error) => {
                    if !input_committed.get() && !stopped() {
                        report_startup_failure(&error)?;
                    }
                    // Only this typed pre-prompt handshake failure is safe to retry. Never
                    // replay a model turn after an engine/tool/publish failure or user stop.
                    if !error.is(INITIALIZATION_ERROR) || stopped() {
                        return Err(error);
                    }
                    let notice = host_t(input.locale, "Claude 原生 App 工具初始化失败，本轮已改用兼容文件交付；其他会话不受影响。", &[]);
                    let event = EngineStreamEvent::AssistantText(TextEvent { text: notice, delta: false, session_id: worker.session() });
                    let _ = self.emit_engine_event(&worker, event, input.on_engine_event.as_ref()).await;
                    let request = WorkerRequest {
                        agent_instructions: agent_instructions.as_deref(),
                        bridge_instructions: input.instructions.as_deref(),
                        approval_mode,
                        workspace_path: effective_workspace.as_deref(),
                        options: &options,
                        app_tools: None,
                        assert_before_child_spawn: None,
                        extra_workspaces: &input.extra_workspaces,
                    };
                    worker = self.get_or_create_worker(&session_id, request).await?;
                    // A deterministic rejection disables only this fallback worker. A slow
                    // initialization can retry next turn, and healthy sessions stay native.
                    if error.get_str("reason").as_deref() == Some("rejected") {
                        worker.app_mcp_unavailable.set(true);
                    }
                    let fallback = UserMessageInput {
                        assert_before_input_commit: None,
                        assert_before_child_spawn: None,
                        on_pre_input_startup_failure: None,
                        app_platform_tools: None,
                        turn_instructions: paragraphs(&[input.instructions.as_deref(), input.turn_instructions.as_deref(), recovery_instructions.as_deref()]),
                        ..input.clone()
                    };
                    send_own_turn(&worker, Rc::new(fallback)).await?
                }
            };
            let evidence = goal_evidence.borrow().last().cloned();
            let native_goal = match evidence {
                Some(evidence) => self.settle_goal_turn(&worker, goal_command.as_ref(), &evidence).await,
                None => None,
            };
            Ok((response, native_goal))
        };
        let settled = work.await;
        // The turn is over, however it ended: its observer hears nothing more.
        for evidence in goal_evidence.borrow().iter() {
            evidence.on_update.take();
        }
        let (response, native_goal) = settled?;
        let next_session_id = response.session_id.filter(|next| !next.is_empty() && *next != session_id);
        if let Some(next) = &next_session_id {
            let mut workers = self.workers.borrow_mut();
            workers.shift_remove(&session_id);
            workers.insert(next.clone(), worker.clone());
            // Drop any other alias keys still pointing at this worker (earlier
            // re-keys of the same process), so the map stays bounded to one live key
            // per worker. remove_worker/reap_idle_workers tolerate aliases either way.
            workers.retain(|key, candidate| !Rc::ptr_eq(candidate, &worker) || key == next);
        }
        Ok(AdapterResponse {
            text: response.text,
            segment: false,
            session_id: next_session_id,
            // Usage must ride the return: dropping it made every Claude turn invisible
            // to /usage, budget enforcement, and telemetry (they all read result.usage).
            usage: response.usage,
            native_goal: native_goal.map(|receipt| receipt.to_value()),
        })
    }

    /// The error for a message that asked to join a running review and cannot.
    pub(super) fn reject_review_input(&self, input: &UserMessageInput) -> JsError {
        if let Some(native) = &input.native_input {
            let progress = tb_engine_api::NativeInputProgress { state: tb_engine_api::NativeInputState::Dropped, reason: Some("not_admitted".to_owned()) };
            (native.on_progress)(progress);
        }
        errors::native_input_unsent("not_admitted")
    }
}
