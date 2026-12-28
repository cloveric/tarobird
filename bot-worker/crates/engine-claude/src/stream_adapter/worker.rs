//! One long-lived Claude Code process: its start, its output and its end.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::{
    AnswerPhase, AppPlatformTools, EngineStreamEvent, EventSink, HistoryAnchor, HistoryBoundary, Origin, SteeringApplication, TaskNotification,
};
use tb_engine_kit::engine_timeouts::timeout_minutes;
use tb_engine_kit::turn_instructions::combine_instructions;
use tb_engine_kit::{Env, TextTail};
use tb_js::json::stringify;
use tb_js::string::{len16, trim};
use tb_js::timer::{Timer, set_timeout};
use tb_js::{JsError, Map, Promise, Res, Value, bail, json, number, obj, warn};
use tb_locale::{Locale, host_t};
use tb_media::native_search_mcp::claude_managed_search_servers;
use tb_protocol::approval_mode::ApprovalMode;
use tb_state::logical_session::is_logical_session_id;

use super::ClaudeStreamAdapter;
use super::send::EngineOptions;
use super::types::*;
use crate::app_mcp::{CLAUDE_APP_MCP_SERVER, ClaudeAppMcp, INITIALIZATION_ERROR};
use crate::clock::now_ms;
use crate::errors::claude_error;
use crate::instructions_file::{ClaudeFileName, ClaudeInstructionsFile, create_claude_instructions_file};
use crate::kill::{engine_children, kill_process_tree};
use crate::native_control::ClaudeNativeControl;
use crate::scoped_events::ClaudeScopedEvents;
use crate::side_question::side_channel_closed;
use crate::task_list::ClaudeTaskList;
use crate::text::{append_claude_mcp_warnings, looks_like_claude_stream_json_line, render_claude_stream_exit_error, with_dropped_steer_notice};
use crate::turn_recovery::{ClaudeInterruptedTurn, is_claude_no_response_placeholder};

pub(super) struct WorkerRequest<'a> {
    pub agent_instructions: Option<&'a str>,
    pub bridge_instructions: Option<&'a str>,
    pub approval_mode: ApprovalMode,
    pub workspace_path: Option<&'a str>,
    pub options: &'a EngineOptions,
    pub app_tools: Option<&'a AppPlatformTools>,
    pub assert_before_child_spawn: Option<Rc<dyn Fn() -> Res>>,
    pub extra_workspaces: &'a [String],
}

/// Files of a process that did not start, or has ended.
async fn clean_up(files: [Option<ClaudeInstructionsFile>; 2]) {
    for file in files.into_iter().flatten() {
        let _ = file.cleanup().await;
    }
}

/// `Promise.allSettled(deliveries)`, but no longer than two seconds.
async fn settle_shutdown_deliveries(deliveries: Vec<Promise<()>>) {
    let all = async {
        for delivery in deliveries {
            let _ = delivery.await;
        }
    };
    let _ = tokio::time::timeout(Duration::from_millis(2000), all).await;
}

fn origin_of(task: &BackgroundTask) -> Origin {
    if task.is_bound() { Origin::Bound } else { Origin::Unattributed }
}

fn summary_of(task: &BackgroundTask) -> Option<String> {
    task.meta.summary.clone().filter(|summary| !summary.is_empty())
}

