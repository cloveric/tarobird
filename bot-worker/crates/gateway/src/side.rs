//! `src/gateway/side.ts`
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::header::AUTHORIZATION;
use tb_core_api::{Bridge, BridgeOpenSide, SharedMap, TranscribeMedia};
use tb_engine_api::{AdapterUsage, AppPlatformTools, Engine, SideAttachment, SideCapability, SideReadOnly, SideResidue, SideSession};
use tb_js::json::{ValueExt, stringify};
use tb_js::path::join;
use tb_js::promise::spawn;
use tb_js::string::encode_uri_component;
use tb_js::{AbortSignal, JsError, Map, Res, Value, json, obj, schema, z};
use tb_media::artifact_paths::{ArtifactKind, workspace_artifact_root_for};
use tb_media::channel_profile::ChannelProfile;
use tb_media::message_normalizer::{build_core_conversation_key, stable_core_numeric_id};
use tb_protocol::index::id_schema;
use tb_protocol::side::{
    SIDE_ATTACHMENT_COUNT_LIMIT, SIDE_ATTACHMENT_FILE_BYTES, SIDE_ATTACHMENT_IMAGE_BYTES, SIDE_ATTACHMENT_TOTAL_BYTES, SIDE_QUESTION_LIMIT,
    side_attachment_ref_schema, side_scope_schema,
};
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType};

use crate::side_attachments::{MaterializeInput, SideAttachmentDownload, materialize_side_attachments, release_side_attachments, sweep_side_attachments};
use crate::side_audio::{SideAudioInput, transcribe_side_audio};
use crate::side_delivery::CreateSideTools;
use crate::side_delivery::{SideChannel, SideDeliveryBudget, SideDeliveryInput, create_side_delivery_tools};
use crate::side_sessions::{
    AskAttachments, CoreSideSessions, PublishDelivery, SideAttachmentRef, SideHost, SideScope, WeakSideSessions, side_error_code, side_session_error,
};
use crate::transport::GatewayTransport;
use tb_config::instance_config::{InstanceConfig, ReadOptions, load_instance_config, read_validated_config_file, resolve_instance_workspace_path};
use tb_runtime::bridge_turn::{check_budget_availability, record_bridge_turn_usage};
use tb_runtime::timeline_events::append_timeline_event_best_effort;

const SIDE_LEASE_SWEEP_MARGIN_MS: i64 = 10 * 60_000;

schema! {
    fn status_schema() = side_scope_schema()
        .extend(["attachments", "audio", "tools", "delivery"].map(|key| (key, z::literal(true).optional())))
        .strict();
    fn open_schema() = side_scope_schema()
        .extend([("requestId", id_schema()), ("tools", z::literal("inherited").optional()), ("delivery", z::literal(true).optional())])
        .strict();
    fn handle_schema() = side_scope_schema().extend([("sideId", id_schema())]).strict();
    fn read_schema() = handle_schema().extend([("revision", z::number().int().nonnegative().optional())]).strict();
    fn ask_schema() = handle_schema()
        .extend([
            ("requestId", id_schema()),
            ("text", z::string().trim().max(SIDE_QUESTION_LIMIT as f64)),
            ("attachments", z::array(side_attachment_ref_schema()).min(1).max(SIDE_ATTACHMENT_COUNT_LIMIT as f64).optional()),
        ])
        .strict()
        .refine(|ask| {
            !ask.str_prop("text").unwrap_or_default().is_empty() || ask.arr_prop("attachments").is_some_and(|files| !files.is_empty())
        });
}

/// Streams one Hub attachment through this Bot's own instance credentials.
pub fn instance_attachment_download(transport: &GatewayTransport) -> Res<SideAttachmentDownload> {
    let client = crate::channel::hub_client()?;
    let transport = transport.clone();
    Ok(Rc::new(move |attachment_id, signal| {
        // The instance route rechecks that this Bot belongs to the file's
        // conversation.
        let url = format!("{}/api/instance/attachments/{}", transport.http_url(), encode_uri_component(&attachment_id));
        let request = client.get(url).header(AUTHORIZATION, transport.auth_header());
        Box::pin(async move {
            let broken = |error: reqwest::Error| JsError::type_error("fetch failed").with_cause(JsError::new(error.to_string()));
            let response = signal.race(async { request.send().await.map_err(broken) }).await?;
            if !response.status().is_success() {
                return Err(side_session_error("attachment_unavailable"));
            }
            Ok(Box::pin(response.bytes_stream().map(move |chunk| chunk.map_err(broken))) as _)
        })
    }))
}

