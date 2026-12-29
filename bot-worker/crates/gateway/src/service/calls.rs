//! `channel.onCall`: what the Hub asks this Bot besides messages.
use std::rc::Rc;

use tb_config::chrome_settings::chrome_settings;
use tb_config::effort_settings::{EffortRequest, effort_settings};
use tb_config::instance_config::load_instance_config;
use tb_config::model_settings::{ModelRequest, model_settings};
use tb_config::permissions_settings::permission_settings;
use tb_config::persona_settings::persona_settings;
use tb_config::speed_settings::{SpeedRequest, SpeedSessionBridge, speed_settings};
use tb_config::workspace_settings::workspace_settings;
use tb_config::{ActiveTurns, DeepSeekRead};
use tb_core::card_actions::{render_core_conversation_stop, stop_core_conversation, stop_core_run_for_message};
use tb_core::shared::session_commands::release_conversation_sessions;
use tb_core_api::{BridgeSetSpeed, ConversationScope, CoreChannel, SendInput, SendOptions};
use tb_engine_api::SettingsCancellation;
use tb_engine_codex::codex_picker_catalog::CatalogRequest;
use tb_engine_deepseek::deepseek_source_settings::deepseek_source_settings;
use tb_engine_kit::env::Env;
use tb_js::json::ValueExt;
use tb_js::{Res, Value, bail, json, obj, path, re, schema, z};
use tb_locale::core_locale::resolve_core_locale;
use tb_media::message_normalizer::{build_core_conversation_key, stable_core_numeric_id};
use tb_protocol::index::id_schema;
use tb_protocol::isolated_answer::{ISOLATED_ANSWER_CANCEL_METHOD, ISOLATED_ANSWER_METHOD};
use tb_protocol::model::{model_patch_schema, model_value_schema};
use tb_protocol::speed::speed_patch_schema;
use tb_runtime::diagnostics::read_bot_diagnostics;
use tb_runtime::timeline_events::append_timeline_event_best_effort;
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType};

use super::Service;
use crate::commands::gateway_commands;
use crate::teamwork_stop::gateway_teamwork_input_status;
use crate::transport::GatewayCallMeta;

schema! {
    fn no_input() = z::strict([]);
    fn catalog_input() = z::strict([
        ("owner", id_schema()),
        ("view", z::string().regex(r"^[a-f0-9]{64}$", "").optional()),
        ("refresh", z::boolean().optional()),
        ("verifyForWrite", z::boolean().optional()),
        ("patch", model_patch_schema().optional()),
    ]);
    fn model_read_input() = z::strict([("refresh", z::boolean().optional()), ("openCodeModel", model_value_schema().optional())]);
    fn speed_read_input() = z::strict([("conversationId", id_schema().optional())]);
    fn bus_stop_input() =
        z::strict([("runId", id_schema()), ("messageId", id_schema()), ("onlyIfProcessing", z::boolean().optional())]);
    fn goal_stop_input() = z::strict([("conversationId", id_schema()), ("runId", id_schema())]);
    fn stop_input() =
        z::strict([("conversationId", id_schema()), ("userId", id_schema().optional()), ("messageId", id_schema().optional())]);
    fn release_input() = z::strict([("conversationIds", z::array(id_schema()))]);
    fn commands_input() = z::object([("query", z::string())]);
}

/// A change that stops at the Hub's deadline unless its write has begun.
fn cancellation(meta: &GatewayCallMeta) -> SettingsCancellation {
    let on_commit_start = meta.on_commit_start.clone().map(|start| {
        Rc::new(move || {
            let release = start();
            Box::new(move || drop(release)) as Box<dyn FnOnce()>
        }) as Rc<dyn Fn() -> Box<dyn FnOnce()>>
    });
    SettingsCancellation { signal: meta.signal.clone(), deadline_at: meta.deadline_at, on_commit_start }
}

fn failed(error: &str) -> Value {
    json!({ "ok": false, "error": error })
}

/// The patch of `*.set`; `*.get` takes no input.
fn patch_of(method: &str, raw: Value) -> Res<Option<Value>> {
    if method.ends_with(".set") {
        return Ok(Some(raw));
    }
    no_input().parse(&raw)?;
    Ok(None)
}

impl Service {
    fn active_turns(self: &Rc<Self>) -> ActiveTurns {
        let service = self.clone();
        Rc::new(move || service.active_work_count())
    }