impl ClaudeStreamAdapter {
    pub(super) async fn get_or_create_worker(&self, session_id: &str, request: WorkerRequest<'_>) -> Res<WorkerRef> {
        if self.is_destroyed() {
            bail!("Adapter destroyed");
        }
        if self.session_restarts.exiting(session_id).is_some() {
            bail!("Claude's old process is still exiting");
        }
        let (options, approval_mode, app_tools) = (request.options, request.approval_mode, request.app_tools);
        let combined_key = combine_instructions(request.agent_instructions, request.bridge_instructions);
        let permission_mode = if approval_mode == ApprovalMode::Normal { options.permission_mode.as_deref().unwrap_or("manual") } else { "bypassPermissions" };
        let chrome_integration = options.chrome;
        let fast_mode = options.fast_mode;
        let options_key = format!(
            "{}:{}:{permission_mode}:{chrome_integration}",
            options.effort.as_deref().unwrap_or_default(),
            options.model.as_deref().unwrap_or_default()
        );
        let mut session_id = session_id.to_owned();
        if let Some(existing) = self.worker(&session_id) {
            let same_workspaces = existing.workspace_path.as_deref() == request.workspace_path && existing.extra_workspaces == request.extra_workspaces;
            let same_tools = match (app_tools, existing.app_mcp.borrow().as_ref()) {
                (Some(tools), Some(installed)) => installed.matches(tools),
                (tools, installed) => tools.is_none() && installed.is_none(),
            };
            if existing.instructions == combined_key
                && existing.approval_mode == approval_mode
                && existing.engine_options_key == options_key
                && existing.fast_mode.get() == fast_mode
                && !existing.speed_setting_deferred.get()
                && same_tools
                && same_workspaces
            {
                existing.deferred_settings_key.take();
                return Ok(existing);
            }
            if existing.pending_turn.borrow().is_some() || existing.continuation_turn.borrow().is_some() || existing.stop_fence.borrow().is_some() {
                bail!("Cannot reconfigure Claude session while a turn is in flight");
            }
            // Sweep first: a background task whose completion notification never arrived
            // lingers for backgroundTaskMaxAgeMs (6h by default) and would otherwise
            // hard-block every /model, /effort, /approval or workspace change for that
            // whole window — the idle sweeper only prunes workers it visits.
            self.prune_expired_background_tasks(&existing, now_ms());
            // A finished task can still own a live native review. Reconfiguration
            // must not replace that process while a human input is joining it.
            let count = existing.running_task_count() + usize::from(self.task_notification_turn_busy(&existing));
            if count > 0 {
                let plural = if count == 1 { "" } else { "s" };
                let retry = if count == 1 { "it finishes" } else { "they finish" };
                if existing.chrome_integration != chrome_integration {
                    bail!(
                        "Claude browser integration changed while background tasks are still running. Wait for them to finish before sending the next task; the current work was not interrupted."
                    );
                }
                if !same_workspaces {
                    bail!(
                        "Claude session has {count} background task{plural} still running, so its workspace cannot be changed yet. Retry once {retry}, or send /reset to start a fresh session."
                    );
                }
                if existing.approval_mode != approval_mode || existing.permission_mode != permission_mode {
                    bail!(
                        "Claude session has {count} background task{plural} still running, so its approval mode cannot be changed yet. Retry once {retry}, or send /reset to start a fresh session."
                    );
                }
                let deferred_key = format!("{}:{options_key}:{fast_mode:?}", combined_key.as_deref().unwrap_or_default());
                let known = existing.deferred_settings_key.borrow_mut().replace(deferred_key.clone());
                if known.as_ref() != Some(&deferred_key) {
                    warn!(
                        "Deferring Claude engine settings for session {} until {count} background task{plural} finish.",
                        existing.session().unwrap_or_else(|| session_id.clone()),
                    );
                }
                return Ok(existing);
            }
            session_id = existing.session().unwrap_or(session_id);
            kill_process_tree(existing.child.pid(), Default::default());
            self.remove_worker(&existing);
        }

        let mut args: Vec<String> = [
            "-p",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--forward-subagent-text",
            "--permission-prompt-tool",
            "stdio",
            // Explicit off prevents the user's global Claude default from overriding
            // this Bot's browser-access choice. Never modify the shared profile.
            if chrome_integration { "--chrome" } else { "--no-chrome" },
        ]
        .map(str::to_owned)
        .to_vec();
        let mut push = |parts: &[&str]| args.extend(parts.iter().map(|part| (*part).to_owned()));
        for tool_name in &self.options.disallowed_tools {
            push(&["--disallowedTools", tool_name]);
        }
        let logical = is_logical_session_id(&session_id);
        if !logical {
            push(&["-r", &session_id]);
        }
        match approval_mode {
            ApprovalMode::Bypass => push(&["--dangerously-skip-permissions"]),
            ApprovalMode::FullAuto => push(&["--permission-mode", "bypassPermissions"]),
            _ => push(&["--permission-mode", permission_mode]),
        }
        if let Some(effort) = filled(options.effort.as_deref()) {
            push(&["--effort", effort]);
        }
        if let Some(model) = filled(options.model.as_deref()) {
            push(&["--model", model]);
        }
        // Non-interactive Claude Code requires launch-time --settings opt-in for fastMode;
        // omit --settings when unset to preserve untouched defaults and older CLI compat.
        if let Some(fast_mode) = fast_mode {
            push(&["--settings", &stringify(&json!({ "fastMode": fast_mode }))]);
        }
        if let Some(workspace) = filled(request.workspace_path) {
            push(&["--add-dir", workspace]);
        }
        for folder in request.extra_workspaces {
            push(&["--add-dir", folder]);
        }

        // One additive --mcp-config (no --strict-mcp-config): user, project and
        // plugin servers still load. The search entry carries no credential values.
        let search_plan = self.options.native_search_mcp.as_ref().and_then(|plan| plan());
        let search_servers = claude_managed_search_servers(search_plan.as_ref(), &self.child_env, request.workspace_path).await;
        let instructions_file = create_claude_instructions_file(combined_key.as_deref(), ClaudeFileName::Instructions).await?;
        let mut app_mcp_config_file = None;
        if app_tools.is_some() || search_servers.is_some() {
            let mut servers = Map::new();
            if app_tools.is_some() {
                servers.insert(CLAUDE_APP_MCP_SERVER.to_owned(), json!({ "type": "sdk", "name": CLAUDE_APP_MCP_SERVER }));
            }
            servers.extend(search_servers.clone().unwrap_or_default());
            let config = stringify(&obj! { "mcpServers": Value::Object(servers) });
            match create_claude_instructions_file(Some(&config), ClaudeFileName::AppMcp).await {
                Ok(file) => app_mcp_config_file = file,
                Err(error) => {
                    clean_up([instructions_file, None]).await;
                    return Err(error);
                }
            }
        }
        for (flag, file) in [("--mcp-config", &app_mcp_config_file), ("--append-system-prompt-file", &instructions_file)] {
            if let Some(file) = file {
                push(&[flag, &file.path]);
            }
        }

        let credential_at_spawn = self.quota_cache.capture("spawn").credential_revision;
        let mut env: Env = (*self.child_env).clone();
        if let Some(plan) = search_plan.filter(|plan| search_servers.is_some() && !plan.process_env.is_empty()) {
            env.assign(&plan.process_env);
        }
        let start = async {
            if let Some(check) = &request.assert_before_child_spawn {
                check()?;
            }
            let child = self.spawn_claude(args, request.workspace_path.map(str::to_owned), env)?;
            child.spawned().await?;
            if self.is_destroyed() {
                kill_process_tree(child.pid(), Default::default());
                bail!("Adapter destroyed");
            }
            Ok(child)
        };
        let child = match start.await {
            Ok(child) => child,
            Err(error) => {
                clean_up([instructions_file, app_mcp_config_file]).await;
                return Err(error);
            }
        };

        self.quota_worker_sequence.set(self.quota_worker_sequence.get() + 1);
        let worker = Rc::new_cyclic(|this: &std::rc::Weak<Worker>| {
            let (writer, commands) = ((self.downgrade(), this.clone()), (self.downgrade(), this.clone()));
            Worker {
                native_turn_open: Cell::new(false),
                scoped: ClaudeScopedEvents::new(),
                task_list: ClaudeTaskList::default(),
                app_mcp: RefCell::default(),
                app_mcp_unavailable: Cell::new(false),
                child: child.clone(),
                children: engine_children(child.pid()),
                stdout: RefCell::new(StdoutState::new()),
                stderr_tail: RefCell::new(TextTail::new(MAX_STDERR_TAIL_CHARS)),
                current_session_id: RefCell::new((!logical).then(|| session_id.clone())),
                fresh_cost_ledger: Cell::new(logical),
                workspace_path: request.workspace_path.map(str::to_owned),
                extra_workspaces: request.extra_workspaces.to_vec(),
                pending_turn: RefCell::default(),
                on_engine_event: RefCell::default(),
                background_tasks: RefCell::default(),
                finished_background_task_ids: RefCell::default(),
                retired_background_task_ids: RefCell::default(),
                discussion_answer: RefCell::default(),
                collected_background_task_ids: RefCell::default(),
                task_output_tool_use_ids: RefCell::default(),
                explicit_background_tool_use_ids: RefCell::default(),
                background_tool_owners: RefCell::default(),
                ambiguous_background_calls: RefCell::default(),
                pending_task_notification: RefCell::default(),
                suppress_next_task_notification_assistant: Cell::new(false),
                task_notification_turn_active: Cell::new(false),
                task_notification_waiters: RefCell::default(),
                queued_task_notifications: RefCell::default(),
                task_notification_assistant_text: RefCell::default(),
                task_notification_delivery_text: RefCell::default(),
                last_activity_at: Cell::new(now_ms()),
                instructions: combined_key,
                instructions_file,
                app_mcp_config_file,
                approval_mode,
                engine_options_key: options_key,
                chrome_integration,
                fast_mode: Cell::new(fast_mode),
                speed_setting_deferred: Cell::new(false),
                skip_fast_mode_result: Cell::new(false),
                observed_model: RefCell::default(),
                observed_fast_mode_on: Cell::new(None),
                observed_fast_mode_disabled_reason: RefCell::default(),
                permission_mode: permission_mode.to_owned(),
                deferred_settings_key: RefCell::default(),
                retired: Cell::new(false),
                side: RefCell::default(),
                session_approved_keys: RefCell::default(),
                pending_approval_by_key: RefCell::default(),
                pending_permission_requests: RefCell::default(),
                control: ClaudeNativeControl::new(
                    move |payload| {
                        if let (Some(adapter), Some(worker)) = (writer.0.upgrade(), writer.1.upgrade()) {
                            adapter.write_json(&worker, &payload);
                        }
                    },
                    Some(Box::new(move |uuid, state| {
                        if let (Some(adapter), Some(worker)) = (commands.0.upgrade(), commands.1.upgrade()) {
                            adapter.handle_command_lifecycle(&worker, uuid, state);
                        }
                    })),
                ),
                stop_fence: RefCell::default(),
                continuation_turn: RefCell::default(),
                steer_observers: RefCell::default(),
                native_inputs: RefCell::default(),
                native_input_by_uuid: RefCell::default(),
                native_awaiting_reply: RefCell::default(),
                task_tokens: RefCell::default(),
                token_by_task: RefCell::default(),
                goal: WorkerGoal { armed: Cell::new(false), condition: RefCell::default(), turn: RefCell::new(GoalTurnEvidence::new(false, None, None)) },
                quota: Rc::new(QuotaRecord {
                    id: self.quota_worker_sequence.get(),
                    credential_revision: credential_at_spawn,
                    snapshot: RefCell::default(),
                    snapshot_seq: Cell::new(0),
                    usage: RefCell::default(),
                    unasked: RefCell::default(),
                    model: RefCell::default(),
                    context: RefCell::default(),
                    asking: RefCell::default(),
                }),
            }
        });
        self.listen(&worker);

        self.workers.borrow_mut().insert(session_id, worker.clone());
        if let Some(tools) = app_tools {
            let writer = (self.downgrade(), Rc::downgrade(&worker));
            let active = writer.clone();
            let app_mcp = ClaudeAppMcp::new(
                tools.definitions.clone(),
                move |payload| {
                    if let (Some(adapter), Some(worker)) = (writer.0.upgrade(), writer.1.upgrade()) {
                        adapter.write_json(&worker, &payload);
                    }
                },
                Some(Rc::new(move || {
                    if let (Some(adapter), Some(worker)) = (active.0.upgrade(), active.1.upgrade()) {
                        adapter.mark_worker_activity(&worker);
                    }
                })),
            );
            *worker.app_mcp.borrow_mut() = Some(app_mcp.clone());
            app_mcp.start();
        }
        Ok(worker)
    }