/// Asks whether a conversation's native session is the one the main queue
/// last applied.
pub type BindingReady = Rc<dyn Fn(String) -> tb_js::promise::LocalFuture<'static, Res<bool>>>;

/// What a side conversation can use besides the engine.
#[derive(Clone, Default)]
pub struct SideServices {
    /// Without it questions take no attachments.
    pub download: Option<SideAttachmentDownload>,
    /// Without it recordings are handed over as they are.
    pub transcribe: Option<TranscribeMedia>,
    /// Without it nothing can be delivered and the Bot's own workspace is used.
    pub channel: Option<Rc<dyn SideChannel>>,
    /// Without it nothing can be delivered.
    pub create_tools: Option<CreateSideTools>,
}

struct Config {
    instance: InstanceConfig,
    /// Changes with every setting an open handle depends on.
    signature: String,
}

struct Host {
    bridge: Bridge,
    state_dir: String,
    bot_id: String,
    binding_ready: BindingReady,
    services: SideServices,
    attachment_root: String,
    fingerprint: RefCell<Option<String>>,
    /// The workspace each owner's handle was opened in.
    workspaces: SharedMap<Option<String>>,
    /// One budget per handle, for as long as the handle exists.
    budgets: RefCell<Vec<(Weak<SideScope>, Rc<SideDeliveryBudget>)>>,
    sessions: RefCell<WeakSideSessions>,
}

impl Host {
    async fn config(&self) -> Res<Config> {
        let instance = load_instance_config(&self.state_dir).await;
        let raw = read_validated_config_file(&join(&[&self.state_dir, "config.json"]), ReadOptions::execution()).await?;
        let (approval, permission) = (raw.get("approvalMode"), raw.get("claudePermissionMode"));
        let signature = stringify(&(&instance.engine, &instance.model, &instance.effort, approval, permission));
        Ok(Config { instance, signature })
    }

    async fn workspace(&self, conversation_id: &str, config: &Config) -> Res<Option<String>> {
        let own = match &self.services.channel {
            Some(channel) => channel.conversation_workspace(conversation_id).await?,
            None => None,
        };
        Ok(own.or_else(|| resolve_instance_workspace_path(&config.instance).map(str::to_owned)))
    }

    /// The settings and the workspace must still be those of the open handle.
    async fn still_current(&self, scope: &SideScope) -> Res<(Config, Option<Option<String>>)> {
        let config = self.config().await?;
        if self.fingerprint.borrow().as_ref() != Some(&config.signature) {
            return Err(side_session_error("expired"));
        }
        let opened_in = self.workspaces.get(&scope.owner());
        Ok((config, opened_in))
    }

    fn budget(&self, scope: &Rc<SideScope>) -> Rc<SideDeliveryBudget> {
        let mut budgets = self.budgets.borrow_mut();
        budgets.retain(|(scope, _)| scope.strong_count() > 0);
        if let Some((_, budget)) = budgets.iter().find(|(known, _)| known.as_ptr() == Rc::as_ptr(scope)) {
            return budget.clone();
        }
        let budget = Rc::<SideDeliveryBudget>::default();
        budgets.push((Rc::downgrade(scope), budget.clone()));
        budget
    }
}

#[async_trait(?Send)]
impl SideHost for Host {
    async fn open(&self, scope: Rc<SideScope>, signal: AbortSignal, tools: &str) -> Res<Rc<dyn SideSession>> {
        // A newly selected native session is applied by the main queue. A side
        // question must not silently borrow the previous, stale parent binding.
        if !(self.binding_ready)(scope.conversation_id.clone()).await? {
            return Err(side_session_error("no_main_session"));
        }
        let config = self.config().await?;
        let conversation_key = build_core_conversation_key(&scope.conversation_id, None);
        let workspace_override = self.workspace(&scope.conversation_id, &config).await?;
        self.workspaces.set(scope.owner(), workspace_override.clone());
        let input = BridgeOpenSide {
            chat_id: stable_core_numeric_id(&conversation_key),
            user_id: stable_core_numeric_id(&format!("user:gwuser_{}", scope.user_id)),
            chat_type: "bus".to_owned(),
            conversation_key,
            workspace_override,
            inherit_tools: tools == "inherited",
            locale: Some(config.instance.locale),
            abort_signal: Some(signal),
        };
        self.bridge.open_side_session(input).await
    }

