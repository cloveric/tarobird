//! Live controls of the native Pi session behind a conversation. They never
//! start, resume or restore anything.
use tb_core_api::ControlScope;
use tb_engine_api::PiLiveSession;
use tb_js::hash::sha256_hex;
use tb_js::json::{Map, stringify};
use tb_js::string::head16;
use tb_js::{Promise, obj};
use tb_protocol::pi_commands::pi_session_commands;
use tb_protocol::pi_session::{pi_session_snapshot_schema, pi_session_thinking_schema};

use super::*;
use tb_config::pi_models::{decode_pi_model, encode_pi_model, parse_pi_models};

const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

fn session_token(scope: &ControlScope, session_id: &str, live: &dyn PiLiveSession) -> String {
    sha256_hex(stringify(&[&*scope.conversation_key, session_id, live.token()]))
}

fn ui_text(value: &str, max: usize) -> String {
    let sequences = re!(r"\u001b\[[0-?]*[ -/]*[@-~]");
    let controls = re!(r"[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]");
    head16(&controls.replace_all(&sequences.replace_all(value, ""), ""), max).to_owned()
}

fn is_safe_key(key: &str) -> bool {
    !key.is_empty() && key.encode_utf16().count() <= 80 && !matches!(key, "__proto__" | "prototype" | "constructor")
}

fn ui(state: &Value) -> Value {
    let ui = &state["ui"];
    let entries = |name: &str| ui[name].as_object().into_iter().flatten().filter(|(key, _)| is_safe_key(key));
    let status: Map<String, Value> = entries("status").filter_map(|(key, value)| Some((key.clone(), ui_text(value.as_str()?, 1000).into()))).take(20).collect();
    let widgets: Map<String, Value> = entries("widgets")
        .filter_map(|(key, widget)| {
            let (lines, placement) = (widget["lines"].as_array()?, widget["placement"].as_str()?);
            if !matches!(placement, "aboveEditor" | "belowEditor") {
                return None;
            }
            let lines: Vec<String> = lines.iter().filter_map(Value::as_str).take(20).map(|line| ui_text(line, 1000)).collect();
            Some((key.clone(), obj! { "placement": placement, "lines": lines }))
        })
        .take(10)
        .collect();
    obj! { "status": status, "widgets": widgets, "title" ?: ui["title"].as_str().map(|title| ui_text(title, 200)) }
}

fn answer(outcome: &str, reason: Option<&str>, detail: Option<Value>) -> Value {
    obj! { "outcome": outcome, "reason" ?: reason, "detail" ?: detail }
}

fn rejected(reason: &str) -> Value {
    answer("rejected", Some(reason), None)
}

fn invalid(detail: Value) -> Value {
    answer("rejected", Some("invalid"), Some(detail))
}

/// Why Pi refused a value. Pi words an unknown model and a provider without
/// credentials alike ("Model not found"); its catalog lists only signed-in
/// providers, so a provider absent from it is the sign-in case.
async fn rejection_detail(error: &JsError, model: Option<&(String, String)>, live: &dyn PiLiveSession) -> Value {
    if error.get_str("reason").as_deref() == Some("thinking-unsupported") {
        let allowed: Vec<Value> = error.get("allowed").and_then(|allowed| allowed.as_array().cloned()).unwrap_or_default();
        let allowed: Vec<Value> = allowed.into_iter().filter(|level| pi_session_thinking_schema().ok(level).is_some()).collect();
        return obj! { "kind": "thinking_unsupported", "allowed" ?: (!allowed.is_empty()).then_some(allowed) };
    }
    let Some((provider, _)) = model else { return obj! { "kind": "default_unavailable" } };
    let Ok(catalog) = live.list_models().await else { return obj! { "kind": "model_unavailable" } };
    let signed_in = catalog.iter().any(|entry| entry["provider"].as_str() == Some(provider));
    obj! { "kind": if signed_in { "model_not_found" } else { "provider_unavailable" } }
}

/// The exact process and binding a request concerns.
#[derive(Clone)]
struct LiveScope {
    bridge: EngineBridge,
    control: ControlScope,
    scope: ConversationScope,
    session_id: String,
    may_use: Rc<dyn Fn(&str) -> bool>,
    live: Rc<dyn PiLiveSession>,
    needs_history: bool,
}

impl LiveScope {
    async fn is_current(&self) -> Res<bool> {
        if self.needs_history && !self.bridge.history_available(&self.scope).await {
            return Ok(false);
        }
        if !is_current(&self.control).await? {
            return Ok(false);
        }
        Ok(self.bridge.still_bound(&self.scope, &self.session_id).await?
            && (self.may_use)(&self.session_id)
            && !self.bridge.shared().is_mutating(&self.session_id)
            && self.live.is_current())
    }
}