    fn listen(&self, worker: &WorkerRef) {
        let child = &worker.child;
        let (this, target) = (self.clone(), worker.clone());
        child.stdout().on_data(move |chunk| {
            this.mark_worker_activity(&target);
            let text = target.stdout.borrow_mut().decoder.write(chunk);
            this.handle_stdout(&target, &text);
        });
        let (this, target) = (self.clone(), worker.clone());
        child.stderr().on_data(move |chunk| {
            this.mark_worker_activity(&target);
            // Claude stream-json emits structured events on stdout; stderr is only used on hard failure.
            target.stderr_tail.borrow_mut().push(chunk);
        });
        let (this, target) = (self.clone(), worker.clone());
        child.stdin().on_error(move |error| this.stop_broken_worker(&target, error.clone()));
        let (this, target) = (self.clone(), worker.clone());
        child.on_error(move |error| this.fail_worker(&target, error.clone()));
        let (this, target, closed) = (self.clone(), worker.clone(), child.closed());
        tb_js::spawn(async move {
            let code = closed.await.ok().and_then(|exit| exit.code);
            let trailing = target.stdout.borrow_mut().decoder.end();
            // Force the residual JSONL record through even when the CLI exits
            // without writing a final newline.
            this.handle_stdout(&target, &(trailing + "\n"));
            let reported = target.pending().and_then(|turn| turn.assistant_error.read()).filter(|error| !error.is_empty());
            // Only a death nobody asked for: a retired process was ended with its
            // whole tree, and a clean exit settled its own.
            target.children.end(!target.retired.get() && code != Some(0));
            let message = reported.unwrap_or_else(|| render_claude_stream_exit_error(code, target.stderr_tail.borrow().text()));
            this.fail_worker(&target, claude_error(message));
            // A crash notification is best-effort while the service remains alive;
            // destroy_internal() separately awaits the same delivery during shutdown.
            tb_js::spawn(this.fail_background_tasks(&target));
            this.remove_worker(&target);
        });
    }

