//! A channel, a Bridge, a scheduler, settings and local sessions that answer
//! from a script and write down what they were asked.
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use async_trait::async_trait;
use bytes::Bytes;
use serde::de::DeserializeOwned;
use tb_core_api::{
    AccessDecision, AccessInput, Bridge, BridgeUpdateGoal, BridgeWatchGoal, Card, Channel, ConversationScope, CoreBridge, CoreChannel, GoalScope, MessageId,
    Scheduler, SendInput, SendOptions, ServiceRuntime, TurnInput, TurnResponse,
};
use tb_engine_api::{AdapterResponse, ContextUsage, Effort, Engine, EngineOverride, EngineStreamEvent, ExternalSession, GoalWatchMode, ThreadGoalResponse};
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::{JsError, Map, Res, Value, json, obj};
use tb_media::message_normalizer::{BridgeChatType, ChatMode, NormalizedBridgeMessage};
use tb_media::session_scanner::ScannedSession;

use super::super::CommandInput;
use crate::settings::{self, OmpCatalog, Settings};
use crate::shared::session_commands::LocalSessions;

#[derive(Default)]
pub struct Script {
    /// Method → its results in order; the last one repeats. `{ throw }` fails.
    results: RefCell<Map<String, Value>>,
    used: RefCell<HashMap<String, usize>>,
    pub calls: RefCell<Vec<Value>>,
    /// `[to, input, replyTo, replyInThread]`
    pub sends: RefCell<Vec<Value>>,
}

impl Script {
    pub fn new(results: Value) -> Rc<Self> {
        let script = Self::default();
        script.results.replace(results.as_object().cloned().unwrap_or_default());
        Rc::new(script)
    }

    /// The next result, or `fallback` for a method the script does not name.
    pub fn answer(&self, name: &str, fallback: Value) -> Res<Value> {
        let results = self.results.borrow();
        let Some(results) = results.get(name).and_then(Value::as_array) else { return Ok(fallback) };
        let mut used = self.used.borrow_mut();
        let next = used.entry(name.to_owned()).or_default();
        let result = results[(*next).min(results.len() - 1)].clone();
        *next += 1;
        match result.str_prop("throw") {
            Some(message) => Err(JsError::new(message)),
            None => Ok(result),
        }
    }

    pub fn note(&self, name: &str, arguments: impl IntoIterator<Item = Value>) {
        self.calls.borrow_mut().push(std::iter::once(name.into()).chain(arguments).collect());
    }

    fn asked(&self, name: &str, arguments: impl IntoIterator<Item = Value>, fallback: Value) -> Res<Value> {
        self.note(name, arguments);
        self.answer(name, fallback)
    }

    pub fn bridge(self: &Rc<Self>) -> Bridge {
        Rc::new(ScriptedBridge(self.clone()))
    }

    pub fn channel(self: &Rc<Self>) -> Channel {
        Rc::new(ScriptedChannel(self.clone()))
    }

    pub fn scheduler(self: &Rc<Self>) -> Rc<dyn Scheduler> {
        Rc::new(ScriptedScheduler(self.clone()))
    }

    pub fn local_sessions(self: &Rc<Self>) -> Rc<dyn LocalSessions> {
        Rc::new(ScriptedSessions(self.clone()))
    }

    /// Connects the settings of this thread to the script.
    pub fn connect_settings(self: &Rc<Self>) {
        settings::connect(Rc::new(ScriptedSettings(self.clone())));
    }

    /// A command input as the message handler builds it.
    pub fn input(self: &Rc<Self>, state_dir: &str) -> CommandInput {
        CommandInput {
            channel: self.channel(),
            bridge: self.bridge(),
            runtime: ServiceRuntime::new(None),
            state_dir: state_dir.to_owned(),
            instance_name: None,
            request_approval: Rc::new(|_| Box::pin(async { Err(JsError::new("no approval here")) })),
            require_mention_in_group: None,
            abort_signal: None,
            conversation_resume: None,
            is_current_goal_session: None,
            workspace_override: None,
            resolve_engine_workspace: None,
            create_run_card: None,
        }
    }
}

