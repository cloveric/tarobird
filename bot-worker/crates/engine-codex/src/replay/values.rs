//! Recorded values as the port's types and back.
use std::rc::Rc;

use tb_engine_api::*;
use tb_engine_kit::Env;
use tb_engine_kit::turn_cancellation::{app_user_stop_reason, teamwork_stop_reason};
use tb_js::json::ValueExt;
use tb_js::{Deferred, JsError, Map, Promise, Res, Value, json, obj};

use super::Player;
use crate::app_server::{CodexAppServerAdapter, CodexAppServerOptions};
use crate::process_adapter::{ProcessCodexAdapter, ProcessCodexOptions};
use tb_engine_kit::thread_writer_lock::ThreadWriterLockHolder;
use tb_media::native_search_mcp::{NativeSearchMcpPlan, NativeSearchMcpPlanner};

const RECEIPT_DEFERRED: &[&str] = &["ReceiptDeferredError"];
const ABORT_ERROR: &[&str] = &["AbortError"];
const TIMEOUT_ERROR: &[&str] = &["TimeoutError"];
const TYPE_ERROR: &[&str] = &["TypeError"];

pub fn error(value: Option<&Value>) -> JsError {
    let Some(value) = value else { return JsError::aborted() };
    let message = value.str_prop("message").or(value.str_prop("text")).unwrap_or_default();
    match value.str_prop("name") {
        Some("AbortError") => JsError::class(ABORT_ERROR, message),
        Some("TimeoutError") => JsError::class(TIMEOUT_ERROR, message),
        Some("TypeError") => JsError::class(TYPE_ERROR, message),
        Some("ReceiptDeferredError") => JsError::class(RECEIPT_DEFERRED, message),
        // Two reasons have a meaning, and are known by identity.
        _ => match message {
            "Teamwork input was stopped" => teamwork_stop_reason(),
            "Task was stopped by user" => app_user_stop_reason(),
            _ => JsError::new(message),
        },
    }
}

/// Of a rejected promise or a thrown value.
pub fn error_json(error: &JsError) -> Value {
    let mut details = Map::new();
    if let Some(incomplete) = error.data::<errors::Incomplete>() {
        details.insert("reason".into(), if incomplete.reason == errors::IncompleteReason::Interrupted { "interrupted" } else { "placeholder" }.into());
        if incomplete.invalid_argument {
            details.insert("requestRejection".into(), "invalid-argument".into());
        }
        if incomplete.native_rewind {
            details.insert("nativeRewind".into(), true.into());
        }
    }
    for key in ["reason", "setting"] {
        if let Some(value) = error.get(key) {
            details.insert(key.to_owned(), value);
        }
    }
    let usage = errors::failed_turn_usage(error).map(|usage| json!(usage));
    let retry = tb_engine_kit::turn_retry::engine_retry_receipt(error).map(|retry| {
        obj! {
            "sessionId": retry.session_id, "mode": if retry.mode == tb_engine_kit::turn_retry::RetryMode::Input { "input" } else { "continue" },
            "reason": retry.reason.as_str(), "unfinishedWork" ?: retry.unfinished_work.then_some(true),
            "reconcileTools" ?: retry.reconcile_tools.as_ref().map(|_| "<function>"), "releaseTools" ?: retry.release_tools.as_ref().map(|_| "<function>"),
            "retryAfterMs" ?: retry.retry_after_ms, "usage" ?: retry.usage.as_ref().map(|usage| json!(usage)),
        }
    });
    obj! { "retry" ?: retry, "name": error.name(), "message": error.message(), "code" ?: error.code(), "usage" ?: usage, "details" ?: (!details.is_empty()).then_some(Value::Object(details)) }
}

fn list(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn owned(input: &Value, key: &str) -> Option<String> {
    input.str_prop(key).map(str::to_owned)
}

fn budget(input: &Value) -> Option<Option<u64>> {
    input.prop("tokenBudget").map(Value::as_u64)
}

pub fn env(value: Option<&Value>) -> Env {
    value.and_then(Value::as_object).into_iter().flatten().filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned()))).collect()
}

fn answered<T: Clone + 'static>(answer: Promise<Value>, read: impl Fn(&Value) -> T + 'static) -> tb_js::promise::LocalFuture<'static, Res<T>> {
    Box::pin(async move { answer.await.map(|value| read(&value)) })
}