    pub(super) fn stop_broken_worker(&self, worker: &WorkerRef, error: JsError) {
        // The write that failed may be the first sign that Claude is gone.
        worker.children.end(true);
        self.fail_worker(worker, error);
        kill_process_tree(worker.child.pid(), Default::default());
        self.remove_worker(worker);
    }

    fn handle_stdout(&self, worker: &WorkerRef, chunk: &str) {
        let lines = worker.stdout.borrow_mut().lines.push(chunk);
        for raw in lines {
            let line = trim(&raw);
            if line.is_empty() {
                continue;
            }
            if line.len() > MAX_LINE_BUFFER_BYTES {
                let length = len16(line);
                if length > MAX_LINE_BUFFER_BYTES && self.abort_on_oversized_line(worker, length, looks_like_claude_stream_json_line(line)) {
                    return;
                }
            }
            self.handle_message(worker, line);
        }
        let (length, structured) = {
            let lines = &mut worker.stdout.borrow_mut().lines;
            let length = lines.pending_length();
            (length, length > MAX_LINE_BUFFER_BYTES && lines.has_structured_prefix())
        };
        if length > MAX_LINE_BUFFER_BYTES {
            self.abort_on_oversized_line(worker, length, structured);
        }
    }

    /// Returns true (and fails+kills the worker) if the line is over the hard
    /// limit for its kind: 1 MiB for other output or 64 MiB for stream-json.
    fn abort_on_oversized_line(&self, worker: &WorkerRef, length: usize, is_structured: bool) -> bool {
        if is_structured && length <= MAX_STRUCTURED_LINE_BUFFER_BYTES {
            return false;
        }
        let message = if is_structured { "Engine structured output exceeded maximum buffer size" } else { "Engine output exceeded maximum buffer size" };
        self.fail_worker(worker, JsError::new(message));
        kill_process_tree(worker.child.pid(), Default::default());
        true
    }

    pub(super) fn publish_turn_success(
        &self,
        worker: &WorkerRef,
        pending: &TurnRef,
        text: &str,
        usage: Promise<Option<tb_engine_api::AdapterUsage>>,
        dropped: usize,
    ) {
        // The turn ended with this result; its promise settles after the usage record.
        self.release_goal_evidence(worker, pending);
        let event_text = with_dropped_steer_notice(text, dropped, pending.locale);
        let session_id = worker.session().filter(|session| !session.is_empty());
        if !pending.internal {
            // A command written alone did not carry the interrupted-turn note; the next message still does.
            if let Some(session_id) = &session_id
                && !pending.host_command
            {
                self.turn_recovery.clear(session_id, worker.workspace_path.as_deref());
            }
            // The prompt's uuid is the one this adapter wrote on it, and the last answer's is Claude's own:
            // both name transcript messages, so a fork through this turn needs no guess about which they are.
            let last_assistant = pending.last_assistant_uuid.read().filter(|uuid| !uuid.is_empty());
            if let (Some(_), Some(session_id), Some(last)) = (&self.history_helper, &session_id, last_assistant) {
                let anchor = HistoryAnchor {
                    session_id: session_id.clone(),
                    input_id: pending.native_command.read(),
                    rewind: false,
                    fork: true,
                    fork_boundary: Some(HistoryBoundary::AfterTurn),
                    data: Some(Map::from_iter([("lastMessageId".to_owned(), Value::from(last))])),
                };
                self.emit_engine_event(worker, EngineStreamEvent::HistoryAnchor { anchor }, pending.on_engine_event.as_ref());
            }
            let partial = pending.partial_text.read();
            let visible = partial.as_ref().is_some_and(|partial| {
                let text = partial.text.borrow();
                !trim(text.visible()).is_empty() && !is_claude_no_response_placeholder(text.visible())
            });
            let foreground_task_ids: Vec<String> = if tb_engine_api::is_aborted(pending.abort_signal.as_ref()) {
                Vec::new()
            } else {
                let receipts = pending.foreground_task_receipts.borrow();
                receipts
                    .iter()
                    .flatten()
                    .filter(|(_, receipt)| receipt.answered.get() || visible && !same_partial(partial.as_ref(), receipt.partial_at_receipt.as_ref()))
                    .map(|(task_id, _)| task_id.clone())
                    .collect()
            };
            let event = tb_engine_api::ResultEvent {
                text: event_text.clone(),
                session_id: worker.session(),
                foreground_task_ids: (!foreground_task_ids.is_empty()).then_some(foreground_task_ids),
            };
            self.emit_engine_event(worker, EngineStreamEvent::Result(event), pending.on_engine_event.as_ref());
        }
        let trimmed = trim(&event_text);
        let text = if trimmed.is_empty() {
            host_t(pending.locale.unwrap_or(Locale::En), "Claude 本轮已结束，未返回文字回复。", &[])
        } else {
            trimmed.to_owned()
        };
        let (pending, session_id) = (pending.clone(), worker.session());
        tb_js::spawn(async move {
            let usage = usage.await.ok().flatten();
            pending.resolve(tb_engine_api::AdapterResponse { text, session_id, usage, ..Default::default() });
        });
    }

