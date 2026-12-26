//! What must be in place before a turn: model and effort, the approval gate
//! and the App's own tools.
use tb_config::instance_config::{
    ReadOptions, engine_effort_validation_error, read_validated_config_file, resolve_engine_override, unsupported_engine_effort_error,
};
use tb_engine_api::{
    AppPlatformTools, ApprovalDecision, ApprovalRequest, ApprovalScopes, Effort, Engine, EngineOverride, EngineStreamEvent, SpeedTier, ToolCall, ToolUse,
};
use tb_js::json::ValueExt;
use tb_js::{AbortController, AbortSignal, JsError, Res, Value, json, obj};
use tb_protocol::approval_mode::{ApprovalMode, DEFAULT_APPROVAL_MODE, resolve_approval_mode_for_engine};

use super::types::Worker;
use super::wire::{filled, omp_fast_mode_supported, omp_model_service_tiers, omp_thinking_selector};
use super::*;
use crate::omp_bridge_extension::OmpBridgeToolOrigin;
use crate::omp_bridge_host::{OmpBridgeApproveRequest, OmpBridgeDecision};
use tb_config::pi_models::decode_pi_model;

const SESSION_GRANT_LIMIT: usize = 128;
const AUTO_ALLOWED_TOOLS: [&str; 6] = ["read", "grep", "find", "ls", "glob", "ask"];
const BRIDGE_CONNECT_MS: u64 = 2_000;

pub struct RuntimeConfig {
    pub gate: bool,
    pub model: Option<String>,
    pub effort: Option<Effort>,
}

fn denied(reason: &str) -> OmpBridgeDecision {
    OmpBridgeDecision { allow: false, reason: Some(reason.to_owned()) }
}

const ALLOWED: OmpBridgeDecision = OmpBridgeDecision { allow: true, reason: None };

/// `turn.humanWaits` for as long as somebody is asked.
pub struct HumanWait<'a> {
    adapter: &'a OmpRpcAdapter,
    worker: &'a Worker,
    turn: Option<Rc<ActiveOmpTurn>>,
}

impl<'a> HumanWait<'a> {
    pub fn begin(adapter: &'a OmpRpcAdapter, worker: &'a Worker, turn: Option<Rc<ActiveOmpTurn>>) -> Self {
        if let Some(turn) = &turn {
            turn.human_waits.set(turn.human_waits.get() + 1);
        }
        Self { adapter, worker, turn }
    }
}

impl Drop for HumanWait<'_> {
    fn drop(&mut self) {
        if let Some(turn) = &self.turn {
            turn.human_waits.set(turn.human_waits.get().saturating_sub(1));
            self.adapter.note_activity(self.worker, turn);
        }
    }
}

impl OmpRpcAdapter {
    pub(super) async fn load_runtime_config(&self, engine_override: Option<&EngineOverride>) -> Res<RuntimeConfig> {
        let mut configured = (None, None);
        let mut approval_mode = DEFAULT_APPROVAL_MODE;
        if let Some(path) = self.0.options.config_path.as_deref().filter(|path| !path.is_empty()) {
            let config = read_validated_config_file(path, ReadOptions::execution()).await?;
            let text = |key: &str| config.get(key).and_then(Value::as_str).map(trim).filter(|text| !text.is_empty());
            approval_mode = resolve_approval_mode_for_engine("omp", config.get("approvalMode"), false);
            configured = (text("model").map(str::to_owned), text("effort").map(str::to_owned));
        }
        let (model, effort) = resolve_engine_override(Engine::Omp, configured, engine_override)?;
        let effort = effort.as_deref().and_then(Effort::from_name);
        Ok(RuntimeConfig { gate: approval_mode != ApprovalMode::Bypass, model: model.filter(|model| !model.is_empty()), effort })
    }