impl Player {
    fn function(self: &Rc<Self>, input: &Value, key: &str) -> Option<Rc<dyn Fn(Vec<Value>) -> Promise<Value>>> {
        let id = input.prop(key)?.prop("$fn")?.as_u64()?;
        let this = self.clone();
        Some(Rc::new(move |args| this.call_back(id, args)))
    }

    fn check(self: &Rc<Self>, input: &Value, key: &str) -> Option<Rc<dyn Fn() -> Res>> {
        let function = self.function(input, key)?;
        Some(Rc::new(move || function(Vec::new()).peek().map_or(Ok(()), |result| result.map(drop))))
    }

    fn notice(self: &Rc<Self>, input: &Value, key: &str) -> Option<Rc<dyn Fn()>> {
        let function = self.function(input, key)?;
        Some(Rc::new(move || drop(function(Vec::new()))))
    }

    fn sink(self: &Rc<Self>, input: &Value) -> Option<EventSink> {
        let function = self.function(input, "onEngineEvent")?;
        Some(Rc::new(move |event| {
            let (done, handled) = (Deferred::new(), function(vec![json!(event)]));
            match handled.peek() {
                Some(result) => {
                    done.settle(result.map(drop));
                }
                None => {
                    let done = done.clone();
                    tb_js::spawn(async move {
                        done.settle(handled.await.map(drop));
                    });
                }
            }
            done.promise()
        }))
    }

    fn approvals(self: &Rc<Self>, input: &Value) -> Option<ApprovalHandler> {
        let (this, function) = (self.clone(), self.function(input, "onApprovalRequest")?);
        Some(Rc::new(move |request: ApprovalRequest| {
            let scopes = request.approval_scopes.map(|scopes| obj! { "once" ?: scopes.once, "session" ?: scopes.session });
            let asked = obj! {
                "engine": request.engine.as_str(), "toolName": request.tool_name, "toolInput": request.tool_input,
                "workerName" ?: request.worker_name, "cwd" ?: request.cwd, "sessionId" ?: request.session_id,
                "abortSignal" ?: request.abort_signal.as_ref().map(|signal| this.show_signal(signal)),
                "permissionSuggestions" ?: request.permission_suggestions, "approvalScopes" ?: scopes,
                "supportsAnswerProgress" ?: request.supports_answer_progress.then_some(true),
            };
            answered(function(vec![asked]), |decision| match decision.str_prop("behavior") {
                Some("allow") => ApprovalDecision::Allow {
                    session: decision.str_prop("scope") == Some("session"),
                    updated_input: decision.prop("updatedInput").cloned(),
                    on_answer_progress: None,
                },
                _ => ApprovalDecision::Deny,
            })
        }))
    }

    fn tool_caller(self: &Rc<Self>, input: &Value) -> ToolCaller {
        let (this, function) = (self.clone(), self.function(input, "call").expect("a tool caller"));
        Rc::new(move |call: ToolCall| {
            let args = obj! {
                "name": call.name, "arguments": call.arguments, "callId": call.call_id, "sessionId": call.session_id,
                "abortSignal": this.show_signal(&call.abort_signal), "onActivity" ?: call.on_activity.as_ref().map(|_| json!({ "$fn": 0 })),
            };
            answered(function(vec![args]), |result| ToolCallResult {
                text: result.str_prop("text").unwrap_or_default().to_owned(),
                is_error: result.bool_prop("isError").unwrap_or(false),
            })
        })
    }