fn read<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

fn optional<T: DeserializeOwned>(value: Value) -> Option<T> {
    (!value.is_null()).then(|| read(value))
}

/// What was sent, as the TypeScript passes it on.
pub fn sent(input: SendInput) -> Value {
    match input {
        SendInput::Text(text) => json!({ "text": text }),
        SendInput::Markdown(text) => json!({ "markdown": text }),
        SendInput::Card(card) => json!({ "card": card.body }),
        other => panic!("commands do not send {other:?}"),
    }
}

struct ScriptedChannel(Rc<Script>);

#[async_trait(?Send)]
impl CoreChannel for ScriptedChannel {
    async fn send(&self, to: &str, input: SendInput, options: SendOptions) -> Res<MessageId> {
        let input = sent(input);
        self.0.sends.borrow_mut().push(json!([to, input, options.reply_to, options.reply_in_thread]));
        self.0.answer("send", Value::Null)?;
        Ok(format!("sent-{}", self.0.sends.borrow().len()))
    }
    async fn update_card(&self, _message_id: &str, _card: Card, _run_plan_refresh: bool) -> Res {
        Ok(())
    }
    async fn recall_message(&self, _message_id: &str) -> Res {
        Ok(())
    }
    async fn can_steer_conversation(&self, _chat_id: &str) -> Res<bool> {
        Ok(self.0.answer("canSteerConversation", true.into())?.truthy())
    }
    async fn group_workspaces(&self, _conversation_id: &str) -> Res<Vec<String>> {
        Ok(read(self.0.answer("groupWorkspaces", json!([]))?))
    }
    async fn add_reaction(&self, _message_id: &str, _emoji_type: &str) -> Res<String> {
        Ok(String::new())
    }
    async fn remove_reaction(&self, _message_id: &str, _reaction_id: &str) -> Res {
        Ok(())
    }
    async fn remove_reaction_by_emoji(&self, _message_id: &str, _emoji_type: &str) -> Res<bool> {
        Ok(true)
    }
    async fn download_resource(&self, _file_key: &str) -> Res<Bytes> {
        Ok(Bytes::new())
    }
    async fn get_chat_mode(&self, _chat_id: &str) -> Res<ChatMode> {
        Ok(ChatMode::P2p)
    }
}

/// A function or a signal in a log: only that it is there.
fn present<T>(value: &Option<T>, name: &'static str) -> Option<&'static str> {
    value.as_ref().map(|_| name)
}

pub fn goal_scope(scope: &GoalScope) -> Map<String, Value> {
    let scope = obj! {
        "chatId": scope.chat_id, "userId" ?: scope.user_id, "chatType" ?: scope.chat_type.clone(), "conversationKey" ?: scope.conversation_key.clone(),
        "workspaceOverride" ?: scope.workspace_override.clone(), "sessionId" ?: scope.session_id.clone(),
        "isCurrentSession" ?: present(&scope.is_current_session, "<function>"),
    };
    scope.as_object().unwrap().clone()
}

pub fn goal_set(scope: &GoalScope, objective: &str, token_budget: Option<Option<u64>>) -> Value {
    obj! { ..goal_scope(scope), "objective": objective, "tokenBudget" ?: token_budget }
}

pub fn goal_clear(scope: &GoalScope, automatic: bool) -> Value {
    obj! { ..goal_scope(scope), "origin": origin(automatic) }
}

pub fn goal_update(input: &BridgeUpdateGoal) -> Value {
    obj! {
        ..goal_scope(&input.scope), "objective" ?: input.objective.clone(), "status" ?: input.status.map(|status| status.as_str()),
        "tokenBudget" ?: input.token_budget, "origin": origin(input.automatic),
    }
}

pub fn goal_watch(input: &BridgeWatchGoal) -> Value {
    let mode = input.mode.map(|mode| match mode {
        GoalWatchMode::Replace => "replace",
        GoalWatchMode::Resume => "resume",
        GoalWatchMode::Observe => "observe",
    });
    obj! { ..goal_scope(&input.scope), "mode" ?: mode, "objective": input.objective.clone(), "tokenBudget" ?: input.token_budget }
}

fn origin(automatic: bool) -> &'static str {
    if automatic { "automatic" } else { "user" }
}