    async fn delivery_tools(
        &self,
        scope: Rc<SideScope>,
        _side_id: &str,
        _request_id: &str,
        signal: AbortSignal,
        publish: PublishDelivery,
    ) -> Res<Option<AppPlatformTools>> {
        let SideServices { channel: Some(channel), create_tools: Some(create_tools), .. } = &self.services else { return Ok(None) };
        let config = self.config().await?;
        if self.fingerprint.borrow().as_ref() != Some(&config.signature) {
            return Err(side_session_error("expired"));
        }
        let workspace_override = self.workspace(&scope.conversation_id, &config).await?;
        if self.workspaces.get(&scope.owner()).is_some_and(|opened_in| opened_in != workspace_override) {
            return Err(side_session_error("expired"));
        }
        let input = SideDeliveryInput {
            channel: channel.clone(),
            state_dir: self.state_dir.clone(),
            conversation_id: scope.conversation_id.clone(),
            workspace_override,
            signal,
            budget: self.budget(&scope),
            publish,
        };
        Ok(Some(create_side_delivery_tools(input, create_tools)))
    }

    async fn before_ask(&self, scope: Rc<SideScope>) -> Res {
        let (config, opened_in) = self.still_current(&scope).await?;
        if let Some(opened_in) = opened_in
            && opened_in != self.workspace(&scope.conversation_id, &config).await?
        {
            return Err(side_session_error("expired"));
        }
        if check_budget_availability(&self.state_dir, config.instance.budget_usd, config.instance.locale).await?.is_some() {
            return Err(side_session_error("budget_exhausted"));
        }
        Ok(())
    }

    fn takes_attachments(&self) -> bool {
        self.services.download.is_some()
    }

    async fn prepare_attachments(
        &self,
        scope: Rc<SideScope>,
        side_id: &str,
        request_id: &str,
        refs: Vec<SideAttachmentRef>,
        signal: AbortSignal,
    ) -> Res<Vec<SideAttachment>> {
        let Some(download) = self.services.download.clone() else { return Err(side_session_error("attachment_unsupported")) };
        let directory = join(&[&self.attachment_root, side_id, request_id]);
        let files = materialize_side_attachments(MaterializeInput { directory, refs: refs.clone(), download, signal: signal.clone() }).await?;
        let Some(transcribe) = self.services.transcribe.clone() else { return Ok(files) };
        // The question carries the same 强制云端/本地转写 overrides as a main
        // message.
        let question = || self.sessions.borrow().upgrade()?.question(&scope, side_id, request_id);
        transcribe_side_audio(SideAudioInput { files, refs: &refs, transcribe, state_dir: self.state_dir.clone(), question: &question, signal }).await
    }

    async fn release_attachments(&self, side_id: &str, request_id: Option<&str>) -> Res {
        if self.services.download.is_none() {
            return Ok(());
        }
        release_side_attachments(&self.attachment_root, side_id, request_id).await
    }

    async fn record(&self, scope: Rc<SideScope>, usage: Option<AdapterUsage>, outcome: &'static str) -> Res {
        let config = self.config().await?;
        let recorded = record_bridge_turn_usage(&self.state_dir, usage.as_ref(), config.instance.budget_usd).await?;
        let metadata = [("command".to_owned(), "side".into()), ("reachedBudget".to_owned(), recorded.reached_budget.into())];
        let event = TimelineEvent {
            instance_name: Some(self.bot_id.clone()),
            channel: Some(TimelineChannel::Gateway),
            conversation_key: Some(build_core_conversation_key(&scope.conversation_id, None)),
            outcome: Some(outcome.to_owned()),
            detail: Some("/side".to_owned()),
            metadata: Some(Map::from_iter(metadata)),
            ..TimelineEvent::new(TimelineEventType::CommandHandled)
        };
        append_timeline_event_best_effort(&self.state_dir, event, "timeline event").await;
        Ok(())
    }
}

/// What a caller asked to be told about.
#[derive(Clone, Copy, Default)]
struct Wanted {
    attachments: bool,
    audio: bool,
    inherit_tools: bool,
    delivery: bool,
}