    fn tools(self: &Rc<Self>, input: &Value) -> AppPlatformTools {
        let of_session = |key: &str| self.function(input, key);
        let (is_registered, register) = (of_session("isRegistered").expect("isRegistered"), of_session("register").expect("register"));
        let this = self.clone();
        AppPlatformTools {
            background_artifact_signal: self.signal(input.prop("backgroundArtifactSignal")),
            codex_background_artifacts: input
                .prop("codexBackgroundArtifacts")
                .map(|background| (self.signal(background.prop("signal")).expect("a signal"), self.tool_caller(background))),
            definitions: Rc::new(
                input.arr_prop("definitions").into_iter().flatten().map(|row| serde_json::from_value(row.clone()).expect("a definition")).collect(),
            ),
            instructions: owned(input, "instructions").unwrap_or_default(),
            turn_instructions: owned(input, "turnInstructions"),
            execution_instructions: owned(input, "executionInstructions"),
            is_registered: Rc::new(move |session| answered(is_registered(vec![session.into()]), |known| known == &Value::Bool(true))),
            for_session: of_session("forSession").map(|select| -> Rc<dyn Fn(String) -> _> {
                Rc::new(move |session: String| {
                    let (this, chosen) = (this.clone(), select(vec![session.into()]));
                    Box::pin(async move { Ok(Some(chosen.await?).filter(Value::is_object).map(|tools| this.tools(&tools))) })
                        as tb_js::promise::LocalFuture<'static, _>
                })
            }),
            register: Rc::new(move |session| answered(register(vec![session.into()]), |_| ())),
            call: self.tool_caller(input),
        }
    }

    fn is_current_session(self: &Rc<Self>, input: &Value) -> Option<IsCurrentSession> {
        let function = self.function(input, "isCurrentSession")?;
        Some(Rc::new(move || answered(function(Vec::new()), |current| current == &Value::Bool(true))))
    }