/// The parts of a turn that commands fill in.
fn turn(input: &TurnInput) -> Value {
    obj! {
        "chatId": input.chat_id, "userId": input.user_id, "chatType": input.chat_type.clone(), "conversationKey" ?: input.conversation_key.clone(),
        "locale" ?: input.locale.map(|locale| locale.as_str()), "text": input.text.clone(), "files": input.files.clone(),
        "workspaceOverride" ?: input.workspace_override.clone(), "disableRuntimeTimeout": input.disable_runtime_timeout,
        "abortSignal" ?: present(&input.abort_signal, "<signal>"), "onEngineEvent" ?: present(&input.on_engine_event, "<function>"),
    }
}

pub fn goal_response(value: Value) -> ThreadGoalResponse {
    ThreadGoalResponse { goal: optional(value["goal"].clone()), session_id: value["sessionId"].as_str().map(str::to_owned) }
}

struct ScriptedBridge(Rc<Script>);

#[async_trait(?Send)]
impl CoreBridge for ScriptedBridge {
    fn supports_conversation_restart(&self) -> bool {
        self.0.answer("supportsConversationRestart", false.into()).unwrap().truthy()
    }
    async fn check_user_authorization(&self, input: AccessInput) -> Res<AccessDecision> {
        let asked = obj! {
            "chatId": input.chat_id, "userId": input.user_id, "chatType": input.chat_type, "conversationKey" ?: input.conversation_key,
            "locale" ?: input.locale.map(|locale| locale.as_str()),
        };
        let decision = self.0.asked("checkUserAuthorization", [asked], json!({ "kind": "allow" }))?;
        let (text, single_chat_locked) = (decision["text"].as_str().map(str::to_owned), false);
        Ok(match decision["kind"].as_str() {
            Some("reply") => AccessDecision::Reply { text, single_chat_locked },
            Some("deny") => AccessDecision::Deny { text, single_chat_locked },
            _ => AccessDecision::Allow,
        })
    }
    async fn handle_authorized_message(&self, input: TurnInput) -> Res<TurnResponse> {
        let answer = self.0.asked("handleAuthorizedMessage", [turn(&input)], json!({ "text": "done" }))?;
        for status in answer["compaction"].as_array().into_iter().flatten() {
            let status = status.as_str().unwrap().to_owned();
            let event = EngineStreamEvent::ContextCompaction { id: "c-1".to_owned(), status, checkpoint: None, duration_ms: None, session_id: None };
            if let Some(observer) = &input.on_engine_event {
                observer(event).await.unwrap();
            }
        }
        Ok(AdapterResponse { text: answer["text"].as_str().unwrap().to_owned(), ..AdapterResponse::default() }.into())
    }
    async fn get_context_usage(&self, scope: ConversationScope, workspace_override: Option<&str>, passive: bool) -> Res<Option<ContextUsage>> {
        assert!(!passive, "a command asks for a fresh number");
        let asked = obj! { "chatId": scope.chat_id, "conversationKey" ?: scope.conversation_key, "workspaceOverride" ?: workspace_override };
        Ok(optional(self.0.asked("getContextUsage", [asked], Value::Null)?))
    }
    async fn validate_codex_thread(&self, thread_id: &str, workspace_override: Option<&str>) -> Res<Option<ExternalSession>> {
        Ok(optional(self.0.asked("validateCodexThread", [thread_id.into(), json!(workspace_override)], Value::Null)?))
    }
    async fn list_external_sessions(&self, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        Ok(read(self.0.asked("listExternalSessions", [json!(cwd), json!(limit)], json!([]))?))
    }
    fn release_session(&self, session_id: &str) {
        self.0.note("releaseSession", [session_id.into()]);
    }
    async fn get_thread_goal(&self, scope: GoalScope) -> Res<ThreadGoalResponse> {
        Ok(goal_response(self.0.asked("getThreadGoal", [goal_scope(&scope).into()], json!({ "goal": null }))?))
    }
    async fn set_thread_goal(&self, scope: GoalScope, objective: &str, token_budget: Option<Option<u64>>) -> Res<ThreadGoalResponse> {
        Ok(goal_response(self.0.asked("setThreadGoal", [goal_set(&scope, objective, token_budget)], json!({ "goal": null }))?))
    }
    async fn update_thread_goal(&self, input: BridgeUpdateGoal) -> Res<ThreadGoalResponse> {
        Ok(goal_response(self.0.asked("updateThreadGoal", [goal_update(&input)], json!({ "goal": null }))?))
    }
    async fn clear_thread_goal(&self, scope: GoalScope, automatic: bool) -> Res<bool> {
        Ok(self.0.asked("clearThreadGoal", [goal_clear(&scope, automatic)], json!({ "cleared": false }))?["cleared"].truthy())
    }
}