    pub(super) fn write_json(&self, worker: &WorkerRef, payload: &Value) {
        if worker.retired.get() {
            return;
        }
        self.mark_worker_activity(worker);
        self.write_line(worker, payload);
    }

    /// Writes one message; a broken pipe ends the worker.
    pub(super) fn write_line(&self, worker: &WorkerRef, payload: &Value) {
        let written = worker.child.stdin().write(stringify(payload) + "\n");
        if written.is_settled() && matches!(written.peek(), Some(Ok(()))) {
            return;
        }
        let (this, worker) = (self.clone(), worker.clone());
        tb_js::spawn(async move {
            if let Err(error) = written.await {
                this.stop_broken_worker(&worker, error);
            }
        });
    }

    /// The returned promise never fails: event delivery is best-effort and
    /// must not break the engine turn.
    pub(super) fn emit_engine_event(&self, worker: &Worker, event: EngineStreamEvent, handler: Option<&EventSink>) -> Promise<()> {
        let chosen = match handler {
            Some(handler) => Some(handler.clone()),
            None => {
                let active = self.active_pending_turn(worker);
                // Nothing of the host's own goal command is published.
                if active.as_ref().is_some_and(|turn| turn.internal) {
                    return Promise::resolved(());
                }
                active.and_then(|turn| turn.on_engine_event.clone()).or_else(|| worker.on_engine_event.read())
            }
        };
        let Some(chosen) = chosen else { return Promise::resolved(()) };
        self.pending_event_deliveries.set(self.pending_event_deliveries.get() + 1);
        self.watch_delivery(chosen(event))
    }

    /// Counts a delivery as pending until its receiver has handled it.
    fn watch_delivery(&self, delivery: Promise<()>) -> Promise<()> {
        let done = |adapter: &ClaudeStreamAdapter| adapter.pending_event_deliveries.set(adapter.pending_event_deliveries.get().saturating_sub(1));
        if delivery.is_settled() {
            done(self);
            return Promise::resolved(());
        }
        let this = self.clone();
        Promise::start(async move {
            let _ = delivery.await;
            done(&this);
            Ok(())
        })
    }

    pub(super) async fn destroy_internal(&self) {
        self.idle_sweep_timer.take();
        // A history helper still running is ended; its caller reports what it knows, which may be nothing.
        self.history_abort.abort();
        self.isolated_answers.abort();
        let runs: Vec<Promise<()>> = self.history_runs.borrow().values().cloned().collect();
        for run in runs {
            let _ = run.await;
        }
        let mut deliveries = Vec::new();
        let workers = self.distinct_workers();
        self.workers.take();
        for worker in workers {
            let error = JsError::new("Adapter destroyed");
            self.reject_task_notification_waiters(&worker, &error);
            let answer = worker.discussion_answer.read();
            if let Some(answer) = answer {
                (answer.finish)(Err(error.clone()));
            }
            if let Some(pending) = worker.pending() {
                self.remember_interrupted_turn(&worker, &pending);
                self.clear_pending_turn_timeout(&pending);
                pending.reject(JsError::new("Adapter destroyed"));
                worker.pending_turn.take();
            }
            if let Some(held) = worker.continuing() {
                if let Some(continuation) = held.continuation.read() {
                    continuation.timer.take();
                }
                worker.continuation_turn.take();
                self.clear_pending_turn_timeout(&held);
                let steers = held.steers.read();
                for uuid in &steers {
                    self.report_steer(&worker, uuid, SteeringApplication::Dropped { reason: "engine_exit".to_owned() });
                }
                held.reject(JsError::new("Adapter destroyed"));
            }
            // fail_background_tasks clears its in-memory records before its first await,
            // so the ensuing child close cannot emit duplicate terminal events.
            let delivery = self.fail_background_tasks(&worker);
            deliveries.push(Promise::start(async move {
                delivery.await;
                Ok(())
            }));
            kill_process_tree(worker.child.pid(), Default::default());
            self.remove_worker(&worker);
        }
        let sides: Vec<_> = self.side_processes.borrow().values().cloned().collect();
        deliveries.extend(sides.into_iter().map(|side| Promise::start(async move { side.dispose().await })));
        for delivery in deliveries {
            let _ = delivery.await;
        }
        self.turn_recovery.flush().await;
        self.session_usage.flush().await;
    }