impl EngineBridge {
    async fn pi_live_scope(&self, control: ControlScope, needs_history: bool) -> Res<Option<LiveScope>> {
        let scope = scope_of(control.chat_id, &control.conversation_key);
        let may_use: Rc<dyn Fn(&str) -> bool> = Rc::new(self.session_turn_access(&scope).await?);
        let session = self.sessions().get_existing_session(&scope).await?.filter(|session_id| may_use(session_id));
        let Some(session_id) = session else { return Ok(None) };
        let live = self.adapter().pi_live_session(&session_id);
        Ok(live.map(|live| LiveScope { bridge: self.clone(), control, scope, session_id, may_use, live, needs_history }))
    }

    pub(super) async fn read_pi_session(&self, control: ControlScope) -> Res<Value> {
        if !self.adapter().supports(Method::PiLiveSession) {
            return Ok(obj! { "supported": false });
        }
        let nothing = || obj! { "supported": true };
        let Some(at) = self.pi_live_scope(control, false).await? else { return Ok(nothing()) };
        if !at.is_current().await? {
            return Ok(nothing());
        }
        Ok(at.read().await.ok().flatten().unwrap_or_else(nothing))
    }

    pub(super) async fn write_pi_session(&self, control: ControlScope, change: Value) -> Res<Value> {
        if !self.adapter().supports(Method::PiLiveSession) {
            return Ok(rejected("unsupported"));
        }
        let Some(at) = self.pi_live_scope(control, true).await? else { return Ok(rejected("stale")) };
        if change["expectedSession"].as_str() != Some(&session_token(&at.control, &at.session_id, &*at.live)) || !at.is_current().await? {
            return Ok(rejected("stale"));
        }
        let (is_model, value) = (change["action"] == "model", change["value"].as_str());
        let model = value.filter(|_| is_model).map(decode_pi_model);
        if model.as_ref().is_some_and(Option::is_none) {
            return Ok(invalid(obj! { "kind": "model_invalid" }));
        }
        let model = model.flatten();
        let thinking = value.filter(|_| !is_model);
        if thinking.is_some_and(|level| !THINKING_LEVELS.contains(&level)) {
            return Ok(invalid(obj! { "kind": "thinking_invalid", "allowed": THINKING_LEVELS.to_vec() }));
        }
        // The handle repeats `is_current` immediately before its actual native
        // write, after any asynchronous lookup of defaults or supported thinking
        // levels.
        let guarded = at.clone();
        let check: tb_engine_api::IsCurrentSession = Rc::new(move || {
            let at = guarded.clone();
            Box::pin(async move { at.is_current().await })
        });
        let written: Res<bool> = async {
            let state = if is_model { at.live.set_model(model.clone(), check).await? } else { at.live.set_thinking_level(thinking, check).await? };
            Ok(at.is_current().await? && state["sessionId"].as_str() == Some(&at.session_id))
        }
        .await;
        Ok(match written {
            Ok(true) => answer("accepted", None, None),
            // These typed value rejections occur before a write or after an explicit
            // native refusal, including a single-field reset to the Bot default.
            // Post-write reads/guards stay uncertain.
            Err(error)
                if error.is(errors::PI_NATIVE_REJECTED) && matches!(error.get_str("reason").as_deref(), Some("model-unavailable" | "thinking-unsupported")) =>
            {
                invalid(rejection_detail(&error, model.as_ref(), &*at.live).await)
            }
            Ok(false) | Err(_) => answer("unknown", Some("uncertain"), None),
        })
    }
}

impl LiveScope {
    async fn read(&self) -> Res<Option<Value>> {
        // Each request goes on by itself, also when another one fails first.
        let (state, models, commands) = (self.live.clone(), self.live.clone(), self.live.clone());
        let (state, models, commands) = tokio::try_join!(
            Promise::start(async move { state.get_state().await }),
            Promise::start(async move { models.list_models().await }),
            Promise::start(async move { Ok(commands.list_commands().await.unwrap_or_default()) }),
        )?;
        if !self.is_current().await? || state["sessionId"].as_str() != Some(&self.session_id) {
            return Ok(None);
        }
        let chosen = &state["model"];
        let model = chosen["provider"].as_str().zip(chosen["modelId"].as_str()).map(|(provider, model)| encode_pi_model(provider, model));
        let mut choices = parse_pi_models(&models);
        choices.truncate(5000);
        let session = obj! {
            "token": session_token(&self.control, &self.session_id, &*self.live),
            "model" ?: model.filter(|model| decode_pi_model(model).is_some()),
            "modelSource": state["modelSource"].clone(),
            "thinking": state["thinkingLevel"].clone(),
            "thinkingLevels": state["availableThinkingLevels"].clone(),
            "choices": choices,
            "busy": state["isStreaming"] == true || state["isCompacting"] == true,
            "bridge": state["bridge"].clone(),
            "ui": ui(&state),
            "commands": pi_session_commands(&commands),
        };
        Ok(pi_session_snapshot_schema().ok(&obj! { "supported": true, "session": session }))
    }
}