    pub(super) async fn apply_gate(&self, worker: &Worker, gate: bool, host_tool_names: Vec<String>) -> Res {
        if gate
            && !worker.has_open_bridge()
            && let Some(endpoint) = &worker.endpoint
        {
            let retiring = self.0.retiring.signal();
            tokio::select! {
                biased;
                _ = endpoint.connection() => {}
                _ = retiring.cancelled() => {}
                () = tb_js::time::sleep(BRIDGE_CONNECT_MS) => {}
            }
        }
        self.assert_open(worker)?;
        let bridge = worker.bridge().filter(|bridge| bridge.is_open());
        if gate && bridge.is_none() {
            return Err(JsError::new(
                "omp tool approval is unavailable for this session (the TaroBird approval bridge did not connect), so the turn was not started. Start a new conversation or restart the Bot to connect it again. Native access (bypass) also starts the turn, but then omp runs tools without asking.",
            ));
        }
        // A late bridge starts gated. Only an acknowledged policy belongs in the cache.
        let Some(bridge) = bridge else { return Ok(()) };
        if worker.gate.get() == Some(gate) && worker.bridge_host_tools.borrow().as_ref() == Some(&host_tool_names) {
            return Ok(());
        }
        worker.gate.set(None);
        bridge.set_policy(gate, Some(host_tool_names.clone())).await?;
        self.assert_open(worker)?;
        worker.gate.set(Some(gate));
        *worker.bridge_host_tools.borrow_mut() = Some(host_tool_names);
        Ok(())
    }

    pub(super) async fn request_tool_approval(&self, worker: &Worker, request: OmpBridgeApproveRequest, signal: AbortSignal) -> OmpBridgeDecision {
        let OmpBridgeApproveRequest { tool_name: name, tool_call_id, origin, input, .. } = request;
        // A name alone proves nothing: an extension may register its own `read` or `grep`.
        // Only verified built-in tools pass auto-approval unasked (matching Pi adapter).
        if origin == OmpBridgeToolOrigin::Builtin && AUTO_ALLOWED_TOOLS.contains(&name.as_str()) {
            return ALLOWED;
        }
        if worker.active_app_tools.borrow().as_ref().is_some_and(|tools| tools.definitions.iter().any(|tool| tool.name == name)) {
            return ALLOWED;
        }
        // A session grant covers the tool origin it was granted for, not a look-alike from another source.
        let grant_key = format!("{}:{name}", if origin == OmpBridgeToolOrigin::Builtin { "builtin" } else { "other" });
        if self.0.grants.borrow().get(&worker.session_key).is_some_and(|grants| grants.contains(&grant_key)) {
            return ALLOWED;
        }

        let turn = worker.unsettled_turn();
        let watcher = worker.unsettled_watcher();
        let ask = turn
            .as_ref()
            .and_then(|turn| turn.input.on_approval_request.clone())
            .or_else(|| watcher.as_ref().and_then(|watcher| watcher.on_approval_request.clone()));
        let Some(ask) = ask.filter(|_| !turn.as_ref().is_some_and(|turn| turn.aborting.get())) else {
            return denied("No one is available to approve this tool call.");
        };
        let goal_signal = if turn.as_ref().is_some_and(|turn| turn.input.on_approval_request.is_some()) { None } else { worker.goal_abort_signal() };
        let signals = [Some(signal), turn.as_ref().map(|turn| turn.abort_scope.signal()), goal_signal];
        let abort_signal = AbortSignal::any(signals.into_iter().flatten());
        let decided = {
            let _wait = HumanWait::begin(self, worker, turn);
            async {
                if let Some(emit) = self.current_event_emitter(worker) {
                    emit(EngineStreamEvent::PermissionRequest(ToolUse {
                        tool_name: name.clone(),
                        tool_input: Some(input.clone()),
                        tool_use_id: Some(tool_call_id),
                        session_id: Some(worker.session_key.clone()),
                    }))
                    .await?;
                }
                ask(ApprovalRequest {
                    engine: Engine::Omp,
                    tool_name: name.clone(),
                    tool_input: input,
                    worker_name: None,
                    cwd: Some(worker.cwd.clone()),
                    session_id: Some(worker.session_key.clone()),
                    abort_signal: Some(abort_signal.clone()),
                    permission_suggestions: None,
                    approval_scopes: Some(ApprovalScopes { once: Some("once"), session: Some("session") }),
                    supports_answer_progress: false,
                })
                .await
            }
            .await
        };
        if abort_signal.is_aborted() {
            return denied("Cancelled");
        }
        let Ok(ApprovalDecision::Allow { session, .. }) = decided else { return denied("Denied by the owner") };
        if session {
            let mut grants = self.0.grants.borrow_mut();
            let granted = grants.entry(worker.session_key.clone()).or_default();
            granted.insert(grant_key);
            while granted.len() > SESSION_GRANT_LIMIT {
                granted.shift_remove_index(0);
            }
        }
        ALLOWED
    }