    pub(super) fn mark_worker_activity(&self, worker: &WorkerRef) {
        worker.last_activity_at.set(now_ms());
        // Any byte from the worker (stdout event, stderr line, our own write) proves
        // the CLI is alive, so the inactivity watchdog restarts from zero.
        self.arm_turn_inactivity_watchdog(worker);
    }

    /// (Re)arms the per-turn INACTIVITY watchdog. Fires only when the worker has been
    /// completely silent for turnInactivityTimeoutMs, in which case the CLI is wedged:
    /// kill it and reject the turn with a message the failure classifier maps to
    /// `engine-timeout` ("turn became inactive after N minutes"), so the user is told
    /// the turn stalled and how to lift the cap instead of "restart the instance".
    pub(super) fn arm_turn_inactivity_watchdog(&self, worker: &WorkerRef) {
        let pending = worker.pending_turn.borrow();
        let (Some(pending), Some(timeout_ms)) = (pending.as_ref(), self.turn_inactivity_timeout_ms) else { return };
        if pending.inactivity_timeout_disabled || timeout_ms == 0 {
            return;
        }
        // Even a missing admission receipt cannot prove that the review's long
        // silent tool is wedged. Keep the input uncertain, owned and cancellable;
        // only its own native started event arms a foreground watchdog.
        if pending.native_admission.get() && !pending.native_started.get() {
            return;
        }
        pending.silent_until.set(Some(tokio::time::Instant::now() + Duration::from_millis(timeout_ms)));
        // A streaming turn arrives here for every delta: the running timer
        // looks at the moved deadline when it fires, instead of a new one each time.
        if pending.timeout.borrow().is_none() {
            *pending.timeout.borrow_mut() = Some(self.watchdog_timer(worker, pending, timeout_ms));
        }
    }

    fn watchdog_timer(&self, worker: &WorkerRef, pending: &TurnRef, wait_ms: u64) -> Timer {
        let (this, worker, pending) = (self.clone(), worker.clone(), pending.clone());
        set_timeout(wait_ms, move || {
            let left = pending.silent_until.get().map(|until| until.saturating_duration_since(tokio::time::Instant::now())).unwrap_or_default();
            if !left.is_zero() {
                let wait_ms = left.as_nanos().div_ceil(1_000_000) as u64;
                let timer = this.watchdog_timer(&worker, &pending, wait_ms);
                drop(pending.timeout.borrow_mut().replace(timer));
                return;
            }
            pending.timeout.take();
            if !worker.is_pending(&pending) {
                return;
            }
            let minutes = timeout_minutes(this.turn_inactivity_timeout_ms.unwrap_or_default());
            let error = JsError::new(format!(
                "Claude turn became inactive after {minutes} minutes with no engine output; the wedged CLI was stopped. Send /timeout off before a genuinely long silent task."
            ));
            kill_process_tree(worker.child.pid(), Default::default());
            this.fail_worker(&worker, error);
            this.remove_worker(&worker);
        })
    }

    pub(super) fn reap_idle_workers(&self) {
        let now = now_ms();
        for worker in self.distinct_workers() {
            self.advance_task_notification_queue(&worker);
            self.prune_expired_background_tasks(&worker, now);
            if self.worker_has_pending_work(&worker) || now - worker.last_activity_at.get() < self.options.idle_worker_ttl_ms {
                continue;
            }
            kill_process_tree(worker.child.pid(), Default::default());
            self.remove_worker(&worker);
        }
    }