    pub fn message(self: &Rc<Self>, input: &Value) -> UserMessageInput {
        let settings = |value: &Value| (owned(value, "model"), owned(value, "effort"));
        let extra_env = input.obj_prop("extraEnv").map(|env| env.iter().filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned()))).collect());
        UserMessageInput {
            input_owner_key: owned(input, "inputOwnerKey"),
            text: owned(input, "text").unwrap_or_default(),
            files: list(input.prop("files")),
            locale: input.str_prop("locale").and_then(Locale::from_name),
            instructions: owned(input, "instructions"),
            turn_instructions: owned(input, "turnInstructions"),
            app_platform_tools: input.prop("appPlatformTools").map(|tools| self.tools(tools)),
            on_progress: self.function(input, "onProgress").map(|show| -> Rc<dyn Fn(&str)> { Rc::new(move |text| drop(show(vec![text.into()]))) }),
            on_approval_request: self.approvals(input),
            on_engine_event: self.sink(input),
            workspace_override: owned(input, "workspaceOverride"),
            extra_workspaces: list(input.prop("extraWorkspaces")),
            extra_env,
            abort_signal: self.signal(input.prop("abortSignal")),
            disable_runtime_timeout: input.bool_prop("disableRuntimeTimeout").unwrap_or(false),
            engine_recovery_continuation: input.bool_prop("engineRecoveryContinuation").unwrap_or(false),
            assert_before_child_spawn: self.check(input, "assertBeforeChildSpawn"),
            assert_before_input_commit: self.check(input, "assertBeforeInputCommit"),
            on_pre_input_startup_failure: self.function(input, "onPreInputStartupFailure").map(|report| -> Rc<dyn Fn(&JsError) -> Res> {
                Rc::new(move |error| report(vec![error_json(error)]).peek().map_or(Ok(()), |result| result.map(drop)))
            }),
            on_engine_input_committed: self.notice(input, "onEngineInputCommitted"),
            engine_override: input.prop("engineOverride").map(|requested| serde_json::from_value(requested.clone()).expect("an override")),
            committed_config: input.prop("committedConfig").map(settings),
            on_turn_config_captured: self.notice(input, "onTurnConfigCaptured"),
            conversation_key: owned(input, "conversationKey"),
            ..UserMessageInput::default()
        }
    }

    pub fn app_server(self: &Rc<Self>, item: &Value) -> CodexAppServerAdapter {
        let options = item.prop("options").cloned().unwrap_or_default();
        let limit = |key: &str| item.prop(key).map(Value::as_u64);
        let probe = self.function(&options, "findThreadWriterLockHolder");
        CodexAppServerAdapter::new(
            item.str_prop("codexExecutable").unwrap_or_default(),
            item.str_prop("cwd").unwrap_or_default(),
            CodexAppServerOptions {
                child_env: Some(self.child_env(item)),
                spawn: Some(self.spawner()),
                instructions_path: owned(item, "instructionsPath"),
                engine_home_path: owned(item, "engineHomePath"),
                config_path: owned(item, "configPath"),
                turn_timeout_ms: limit("turnTimeoutMs").flatten(),
                turn_inactivity_timeout_ms: limit("turnInactivityTimeoutMs"),
                thread_read_timeout_ms: limit("threadReadTimeoutMs").flatten(),
                find_thread_writer_lock_holder: probe.map(|probe| -> crate::app_server::FindWriterLockHolder {
                    let own_home = tb_engine_kit::thread_writer_lock::resolve_codex_home(None, &Env::current());
                    let recorded_home = self.path("home/.codex");
                    Rc::new(move |home, thread, _pid| {
                        let home = if home == own_home { recorded_home.clone() } else { home };
                        answered(probe(vec![json!({ "codexHome": home, "threadId": thread })]), |holder| {
                            Some(ThreadWriterLockHolder {
                                pid: holder.f64_prop("pid")? as u32,
                                command: owned(holder, "command"),
                                is_own_child: holder.bool_prop("isOwnChild").unwrap_or(false),
                                app_label: holder.str_prop("appLabel").map(|label| -> &'static str { label.to_owned().leak() }),
                            })
                        })
                    })
                }),
                native_search_mcp: self.search_planner(&options),
                has_app_tool_registration: None,
                write_guard: Some(self.write_order()),
            },
        )
    }

    pub fn process(self: &Rc<Self>, item: &Value) -> ProcessCodexAdapter {
        let limit = |key: &str| item.prop(key).map(Value::as_u64);
        ProcessCodexAdapter::new(
            item.str_prop("codexExecutable").unwrap_or_default(),
            ProcessCodexOptions {
                child_env: Some(self.child_env(item)),
                spawn: Some(self.spawner()),
                instructions_path: owned(item, "instructionsPath"),
                config_path: owned(item, "configPath"),
                engine_home_path: owned(item, "engineHomePath"),
                workspace_path: owned(item, "cwd"),
                turn_timeout_ms: limit("turnTimeoutMs").flatten(),
                inactivity_timeout_ms: limit("turnInactivityTimeoutMs"),
                native_search_mcp: self.search_planner(item.prop("options").unwrap_or(&Value::Null)),
            },
        )
    }

    fn search_planner(self: &Rc<Self>, options: &Value) -> Option<NativeSearchMcpPlanner> {
        let plan = self.function(options, "nativeSearchMcp")?;
        Some(Rc::new(move || {
            let plan = plan(Vec::new()).peek()?.ok()?;
            Some(NativeSearchMcpPlan {
                name: owned(&plan, "name")?,
                command: owned(&plan, "command")?,
                args: list(plan.prop("args")),
                env_keys: list(plan.prop("envKeys")),
                process_env: env(plan.prop("processEnv")),
            })
        }))
    }

    /// Calls the method the test called; its result as the original gives it.
    pub async fn perform(self: Rc<Self>, adapter: Rc<dyn EngineAdapter>, method: String, args: Vec<Value>) -> Res<Option<Value>> {
        let nothing = Value::Null;
        let first = args.first().and_then(Value::as_str).unwrap_or_default();
        let input = args.get(1).unwrap_or(&nothing);
        let workspace_override = owned(input, "workspaceOverride");
        let goal = |response: ThreadGoalResponse| obj! { "goal": response.goal.map(|goal| json!(goal)), "sessionId" ?: response.session_id };
        let change = || HistoryChange {
            anchor: input.prop("anchor").map(|anchor| serde_json::from_value(anchor.clone()).expect("an anchor")),
            expected_head: input.prop("expectedHead").map(|head| head.as_str().map(str::to_owned)),
            workspace_override: workspace_override.clone(),
            signal: self.signal(input.prop("signal")),
        };
        let result = match method.as_str() {
            "createSession" => json!({ "sessionId": adapter.create_session(args[0].as_i64().unwrap_or_default()).await? }),
            "sendUserMessage" => response(adapter.send_user_message(first, self.message(input)).await?),
            "steerActiveTurn" => {
                let steer = SteerInput {
                    media: Vec::new(),
                    native_input: None,
                    text: owned(input, "text").unwrap_or_default(),
                    throw_on_error: input.bool_prop("throwOnError").unwrap_or(false),
                    on_outcome: None,
                };
                adapter.steer_active_turn(first, steer).await?.into()
            }
            "stopBackgroundWork" => {
                let scope = input.str_prop("scope").map(|scope| match scope {
                    "swarm" => "swarm",
                    "all" => "all",
                    _ => "conversation",
                });
                let stopped = adapter.stop_background_work(first, StopBackground { locale: None, scope }).await?;
                obj! { "stopped": stopped.stopped, "summary" ?: stopped.summary }
            }
            "validateExternalSession" => {
                adapter.validate_external_session(first, None).await?;
                return Ok(None);
            }
            "getContextUsage" => json!(adapter.get_context_usage(first, None, false).await?),
            "getThreadGoal" => goal(adapter.get_thread_goal(first, workspace_override.as_deref()).await?),
            "setThreadGoal" => {
                let objective = owned(input, "objective").unwrap_or_default();
                goal(adapter.set_thread_goal(first, SetGoal { objective, token_budget: budget(input), workspace_override }).await?)
            }
            "updateThreadGoal" => {
                let update = UpdateGoal {
                    is_current_session: self.is_current_session(input),
                    status: input.str_prop("status").and_then(GoalStatus::from_name),
                    objective: owned(input, "objective"),
                    token_budget: budget(input),
                    automatic: input.str_prop("origin") == Some("automatic"),
                    workspace_override,
                };
                goal(adapter.update_thread_goal(first, update).await?)
            }
            "watchThreadGoal" => {
                let watch = WatchGoal {
                    source_message_id: None,
                    is_current_session: self.is_current_session(input),
                    mode: input.str_prop("mode").map(|mode| match mode {
                        "resume" => GoalWatchMode::Resume,
                        "observe" => GoalWatchMode::Observe,
                        _ => GoalWatchMode::Replace,
                    }),
                    objective: owned(input, "objective").unwrap_or_default(),
                    token_budget: budget(input),
                    workspace_override,
                    on_engine_event: self.sink(input),
                    on_approval_request: self.approvals(input),
                    abort_signal: self.signal(input.prop("abortSignal")),
                };
                goal(adapter.watch_thread_goal(first, watch).await?)
            }
            "clearThreadGoal" => {
                let automatic = input.str_prop("origin") == Some("automatic");
                let (cleared, session_id) =
                    adapter.clear_thread_goal(first, ClearGoal { workspace_override, automatic, is_current_session: self.is_current_session(input) }).await?;
                obj! { "cleared": cleared, "sessionId" ?: session_id }
            }
            "getHistoryPreview" => return Ok(adapter.get_history_preview(first, None).map(history_state)),
            "getHistoryState" => {
                let state = HistoryStateInput { workspace_override, signal: self.signal(input.prop("signal")), allow_cached: false };
                history_state(adapter.get_history_state(first, state).await?)
            }
            "forkHistory" => history_result(adapter.fork_history(first, change()).await?),
            "rewindHistory" => history_result(adapter.rewind_history(first, change()).await?),
            "supportsSessionSteering" => adapter.supports_session_steering(first).into(),
            "hasPendingNativeWork" => adapter.has_pending_native_work().into(),
            "getSpeedState" => match adapter.get_speed_state(args[0].as_str(), None).await? {
                None => Value::Null,
                Some(state) => obj! {
                    "model" ?: state.model, "configured" ?: state.configured.map(SpeedTier::as_str), "effective" ?: state.effective.map(SpeedTier::as_str),
                    "effectiveStatus" ?: state.effective_status, "reason" ?: state.reason, "reasonCode" ?: state.reason_code, "live": state.live,
                },
            },
            "sideCapability" => {
                let capability = adapter.side_capability(None, args.first().is_some_and(|input| input.str_prop("tools") == Some("inherited")));
                return Ok(Some(side_capability(capability)));
            }
            "getAccountQuota" => {
                let input = args.first().unwrap_or(&nothing);
                let key = input.prop("accountProofKey").and_then(|key| key.str_prop("$bytes")).map(super::unhex);
                let options = QuotaOptions {
                    refresh: input.bool_prop("refresh").unwrap_or(false),
                    expected_revision: owned(input, "expectedRevision"),
                    signal: self.signal(input.prop("signal")),
                    timeout_ms: input.prop("timeoutMs").and_then(Value::as_u64),
                    account_proof_key: key,
                };
                let result = adapter.get_account_quota(options).await?;
                obj! { "revision": result.revision, "snapshot": result.snapshot, "proof" ?: result.proof }
            }
            "destroy" => {
                adapter.destroy().await?;
                return Ok(None);
            }
            other => panic!("the player does not know {other}"),
        };
        Ok(Some(result))
    }

    pub fn open_side_input(self: &Rc<Self>, input: &Value) -> OpenSideInput {
        OpenSideInput {
            source_session_id: owned(input, "sourceSessionId").unwrap_or_default(),
            inherit_tools: input.str_prop("tools") == Some("inherited"),
            workspace_override: owned(input, "workspaceOverride"),
            locale: None,
            abort_signal: self.signal(input.prop("abortSignal")),
        }
    }

    pub fn side_message(self: &Rc<Self>, input: &Value) -> SideMessage {
        let attachments = input.arr_prop("attachments").into_iter().flatten().map(|attachment| SideAttachment {
            attachment_id: owned(attachment, "attachmentId").unwrap_or_default(),
            path: owned(attachment, "path").unwrap_or_default(),
            name: owned(attachment, "name").unwrap_or_default(),
            mime: owned(attachment, "mime").unwrap_or_default(),
            size: attachment.f64_prop("size").unwrap_or_default() as u64,
            kind: match attachment.str_prop("kind") {
                Some("image") => "image",
                Some("text") => "text",
                _ => "binary",
            },
            text: owned(attachment, "text"),
            partial: attachment.bool_prop("partial").unwrap_or(false),
        });
        SideMessage {
            text: owned(input, "text").unwrap_or_default(),
            attachments: attachments.collect(),
            app_platform_tools: input.prop("appPlatformTools").map(|tools| self.tools(tools)),
            turn_instructions: owned(input, "turnInstructions"),
            on_engine_event: self.sink(input).unwrap_or_else(|| event_sink(|_| ())),
            abort_signal: self.signal(input.prop("abortSignal")).unwrap_or_else(|| tb_js::AbortController::new().signal()),
        }
    }
}