    pub(super) async fn call(self: Rc<Self>, method: String, raw: Value, meta: GatewayCallMeta) -> Res<Value> {
        let options = &self.options;
        let (state_dir, engine) = (options.state_dir.as_str(), options.engine);
        let active = self.active_turns();
        let parts = self.parts();
        if method.starts_with("history.") {
            return parts.history.call(&method, raw).await;
        }
        match method.as_str() {
            "conversation.summarizeTitle" => parts.title_summary.call(raw, Some(meta)).await,
            ISOLATED_ANSWER_METHOD => parts.isolated_answers.answer(raw, Some(&meta)).await,
            ISOLATED_ANSWER_CANCEL_METHOD => parts.isolated_answers.cancel(&raw),
            "quota.get" | "quota.accountProof" => match &parts.quotas {
                Some(quotas) if method == "quota.get" => quotas.call(raw).await,
                Some(quotas) => quotas.account_proof(&raw),
                None => bail!("quota_engine_unavailable"),
            },
            "teamwork.stopInput" => parts.stop_teamwork.call(raw).await,
            "teamwork.inputStatus" => Ok(gateway_teamwork_input_status(&parts.bridge, &self.channel, &self.runtime, &raw).await?.into()),
            "tasks.list" | "tasks.detail" | "tasks.stop" | "tasks.recover" => parts.engine_tasks.call(&method, raw).await,
            "context.usage" => parts.context_usage.call(raw).await,
            "pi.session.get" | "pi.session.set" => parts.pi_session.call(&method, raw).await,
            "side.status" | "side.open" | "side.read" | "side.ask" | "side.stop" | "side.close" => parts.side_sessions.call(&method, raw).await,
            "deepseekSource.get" | "deepseekSource.set" => deepseek_source_settings(state_dir, &Env::current(), patch_of(&method, raw)?.as_ref()).await,
            "workspace.get" | "workspace.set" => workspace_settings(state_dir, active, patch_of(&method, raw)?).await,
            "persona.get" | "persona.set" => persona_settings(state_dir, active, patch_of(&method, raw)?).await,
            "permissions.get" | "permissions.set" => permission_settings(state_dir, engine, active, patch_of(&method, raw)?).await,
            "chrome.get" | "chrome.set" => chrome_settings(state_dir, engine, active, patch_of(&method, raw)?).await,
            "schedules.list" | "schedules.mutate" => parts.schedules.call(&method, raw).await,
            "model.deepseek.prepare" if self.deepseek_catalog.is_some() => match &self.deepseek_catalog {
                Some(catalog) => Ok(catalog.prepare(&raw).await?.into()),
                None => unreachable!("checked above"),
            },
            "model.get" | "model.set" | "effort.get" | "effort.set" => self.model_or_effort(&method, raw, &meta, active).await,
            "model.codexCatalog.get" | "model.codexCatalog.set" => self.codex_catalog_settings(&method, raw, &meta, active).await,
            "speed.get" | "speed.set" => self.speed(&method, raw, &meta, active).await,
            "steer"
            | "steer.status"
            | "input.control"
            | "botMessage.goalContext"
            | "botMessage.steer"
            | "botMessage.steer.status"
            | "botMessage.steer.reconcile" => parts.steering.call(&method, raw).await,
            "agentBus.stop" => {
                let input = bus_stop_input().parse(&raw)?;
                let (run_id, message_id) = (input.str_prop("runId").unwrap_or_default(), input.str_prop("messageId").unwrap_or_default());
                let only_if_processing = input.bool_prop("onlyIfProcessing") == Some(true);
                let live =
                    (!only_if_processing || self.channel.is_processing_agent_bus(run_id, message_id)) && self.agent_bus_runs.stop(run_id, only_if_processing);
                Ok(json!({ "ok": true, "live": live }))
            }
            "route.alert" => bail!("route_alert_target_not_configured"),
            "goal.stop" => {
                let input = goal_stop_input().parse(&raw)?;
                let key = build_core_conversation_key(input.str_prop("conversationId").unwrap_or_default(), None);
                let stopped = tb_core::card_actions::stop_core_goal(&self.runtime, &key, input.str_prop("runId").unwrap_or_default());
                Ok(json!({ "stopped": stopped }))
            }
            "stop" => self.stop(&raw).await,
            "sessions.release" => {
                let input = release_input().parse(&raw)?;
                let ids = input.arr_prop("conversationIds").into_iter().flatten().filter_map(Value::as_str);
                let keys: Vec<_> = ids.map(|id| build_core_conversation_key(id, None)).collect();
                release_conversation_sessions(&self.sessions(), &keys, |id| parts.bridge.release_session(id)).await?;
                Ok(Value::Null)
            }
            "commands" => self.commands(&raw).await,
            // Local authenticated Hub only; client HTTP never accepts state paths.
            "diagnostics" => read_bot_diagnostics(state_dir, &raw).await,
            "dashboard" | "capabilities" => {
                no_input().parse(&raw)?;
                parts.operations.call(&method).await
            }
            "files.root" => Ok(json!({ "stateDir": path::resolve(&[state_dir]) })),
            "sessions" | "status" | "service.status" | "restart" => parts.operations.call(&method).await,
            _ => bail!("unknown_gateway_call"),
        }
    }