    pub(super) fn prune_expired_background_tasks(&self, worker: &WorkerRef, now: i64) {
        let max_age = self.options.background_task_max_age_ms;
        if max_age <= 0 {
            return;
        }
        let owners: Vec<(String, i64)> = worker.background_tool_owners.borrow().iter().map(|(key, owner)| (key.clone(), owner.borrow().last_seen_at)).collect();
        for (call_id, last_seen_at) in owners {
            if now - last_seen_at >= max_age && !worker.tasks().iter().any(|task| task.borrow().call_key().as_ref() == Some(&call_id)) {
                worker.forget_call(&call_id);
            }
        }
        let mut pruned_pending = false;
        let tasks: Vec<(String, TaskRef)> = worker.background_tasks.borrow().iter().map(|(id, task)| (id.clone(), task.clone())).collect();
        for (task_id, task) in tasks {
            let task = task.borrow().clone();
            if now - task.last_seen_at < max_age {
                continue;
            }
            let pending_artifacts = task.has_queued_background_artifacts();
            if let Some(lifetime) = &task.artifact_binding_lifetime {
                lifetime.abort();
            }
            if pending_artifacts {
                self.retire_background_task(worker, &task_id);
            }
            worker.scoped.finish_task(&task_id, "unknown");
            if let Some(scope) = &task.review_scope {
                worker.scoped.finish(scope, "unknown");
            }
            worker.background_tasks.borrow_mut().shift_remove(&task_id);
            pruned_pending |= worker.notification().is_some_and(|pending| pending.borrow().meta.task_id.as_ref() == Some(&task_id));
            if let Some(key) = task.call_key() {
                worker.forget_call(&key);
            }
            // Emit a terminal notification so the timeline pair settles (the
            // restart busy-guard would otherwise block restarts until ITS stale
            // cutoff) — but SUPPRESSED: six silent hours with a live worker means
            // the result was almost always consumed in-turn (TaskOutput), where
            // the CLI never sends an out-of-band completion. The first real-world
            // firing produced only false "failed" alarms for succeeded gates.
            let hours = number::round(max_age as f64 / 3_600_000.0);
            let event = TaskNotification {
                origin: Some(origin_of(&task)),
                scope_id: task.review_scope.as_ref().map(|scope| scope.scope.id.clone()),
                text: format!(
                    "{} produced no completion notification for {hours}h and was settled quietly.",
                    task.meta.summary.as_deref().unwrap_or("Background task")
                ),
                session_id: worker.session(),
                task_id: task.meta.task_id.clone(),
                status: Some("unknown".to_owned()),
                reason: pending_artifacts.then(|| "no_result".to_owned()),
                note: pending_artifacts.then(|| "artifact_delivery_unconfirmed".to_owned()),
                suppress_user_delivery: (!pending_artifacts).then_some(true),
                summary: summary_of(&task),
                ..TaskNotification::default()
            };
            self.emit_engine_event(worker, EngineStreamEvent::TaskNotification(Box::new(event)), task.on_engine_event.as_ref());
        }

        let pending = worker.notification();
        let expired = pending.as_ref().map(|pending| pending.borrow().clone()).filter(|pending| {
            now - pending.last_seen_at >= max_age
                && filled(pending.meta.task_id.as_deref()).is_none_or(|task_id| !worker.background_tasks.borrow().contains_key(task_id))
        });
        if let Some(pending) = expired.as_ref().filter(|_| !pruned_pending) {
            if let Some(scope) = &pending.review_scope {
                worker.scoped.finish(scope, "unknown");
            }
            if let Some(key) = pending.call_key() {
                worker.forget_call(&key);
            }
            let event = TaskNotification {
                origin: Some(if pending.turn_id.is_some() { Origin::Bound } else { Origin::Unattributed }),
                scope_id: pending.review_scope.as_ref().map(|scope| scope.scope.id.clone()),
                text: format!(
                    "{} produced no terminal result before the safety timeout and was settled quietly.",
                    pending.meta.summary.as_deref().unwrap_or("Background task review")
                ),
                session_id: worker.session(),
                task_id: pending.meta.task_id.clone(),
                status: Some("unknown".to_owned()),
                suppress_user_delivery: Some(true),
                summary: summary_of(pending),
                ..TaskNotification::default()
            };
            self.emit_engine_event(worker, EngineStreamEvent::TaskNotification(Box::new(event)), pending.on_engine_event.as_ref());
        }
        if pruned_pending || expired.is_some() {
            report_answer_progress(worker.notification().as_ref(), AnswerPhase::Unknown, None);
            worker.pending_task_notification.take();
            worker.suppress_next_task_notification_assistant.set(false);
            worker.task_notification_turn_active.set(false);
            if worker.pending_turn.borrow().is_none() && worker.continuation_turn.borrow().is_none() {
                worker.native_turn_open.set(false);
            }
            worker.clear_review_text();
            self.anchor_queued_task_notifications(worker, now);
            self.resolve_task_notification_waiters(worker);
        }
    }

    pub(super) fn fail_worker(&self, worker: &WorkerRef, error: JsError) {
        let side = worker.side.read();
        if let Some(side) = side {
            side.fail_all(&side_channel_closed(None));
        }
        worker.control.close(&error);
        if let Some(held) = worker.continuing() {
            self.drop_held_continuation(worker, &held, "engine_exit", false);
        }
        if let Some(pending) = worker.pending() {
            let steers = pending.steers.read();
            for uuid in &steers {
                self.report_steer(worker, uuid, SteeringApplication::Dropped { reason: "engine_exit".to_owned() });
            }
        }
        self.finish_native_inputs(worker);
        self.release_stop_fence(worker);
        report_answer_progress(worker.notification().as_ref(), AnswerPhase::Interrupted, None);
        self.reject_task_notification_waiters(worker, &error);
        let answer = worker.discussion_answer.read();
        if let Some(answer) = answer {
            (answer.finish)(Err(error.clone()));
        }
        if let Some(pending) = worker.pending() {
            self.remember_interrupted_turn(worker, &pending);
            worker.scoped.finish_turn(pending.turn_id, "error");
            worker.pending_turn.take();
            self.clear_pending_turn_timeout(&pending);
            let warnings = pending.engine_warnings.read();
            pending.reject(if warnings.is_empty() {
                error
            } else {
                let message = append_claude_mcp_warnings(error.message(), &warnings);
                if error.is(INITIALIZATION_ERROR) {
                    // The pre-prompt fallback checks both the class and the reason.
                    JsError::class(&[INITIALIZATION_ERROR], message).with("reason", error.get("reason"))
                } else if error.is("ClaudeError") {
                    claude_error(message)
                } else {
                    JsError::new(message)
                }
            });
        }
    }