pub fn response(response: AdapterResponse) -> Value {
    obj! {
        "text": response.text, "finalTextScope" ?: response.segment.then_some("segment"), "sessionId" ?: response.session_id,
        "usage" ?: response.usage.map(|usage| json!(usage)), "nativeGoal" ?: response.native_goal,
    }
}

fn history_state(state: HistoryState) -> Value {
    obj! {
        "head": state.head, "fork" ?: state.fork.map(|(whole, anchored)| json!({ "whole": whole, "anchored": anchored })), "rewind" ?: state.rewind,
        "blocked" ?: state.blocked.map(HistoryBlocked::as_str),
    }
}

fn history_result(result: HistoryResult) -> Value {
    match result {
        HistoryResult::Applied { session_id, head, boundary, excluded_input_ids } => {
            obj! { "outcome": "applied", "sessionId": session_id, "head": head, "boundary": boundary.as_str(), "excludedInputIds" ?: excluded_input_ids }
        }
        HistoryResult::Rejected { reason, detail } => obj! { "outcome": "rejected", "reason": reason.as_str(), "detail" ?: detail },
        HistoryResult::Unknown { detail, candidate_session_id } => {
            obj! { "outcome": "unknown", "detail" ?: detail, "candidateSessionId" ?: candidate_session_id }
        }
    }
}

fn side_capability(capability: SideCapability) -> Value {
    obj! {
        "context": if capability.native_context { "native" } else { "none" },
        "concurrent": capability.concurrent,
        "readOnly": match capability.read_only { SideReadOnly::Enforced => "enforced", SideReadOnly::NoTools => "no-tools", SideReadOnly::Advisory => "advisory" },
        "toolAccess" ?: capability.inherits_tools.then_some("inherited"),
        "delivery" ?: capability.delivery.then_some(true),
        "residue": match capability.residue { SideResidue::None => "none", SideResidue::DeletedOnClose => "deleted-on-close", SideResidue::Residual => "residual" },
        "seesInProgressTurn": capability.sees_in_progress_turn,
        "attachments" ?: capability.attachments.map(|kinds| json!({ "images": kinds.images, "files": if kinds.any_file { "any" } else { "images" }, "paths": kinds.paths })),
    }
}