    pub(super) async fn sync_config_to_worker(&self, worker: &Worker, runtime: &RuntimeConfig) -> Res {
        let RuntimeConfig { model, effort, .. } = runtime;
        let effort = *effort;
        if let Some(effort) = effort
            && engine_effort_validation_error(Engine::Omp, Some(effort), model.as_deref()).is_some()
        {
            return Err(unsupported_engine_effort_error(Engine::Omp, effort.as_str(), model.as_deref()));
        }
        let client = &worker.client;
        let level = effort.map(Effort::as_str);
        let is_current = |provider: &str, id: &str| {
            let state = worker.state();
            let model = state.prop("model");
            model.and_then(|model| model.str_prop("provider")) == Some(provider) && model.and_then(|model| model.str_prop("id")) == Some(id)
        };

        if effort.is_some() || worker.applied_effort_override.get() {
            worker.set_state(client.get_state(None).await?);
        }
        let mut set_effort_with_model = false;
        if let Some(model) = model {
            let Some((provider, id)) = decode_pi_model(model) else {
                return Err(JsError::new(format!("Invalid model selection: {model} is not available in omp.")));
            };
            if !is_current(&provider, &id) {
                client.set_model(&provider, &id, level).await?;
                worker.applied_model_override.set(true);
                set_effort_with_model = effort.is_some();
                if set_effort_with_model {
                    worker.applied_effort_override.set(true);
                }
                worker.set_state(client.get_state(None).await?);
            }
            worker.applied_model_override.set(true);
        } else if worker.applied_model_override.get() {
            let initial = worker.initial_model.borrow().clone();
            if let Some((provider, id)) = initial.filter(|(provider, id)| !is_current(provider, id)) {
                client.set_model(&provider, &id, None).await?;
                worker.set_state(client.get_state(None).await?);
            }
            worker.applied_model_override.set(false);
        }

        let target = match level {
            Some(level) => Some(level.to_owned()),
            None if worker.applied_effort_override.get() => worker.initial_thinking_level.borrow().clone(),
            None => None,
        };
        if let Some(target) = target.filter(|target| !target.is_empty() && !set_effort_with_model && omp_thinking_selector(&worker.state()) != target) {
            client.set_thinking_level(&target).await?;
            if effort.is_some() {
                worker.applied_effort_override.set(true);
            }
            // An acknowledgement alone cannot distinguish the requested effort from native normalization.
            worker.set_state(client.get_state(None).await?);
        }
        worker.applied_effort_override.set(effort.is_some());
        self.reconcile_launch_speed(worker).await
    }

    async fn reconcile_launch_speed(&self, worker: &Worker) -> Res {
        if !worker.launch_speed_pending.replace(false) {
            return Ok(());
        }
        // The launch flag addresses OpenAI tiers. Reconcile a saved override only
        // after open_session and model selection establish the conversation's model.
        let (state, client, tier) = (worker.state(), &worker.client, worker.active_speed_tier.get());
        let has_priority = || omp_model_service_tiers(&state).is_some_and(|tiers| tiers.iter().any(|tier| tier == "priority"));
        let fast_supported = omp_fast_mode_supported(&state).unwrap_or_else(has_priority);
        let (fast, slow) = (state.bool_prop("fastModeEnabled"), state.bool_prop("slowModeEnabled"));
        if tier == Some(SpeedTier::Priority) && fast == Some(false) && fast_supported {
            let _ = client.set_fast_mode(true, None).await;
        } else if tier == Some(SpeedTier::Flex) && slow == Some(false) && state.bool_prop("slowModeSupported") == Some(true) {
            let _ = client.set_slow_mode(true, None).await;
        } else if tier == Some(SpeedTier::Default) && (fast == Some(true) || slow == Some(true)) {
            if fast == Some(true) {
                let _ = client.set_fast_mode(false, None).await;
            }
            if slow == Some(true) {
                let _ = client.set_slow_mode(false, None).await;
            }
        } else {
            return Ok(());
        }
        worker.set_state(client.get_state(None).await?);
        Ok(())
    }