    async fn model_or_effort(&self, method: &str, mut raw: Value, meta: &GatewayCallMeta, active: ActiveTurns) -> Res<Value> {
        let (is_model, is_write) = (method.starts_with("model."), method.ends_with(".set"));
        let sources = &self.options.model_sources;
        // Without a prepared list, legacy Hub requests stay within their short
        // RPC deadline. Direct commands and the prepare RPC use interactive
        // discovery.
        let mut prepared = DeepSeekRead::Short;
        if let Some(catalog) = &self.deepseek_catalog
            && let Some(read) = raw.as_object_mut().and_then(|fields| fields.shift_remove("deepseekRead"))
        {
            let id = z::uuid().parse(&read)?;
            let Some(read) = catalog.get(id.as_str().unwrap_or_default()) else {
                return Ok(failed(if is_model { "model_conflict" } else { "effort_conflict" }));
            };
            prepared = DeepSeekRead::Prepared(read);
        }
        if !is_model {
            if is_write {
                self.channel.wait_for_pending_turn_startups(Some(meta)).await?;
            }
            let cancel = is_write.then(|| cancellation(meta));
            let patch = patch_of(method, raw)?;
            let request = EffortRequest {
                state_dir: self.options.state_dir.clone(),
                engine: self.options.engine,
                active_turns: active,
                patch,
                cancel,
                deepseek: prepared,
                env: None,
            };
            return effort_settings(sources, request).await;
        }
        if is_write {
            self.channel.wait_for_pending_turn_startups(Some(meta)).await?;
            let request = ModelRequest { patch: Some(raw), cancel: Some(cancellation(meta)), deepseek: prepared, ..self.model_request(active) };
            return model_settings(sources, request).await;
        }
        let read = model_read_input().parse(&raw)?;
        let request = ModelRequest {
            refresh: read.bool_prop("refresh") == Some(true),
            selected_opencode_model: read.str_prop("openCodeModel").map(str::to_owned),
            deepseek: prepared,
            ..self.model_request(active)
        };
        model_settings(sources, request).await
    }

    /// A request that only reads the settings.
    fn model_request(&self, active_turns: ActiveTurns) -> ModelRequest {
        ModelRequest {
            state_dir: self.options.state_dir.clone(),
            engine: self.options.engine,
            active_turns,
            patch: None,
            cancel: None,
            refresh: false,
            verified: None,
            deepseek: DeepSeekRead::Interactive,
            selected_opencode_model: None,
            env: None,
        }
    }

    /// Bot settings can also reach the running engine without selecting a conversation.
    fn speed_session(&self, conversation_key: Option<String>) -> SpeedSessionBridge {
        let scope = conversation_key.as_ref().map(|key| ConversationScope::new(stable_core_numeric_id(key), key.clone()));
        let (reader, writer) = (self.parts().bridge.clone(), self.parts().bridge.clone());
        let apply: tb_config::speed_settings::ApplySpeed = Rc::new(move |tier, cancel, expected_model| {
            let bridge = writer.clone();
            let input = BridgeSetSpeed { scope: scope.clone(), tier, cancel, expected_model };
            Box::pin(async move { bridge.set_speed_state(input).await })
        });
        SpeedSessionBridge {
            get_speed_state: conversation_key.map(|key| -> tb_config::speed_settings::GetSpeed {
                let chat_id = stable_core_numeric_id(&key);
                Rc::new(move || {
                    let (bridge, key) = (reader.clone(), key.clone());
                    Box::pin(async move { bridge.get_speed_state(chat_id, &key).await })
                })
            }),
            set_speed_state: Some(apply.clone()),
            apply_saved_speed: Some(apply),
        }
    }

    async fn codex_catalog_settings(&self, method: &str, raw: Value, meta: &GatewayCallMeta, active: ActiveTurns) -> Res<Value> {
        let Some(codex_catalog) = &self.codex_catalog else { return Ok(failed("model_engine_changed")) };
        let input = catalog_input().parse(&raw)?;
        let (write, refresh) = (method.ends_with(".set"), input.bool_prop("refresh") == Some(true));
        let patch = input.prop("patch").cloned();
        if write && patch.is_none() {
            return Ok(failed("model_conflict"));
        }
        if write {
            self.channel.wait_for_pending_turn_startups(Some(meta)).await?;
        }
        let request = CatalogRequest {
            write: write || input.bool_prop("verifyForWrite") == Some(true),
            view: input.str_prop("view").map(str::to_owned),
            refresh: !write && refresh,
        };
        let Some(catalog) = codex_catalog.get(input.str_prop("owner").unwrap_or_default(), request).await else {
            return Ok(if write {
                failed("model_conflict")
            } else if refresh {
                failed("model_catalog_unavailable")
            } else {
                json!({ "ok": true, "settings": null })
            });
        };
        let request = ModelRequest {
            patch: patch.filter(|_| write),
            verified: Some(catalog),
            cancel: write.then(|| cancellation(meta)),
            engine: tb_engine_api::Engine::Codex,
            ..self.model_request(active)
        };
        model_settings(&self.options.model_sources, request).await
    }