/// The calls `side.*` of the Hub.
#[derive(Clone)]
pub struct GatewaySideSessions {
    host: Rc<Host>,
    sessions: Rc<RefCell<CoreSideSessions>>,
}

fn flag(value: &Value, key: &str) -> bool {
    value.bool_prop(key) == Some(true)
}

impl GatewaySideSessions {
    pub fn new(bridge: Bridge, state_dir: &str, bot_id: &str, binding_ready: BindingReady, services: SideServices) -> Self {
        // Private copies sit beside ordinary inbound files, under per-handle
        // names that never collide with message directories; Hub uploads are
        // untouched.
        let attachment_root = workspace_artifact_root_for(state_dir, ArtifactKind::Input, ChannelProfile::Gateway);
        let swept = attachment_root.clone();
        spawn(async move { sweep_side_attachments(&swept, 2 * 60 * 60_000 + SIDE_LEASE_SWEEP_MARGIN_MS, None).await });
        let host = Rc::new(Host {
            bridge,
            state_dir: state_dir.to_owned(),
            bot_id: bot_id.to_owned(),
            binding_ready,
            services,
            attachment_root,
            fingerprint: RefCell::default(),
            workspaces: SharedMap::new(),
            budgets: RefCell::default(),
            sessions: RefCell::default(),
        });
        let sessions = Self::create(&host);
        Self { host, sessions: Rc::new(RefCell::new(sessions)) }
    }

    fn create(host: &Rc<Host>) -> CoreSideSessions {
        let sessions = CoreSideSessions::new(host.clone());
        host.sessions.replace(sessions.downgrade());
        sessions
    }

    fn sessions(&self) -> CoreSideSessions {
        self.sessions.borrow().clone()
    }

    pub fn active_count(&self, conversation_id: Option<&str>) -> usize {
        self.sessions().active_count(conversation_id)
    }

    pub fn has_open_session(&self, conversation_id: &str) -> bool {
        self.sessions().has_open_session(conversation_id)
    }

    pub async fn close(&self) {
        self.host.workspaces.clear();
        self.sessions().close_all().await;
    }

    async fn native_capability(&self, conversation_id: &str, inherit_tools: bool) -> Res<(Config, SideCapability)> {
        let config = self.host.config().await?;
        let workspace = self.host.workspace(conversation_id, &config).await?;
        Ok((config, self.host.bridge.side_capability(workspace.as_deref(), inherit_tools)))
    }

    /// `attachments` and `audio`: only for callers that opted in; strict older
    /// clients reject unknown keys. `audio` reports this Gateway's ASR step;
    /// transcripts reach every engine as text.
    async fn capability(&self, conversation_id: &str, wanted: Wanted) -> Res<Value> {
        let Wanted { attachments, audio, inherit_tools, delivery } = wanted;
        let (config, native) = self.native_capability(conversation_id, inherit_tools).await?;
        let services = &self.host.services;
        let inherited = inherit_tools && native.inherits_tools;
        let supported = native.native_context && (native.read_only != SideReadOnly::Advisory || inherited) && native.residue != SideResidue::Residual;
        let files = native.attachments.filter(|_| supported && attachments && services.download.is_some()).map(|files| {
            obj! {
                "images": files.images,
                "files": if files.any_file { "any" } else { "text" },
                "maxCount": SIDE_ATTACHMENT_COUNT_LIMIT,
                "maxFileBytes": SIDE_ATTACHMENT_FILE_BYTES,
                "maxImageBytes": SIDE_ATTACHMENT_IMAGE_BYTES,
                "maxTotalBytes": SIDE_ATTACHMENT_TOTAL_BYTES,
                "audio" ?: (audio && services.transcribe.is_some()).then_some(true),
            }
        });
        let tools = match native.read_only {
            _ if inherited => "inherited",
            SideReadOnly::Enforced => "read-only",
            _ => "none",
        };
        let delivers = supported && delivery && services.channel.is_some() && services.create_tools.is_some() && inherit_tools && native.delivery;
        Ok(obj! {
            "supported": supported,
            "concurrent": native.concurrent,
            "liveContext": native.sees_in_progress_turn,
            "tools": tools,
            "usage" ?: (config.instance.engine == Engine::Claude).then_some("unavailable"),
            "delivery" ?: delivers.then_some(true),
            "attachments" ?: files,
            "reason" ?: (!supported).then_some("unsupported"),
        })
    }