struct ScriptedScheduler(Rc<Script>);

#[async_trait(?Send)]
impl Scheduler for ScriptedScheduler {
    async fn refresh(&self) -> Res {
        self.0.asked("refresh", [], Value::Null).map(drop)
    }
    async fn run_job_now(&self, job_id: &str) -> Res<bool> {
        Ok(self.0.asked("runJobNow", [job_id.into()], true.into())?.truthy())
    }
}

struct ScriptedSettings(Rc<Script>);

impl ScriptedSettings {
    fn change(&self, name: &str, engine: Engine, patch: Option<Value>, error: &str) -> LocalFuture<'static, Res<Value>> {
        // The number of running turns, which commands always give as zero.
        let result = self.0.asked(name, [engine.as_str().into(), 0.into(), json!(patch)], json!({ "ok": false, "error": error }));
        Box::pin(async move { result })
    }
}

impl Settings for ScriptedSettings {
    fn model_settings(&self, _state_dir: String, engine: Engine, patch: Option<Value>) -> LocalFuture<'static, Res<Value>> {
        self.change("modelSettings", engine, patch, "model_catalog_unavailable")
    }
    fn effort_settings(&self, _state_dir: String, engine: Engine, patch: Option<Value>) -> LocalFuture<'static, Res<Value>> {
        self.change("effortSettings", engine, patch, "effort_catalog_unavailable")
    }
    fn speed_settings(&self, _state_dir: String, engine: Engine, patch: Option<Value>) -> LocalFuture<'static, Res<Value>> {
        self.change("speedSettings", engine, patch, "speed_unavailable")
    }
    fn verify_custom_codex_max(&self, model: Option<String>, effort: Effort, cwd: Option<String>) -> LocalFuture<'static, bool> {
        let verified = self.0.asked("verifyCustomCodexMax", [json!(model), effort.as_str().into(), json!(cwd)], false.into()).unwrap().truthy();
        Box::pin(async move { verified })
    }
    fn pi_efforts(&self, model: String, cwd: String) -> LocalFuture<'static, Res<Vec<String>>> {
        let efforts = self.0.asked("piEfforts", [model.into(), cwd.into()], json!([]));
        Box::pin(async move { Ok(read(efforts?)) })
    }
    fn omp_models(&self, cwd: String) -> LocalFuture<'static, Res<OmpCatalog>> {
        let catalog = self.0.asked("ompModels", [cwd.into()], json!({ "models": [] }));
        Box::pin(async move {
            let catalog = catalog?;
            let models = catalog["models"].as_array().unwrap().iter().map(|model| (model["id"].as_str().unwrap().to_owned(), read(model["efforts"].clone())));
            Ok(OmpCatalog { models: models.collect(), default_model: catalog["defaultModel"].as_str().map(str::to_owned) })
        })
    }
}