    async fn speed(&self, method: &str, raw: Value, meta: &GatewayCallMeta, active: ActiveTurns) -> Res<Value> {
        let write = method == "speed.set";
        let input = if write { speed_patch_schema().parse(&raw)? } else { speed_read_input().parse(&raw)? };
        if write {
            self.channel.wait_for_pending_turn_startups(Some(meta)).await?;
        }
        let session = input.str_prop("conversationId").map(|id| build_core_conversation_key(id, None));
        let request = SpeedRequest {
            state_dir: self.options.state_dir.clone(),
            engine: self.options.engine,
            active_turns: active,
            conversation_scoped: session.is_some(),
            session_bridge: self.speed_session(session),
            cancel: write.then(|| cancellation(meta)),
            patch: write.then_some(input),
            env: None,
        };
        speed_settings(&self.options.model_sources, request).await
    }

    async fn stop(&self, raw: &Value) -> Res<Value> {
        let input = stop_input().parse(raw)?;
        let conversation_id = input.str_prop("conversationId").unwrap_or_default();
        let message_id = input.str_prop("messageId");
        let state_dir = self.options.state_dir.as_str();
        let conversation_key = build_core_conversation_key(conversation_id, None);
        let task_stopped = self.channel.stop_group_task_turns(conversation_id, message_id);
        // An exact stop never interrupts another input in this room.
        if let Some(message_id) = message_id {
            let stopped = task_stopped || stop_core_run_for_message(&self.runtime, &conversation_key, message_id);
            return Ok(json!({ "stopped": stopped }));
        }
        let locale = resolve_core_locale(state_dir).await;
        let result = stop_core_conversation(&self.runtime, &conversation_key, Some(state_dir), Some(&self.parts().bridge), Some(locale)).await;
        let stopped = task_stopped || result.active.is_some() || result.dropped_burst.is_some() || result.cancelled_questions > 0 || result.background_stopped;
        let burst = result.dropped_burst.as_ref().map_or(0, |burst| burst.members.borrow().len());
        let metadata = obj! {
            "source": "gateway.stop", "cancelledPendingBurst": burst, "cancelledQuestions": result.cancelled_questions,
            "backgroundStopped": result.background_stopped,
        };
        let event = TimelineEvent {
            channel: Some(TimelineChannel::Gateway),
            chat_id: Some(stable_core_numeric_id(&conversation_key)),
            conversation_key: Some(conversation_key),
            user_id: input.str_prop("userId").map(|id| stable_core_numeric_id(&format!("user:gwuser_{id}"))),
            outcome: Some(if stopped { "success" } else { "noop" }.to_owned()),
            detail: Some("/stop".to_owned()),
            metadata: metadata.as_object().cloned(),
            ..TimelineEvent::new(TimelineEventType::CommandHandled)
        };
        append_timeline_event_best_effort(state_dir, event, "timeline event").await;
        if let Some(text) = render_core_conversation_stop(&result, locale, task_stopped).filter(|text| !text.is_empty()) {
            let send = self.channel.send(conversation_id, SendInput::Text(text), SendOptions::default());
            self.channel.in_conversation(conversation_id, send).await?;
        }
        Ok(json!({ "stopped": stopped }))
    }

    async fn commands(&self, raw: &Value) -> Res<Value> {
        let input = commands_input().parse(raw)?;
        let config = load_instance_config(&self.options.state_dir).await;
        let bridge = &self.parts().bridge;
        let engine = config.engine.as_str();
        let mut advertised = if matches!(engine, "antigravity" | "omp" | "opencode") { bridge.advertised_commands() } else { Vec::new() };
        if engine == "antigravity"
            && config.antigravity_acp
            && !config.antigravity_legacy_normal
            && !bridge.has_received_advertised_commands()
            && advertised.is_empty()
            && self.swarm.known().await
        {
            advertised.push(("swarm".to_owned(), "Start a multi-agent swarm (Preview & Quota Heavy)".to_owned()));
        }
        let query = input.str_prop("query").unwrap_or_default();
        let hidden = |command: &str| config.antigravity_legacy_normal && re!(r"^(?:compact|swarm)$", "i").test(command);
        let offered = gateway_commands(engine, query, &advertised, Some(bridge.supports_conversation_restart()));
        Ok(offered.iter().filter(|command| !hidden(&command.command)).map(json::to_value).collect())
    }
}