    /// A conversation that moved to another folder loses its side handle.
    async fn assert_scope_workspace(&self, scope: &SideScope, side_id: &str, config: &Config) -> Res {
        let owner = scope.owner();
        let workspaces = &self.host.workspaces;
        if !workspaces.has(&owner) {
            return Ok(());
        }
        let current = self.host.workspace(&scope.conversation_id, config).await?;
        if workspaces.get(&owner).flatten() != current {
            workspaces.delete(&owner);
            let _ = self.sessions().close(scope, side_id).await;
            return Err(side_session_error("expired"));
        }
        Ok(())
    }

    pub async fn call(&self, method: &str, raw: Value) -> Res<Value> {
        match self.handle(method, raw).await {
            Err(error) if error.is("ZodError") => Err(error),
            Err(error) => Ok(json!({ "ok": false, "error": side_error_code(&error) })),
            answered => answered,
        }
    }

    async fn handle(&self, method: &str, raw: Value) -> Res<Value> {
        let config = self.host.config().await?;
        let changed = self.host.fingerprint.borrow().as_ref().is_some_and(|known| *known != config.signature);
        if changed {
            self.host.workspaces.clear();
            self.sessions().close_all().await;
            let next = Self::create(&self.host);
            self.sessions.replace(next);
        }
        self.host.fingerprint.replace(Some(config.signature.clone()));
        let scope_of = |request: &Value| Ok::<SideScope, JsError>(serde_json::from_value(request.clone())?);
        let side_id = |request: &Value| request.str_prop("sideId").unwrap_or_default().to_owned();
        match method {
            "side.status" => {
                let request = status_schema().parse(&raw)?;
                let wanted = Wanted {
                    attachments: flag(&request, "attachments"),
                    audio: flag(&request, "audio"),
                    inherit_tools: flag(&request, "tools"),
                    delivery: flag(&request, "delivery"),
                };
                Ok(json!({ "ok": true, "capability": self.capability(&scope_of(&request)?.conversation_id, wanted).await? }))
            }
            "side.open" => {
                let request = open_schema().parse(&raw)?;
                let scope = scope_of(&request)?;
                let wanted = Wanted { inherit_tools: request.prop("tools").is_some(), delivery: flag(&request, "delivery"), ..Wanted::default() };
                let capability = self.capability(&scope.conversation_id, wanted).await?;
                if wanted.delivery && !flag(&capability, "delivery") || wanted.inherit_tools && capability.str_prop("tools") != Some("inherited") {
                    return Err(side_session_error("unsupported"));
                }
                self.sessions().open(&scope, request.str_prop("requestId").unwrap_or_default(), capability)
            }
            "side.read" => {
                let request = read_schema().parse(&raw)?;
                let (scope, side_id) = (scope_of(&request)?, side_id(&request));
                self.assert_scope_workspace(&scope, &side_id, &config).await?;
                let revision = request.i64_prop("revision").and_then(|revision| u64::try_from(revision).ok());
                Ok(obj! { "ok": true, ..self.sessions().read(&scope, &side_id, revision)? })
            }
            "side.ask" => {
                let request = ask_schema().parse(&raw)?;
                let (scope, side_id) = (scope_of(&request)?, side_id(&request));
                self.assert_scope_workspace(&scope, &side_id, &config).await?;
                let refs: Vec<SideAttachmentRef> = match request.prop("attachments") {
                    Some(refs) => serde_json::from_value(refs.clone())?,
                    None => Vec::new(),
                };
                let support = if refs.is_empty() || self.host.services.download.is_none() {
                    None
                } else {
                    self.native_capability(&scope.conversation_id, false).await?.1.attachments
                };
                let text = |key: &str| request.str_prop(key).unwrap_or_default();
                self.sessions().ask(&scope, &side_id, text("requestId"), text("text"), AskAttachments { refs, support })
            }
            _ => {
                let request = handle_schema().parse(&raw)?;
                let (scope, side_id) = (scope_of(&request)?, side_id(&request));
                match method {
                    "side.stop" => {
                        self.assert_scope_workspace(&scope, &side_id, &config).await?;
                        self.sessions().stop(&scope, &side_id)
                    }
                    "side.close" => {
                        self.host.workspaces.delete(&scope.owner());
                        let closing = self.sessions().close(&scope, &side_id);
                        closing.await
                    }
                    _ => Err(side_session_error("unsupported")),
                }
            }
        }
    }
}