    /// The names of the App's tools when the session has them.
    pub(super) async fn sync_host_tools(&self, worker: &Worker, session_id: &str, tools: Option<&AppPlatformTools>) -> Res<Option<Vec<String>>> {
        let Some(tools) = tools.filter(|tools| !tools.definitions.is_empty()) else {
            worker.active_app_tools.take();
            let registered = worker.registered_host_tools_key.borrow().is_some();
            if registered {
                let _ = worker.client.set_host_tools(Vec::new()).await;
                worker.registered_host_tools_key.take();
            }
            return Ok(None);
        };
        let resolved = match &tools.for_session {
            Some(for_session) => for_session(session_id.to_owned()).await?,
            None => None,
        };
        let resolved = resolved.unwrap_or_else(|| tools.clone());
        let definitions = &resolved.definitions;
        let key = json::stringify(&definitions.iter().map(|tool| (&tool.name, &tool.description, &tool.input_schema)).collect::<Vec<_>>());
        let tool_names = definitions.iter().map(|tool| tool.name.clone()).collect();
        *worker.active_app_tools.borrow_mut() = Some(resolved.clone());
        let is_registered = worker.registered_host_tools_key.borrow().as_ref() == Some(&key);
        if !is_registered {
            let offered = definitions.iter().map(|tool| {
                obj! {
                    "name": tool.name,
                    "label": tool.name,
                    "description": tool.description,
                    "parameters": tool.input_schema,
                    "loadMode": "essential",
                }
            });
            if worker.client.set_host_tools(offered.collect()).await.is_err() {
                worker.active_app_tools.take();
                return Ok(None);
            }
            *worker.registered_host_tools_key.borrow_mut() = Some(key);
        }
        if !(resolved.is_registered)(session_id.to_owned()).await.unwrap_or(false) {
            let _ = (resolved.register)(session_id.to_owned()).await;
        }
        Ok(Some(tool_names))
    }

    /// `frame` is an `OmpHostToolCallFrame`.
    pub(super) async fn handle_host_tool_call(self, worker: Worker, frame: Value) {
        self.note_turn_activity(&worker);
        let id = frame.str_prop("id").unwrap_or_default().to_owned();
        let name = frame.str_prop("toolName").unwrap_or_default();
        let answer = |text: &str, is_error: bool| {
            worker.client.send_host_tool_result(&obj! {
                "type": "host_tool_result",
                "id": id,
                "isError" ?: is_error.then_some(true),
                "result": json!({ "content": [{ "type": "text", "text": text }] }),
            });
        };
        let tools = worker.active_app_tools.borrow().clone();
        let tools = tools.or_else(|| worker.active_turn().and_then(|turn| turn.input.app_platform_tools.clone()));
        let Some(tools) = tools else {
            return answer(&format!("Host tool \"{name}\" is not available in this turn."), true);
        };
        let controller = Rc::new(AbortController::new());
        let abort_signal = controller.signal();
        worker.host_tool_calls.borrow_mut().insert(id.clone(), controller);
        let (adapter, active) = (self.clone(), worker.clone());
        let outcome = (tools.call)(ToolCall {
            name: name.to_owned(),
            arguments: frame.prop("arguments").filter(|arguments| !arguments.is_null()).cloned().unwrap_or_else(|| obj! {}),
            call_id: filled(&frame, "toolCallId").unwrap_or(&id).to_owned(),
            session_id: worker.session_key.clone(),
            abort_signal,
            on_activity: Some(Rc::new(move || adapter.note_turn_activity(&active))),
        })
        .await;
        match outcome {
            Ok(outcome) => answer(&outcome.text, outcome.is_error),
            Err(error) => answer(error.message(), true),
        }
        worker.host_tool_calls.borrow_mut().shift_remove(&id);
    }

    /// `frame` is an `OmpHostToolCancelFrame`.
    pub(super) fn handle_host_tool_cancel(&self, worker: &Worker, frame: &Value) {
        let target = frame.str_prop("targetId").unwrap_or_default();
        let cancelled = worker.host_tool_calls.borrow_mut().shift_remove(target);
        if let Some(call) = cancelled {
            call.abort();
        }
    }
}