struct ScriptedSessions(Rc<Script>);

impl ScriptedSessions {
    fn list(&self, name: &str) -> LocalFuture<'static, Res<Vec<ScannedSession>>> {
        let sessions = self.0.answer(name, json!([]));
        Box::pin(async move { Ok(sessions?.as_array().unwrap().iter().map(scanned).collect()) })
    }
}

fn scanned(session: &Value) -> ScannedSession {
    let field = |name: &str| session[name].as_str().map(str::to_owned);
    ScannedSession {
        session_id: field("sessionId").unwrap(),
        dir_name: field("dirName").unwrap(),
        workspace_path: field("workspacePath"),
        modified_at: tb_js::time::parse(session["modifiedAt"].as_str().unwrap()).unwrap(),
        display_name: field("displayName").unwrap(),
    }
}

impl LocalSessions for ScriptedSessions {
    fn recent_claude(&self, _hours: f64) -> LocalFuture<'static, Res<Vec<ScannedSession>>> {
        self.list("recentClaude")
    }
    fn find_claude(&self, _session_id: &str) -> LocalFuture<'static, Res<Option<ScannedSession>>> {
        let session = self.0.answer("findClaude", Value::Null);
        Box::pin(async move { Ok(session?.as_object().map(|_| ()).map(|()| unreachable!())) })
    }
    fn recent_antigravity(&self, _hours: f64) -> LocalFuture<'static, Res<Vec<ScannedSession>>> {
        self.list("recentAntigravity")
    }
}

/// A private message of the App, changed by the given fields.
pub fn message(fields: &Value, text: &str) -> NormalizedBridgeMessage {
    let field = |name: &str| fields[name].as_str().map(str::to_owned);
    let number = |name: &str, usual: i64| fields[name].as_i64().unwrap_or(usual);
    let conversation_key = field("conversationKey").unwrap_or_else(|| "gateway:conv-1".to_owned());
    NormalizedBridgeMessage {
        history_input_merged: false,
        native_review_admission: false,
        native_input: None,
        teamwork_turn: None,
        teamwork_background: false,
        teamwork_controller: None,
        bot_source: None,
        agent_bus: None,
        group_discussion: None,
        group_schedule: None,
        group_task: None,
        engine_override: fields.get("engineOverride").map(|own| EngineOverride {
            model: own["model"].as_str().map(str::to_owned),
            effort: own["effort"].as_str().and_then(Effort::from_name),
            ..EngineOverride::default()
        }),
        workspace_override: field("workspaceOverride"),
        message_id: field("messageId").unwrap_or_else(|| "msg-1".to_owned()),
        chat_id: field("chatId").unwrap_or_else(|| "conv-1".to_owned()),
        chat_mode: None,
        chat_name: None,
        thread_id: field("threadId"),
        reply_to_message_id: None,
        sender_id: "user-1".to_owned(),
        sender_name: None,
        bridge_chat_id: number("bridgeChatId", 1001),
        bridge_access_chat_id: number("bridgeAccessChatId", 1001),
        bridge_user_id: number("bridgeUserId", 2001),
        bridge_chat_type: if fields["bridgeChatType"] == "group" { BridgeChatType::Group } else { BridgeChatType::Private },
        access_conversation_key: field("accessConversationKey").unwrap_or_else(|| conversation_key.clone()),
        conversation_key,
        text: text.to_owned(),
        asr_routing_text: None,
        reply_context: None,
        mentions: fields["mentions"].as_array().cloned().unwrap_or_default(),
        attachments: Vec::new(),
        goal_objective: None,
    }
}