    pub(super) fn remember_interrupted_turn(&self, worker: &Worker, pending: &Turn) {
        let Some(session_id) = worker.session().filter(|session| !session.is_empty()) else { return };
        if !pending.prompt_written.get() || pending.observed_tool_calls.get() == 0 {
            return;
        }
        let turn = ClaudeInterruptedTurn {
            started_at: pending.started_at.get() as f64,
            stopped_at: now_ms() as f64,
            tool_calls: pending.observed_tool_calls.get() as f64,
            tool_results: pending.observed_tool_results.get() as f64,
            pending_tools: pending.pending_tool_names.borrow().values().cloned().collect(),
        };
        self.turn_recovery.remember(&session_id, worker.workspace_path.as_deref(), turn);
    }

    pub(super) fn clear_pending_turn_timeout(&self, pending: &Turn) {
        pending.background_completion_timer.take();
        pending.approval_abort_controller.abort();
        pending.abort_listener.take();
        pending.timeout.take();
    }

    /// Terminalize outstanding background tasks when their worker dies (parity
    /// with the Kimi adapter): the CLI process that would deliver the completion
    /// notification is gone, so without this the timeline pair stays open — the
    /// user never learns the task died, and the restart busy-guard blocks
    /// service restarts until the 6h stale cutoff (the ccfcc1 astock incident).
    ///
    /// The records are cleared at once; the returned future only waits for the deliveries.
    pub(super) fn fail_background_tasks(&self, worker: &WorkerRef) -> impl Future<Output = ()> + use<> {
        report_answer_progress(worker.notification().as_ref(), AnswerPhase::Interrupted, None);
        // Queued cross-turn notifications reference tasks terminalized right here;
        // installing one later would resurrect a pending review on a dead worker.
        worker.queued_task_notifications.take();
        let mut deliveries = vec![worker.scoped.close()];
        let tasks = worker.tasks();
        if tasks.is_empty() {
            return settle_shutdown_deliveries(deliveries);
        }
        let now = now_ms();
        for task in tasks {
            let task = task.borrow().clone();
            // A task that has been silent for over an hour was almost always
            // consumed in-turn already (no out-of-band completion ever comes for
            // those) — settle its pairing quietly instead of alarming the user.
            // A recently-active task killed mid-run stays visible: that is a real
            // interruption worth reporting.
            let silent_ms = now - task.last_seen_at;
            let pending_artifacts = task.has_queued_background_artifacts();
            if let Some(lifetime) = &task.artifact_binding_lifetime {
                lifetime.abort();
            }
            let observed = filled(task.meta.task_id.as_deref()).is_some_and(|task_id| worker.finished_background_task_ids.borrow().contains(task_id));
            let status = if observed { task.meta.status.as_deref().unwrap_or("unknown") } else { "interrupted" };
            let summary = task.meta.summary.as_deref().unwrap_or("Background task");
            let suppress = !pending_artifacts && (observed || silent_ms >= self.options.background_task_silent_suppress_ms);
            let event = TaskNotification {
                origin: Some(origin_of(&task)),
                scope_id: task.review_scope.as_ref().map(|scope| scope.scope.id.clone()),
                reason: Some(if observed { "no_result" } else { "engine_exit" }.to_owned()),
                text: if observed {
                    format!("{summary}: {status}; completion was observed and no separate review remained when the worker closed.")
                } else {
                    format!("{summary} stopped because the Claude engine process exited before completion.")
                },
                session_id: worker.session(),
                task_id: task.meta.task_id.clone(),
                status: Some(status.to_owned()),
                note: pending_artifacts.then(|| "artifact_delivery_unconfirmed".to_owned()),
                suppress_user_delivery: suppress.then_some(true),
                summary: summary_of(&task),
                output_file: task.meta.output_file.clone().filter(|file| !file.is_empty()),
                ..TaskNotification::default()
            };
            deliveries.push(self.emit_engine_event(worker, EngineStreamEvent::TaskNotification(Box::new(event)), task.on_engine_event.as_ref()));
        }
        worker.background_tasks.take();
        worker.finished_background_task_ids.take();
        worker.task_output_tool_use_ids.take();
        worker.explicit_background_tool_use_ids.take();
        worker.background_tool_owners.take();
        worker.pending_task_notification.take();
        worker.suppress_next_task_notification_assistant.set(false);
        worker.task_notification_turn_active.set(false);
        worker.clear_review_text();
        settle_shutdown_deliveries(deliveries)
    }

    pub(super) fn remove_worker(&self, worker: &WorkerRef) {
        let side = worker.side.read();
        if let Some(side) = side {
            side.fail_all(&side_channel_closed(None));
        }
        worker.control.close(&JsError::new("Claude worker removed"));
        self.finish_native_inputs(worker);
        self.release_stop_fence(worker);
        report_answer_progress(worker.notification().as_ref(), AnswerPhase::Interrupted, None);
        if !worker.retired.replace(true) {
            let permissions = worker.pending_permission_requests.take();
            for permission in permissions.values() {
                permission.abort();
            }
            // Scope observers bypass emit_engine_event. Retain their existing aggregate
            // delivery after deleting the worker, including already-closed final cards.
            // Do not use the bounded shutdown wait: natural CLI close must not let a
            // graceful Host drain overtake persistence that is still in progress.
            self.pending_event_deliveries.set(self.pending_event_deliveries.get() + 1);
            self.watch_delivery(worker.scoped.close());
        }
        let app_mcp = worker.app_mcp.read();
        if let Some(app_mcp) = app_mcp {
            app_mcp.close(None);
        }
        self.workers.borrow_mut().retain(|_, candidate| !Rc::ptr_eq(candidate, worker));
        tb_js::spawn(clean_up([worker.instructions_file.clone(), worker.app_mcp_config_file.clone()]));
    }
}
