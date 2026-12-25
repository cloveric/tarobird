//! Reading values of the app-server protocol and of Codex's own config files.
use tb_engine_api::{Effort, Engine, EngineOverride, GoalStatus, Locale, ThreadGoal, ThreadGoalResponse};
use tb_engine_kit::Env;
use tb_js::json::ValueExt;
use tb_js::string::{head16, len16, trim};
use tb_js::{JsError, Res, Value, fs, path, re};
use tb_media::codex_web_citations::{CodexWebCitationOptions, CodexWebSources, add_codex_web_sources, render_codex_web_citations};

use super::items::{extract_codex_tool_item, is_web_search_item};
use tb_config::custom_catalog_max::is_custom_codex_max;
use tb_config::instance_config::{resolve_engine_override, unsupported_engine_effort_error};
use tb_engine_kit::generated_files::extract_generated_image_path;
use tb_engine_kit::thread_writer_lock::resolve_codex_home;

pub(super) const MAX_INSTRUCTIONS_CHARS: usize = 16_000;

/// A text field that says something. Protocol ids and deltas are used only then.
pub(super) fn text<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a str> {
    value?.str_prop(key).filter(|text| !text.is_empty())
}

pub(super) fn thread_id(params: Option<&Value>) -> Option<&str> {
    text(params, "threadId")
}

/// `params.turnId`, else `params.turn.id`.
pub(super) fn turn_id(params: Option<&Value>) -> Option<&str> {
    text(params, "turnId").or_else(|| text(params?.prop("turn"), "id"))
}

pub(super) fn thread_id_of_result(result: Option<&Value>) -> Option<&str> {
    let result = result?;
    result.str_prop("threadId").or_else(|| result.prop("thread")?.str_prop("id"))
}

/// A text field with more than white space, without the white space around it.
pub(super) fn trimmed(value: &Value, key: &str) -> Option<String> {
    value.str_prop(key).map(trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

#[derive(Default)]
pub(super) struct TurnItems {
    pub text: String,
    pub generated_image_paths: Vec<String>,
}

pub(super) fn cited(text: &str, sources: Option<&CodexWebSources>) -> String {
    render_codex_web_citations(text, Locale::En, CodexWebCitationOptions { sources, preserve_unresolved: true, ..Default::default() })
}

pub(super) fn read_turn_items(items: Option<&Value>, previous_sources: Option<&CodexWebSources>) -> TurnItems {
    let Some(items) = items.and_then(Value::as_array) else { return TurnItems::default() };
    let mut generated_image_paths: Vec<String> = Vec::new();
    let mut answer = "";
    for item in items.iter().rev() {
        if let Some(path) = extract_generated_image_path(item).filter(|path| !path.is_empty() && !generated_image_paths.contains(path)) {
            generated_image_paths.push(path);
        }
        if answer.is_empty() && is_agent_message(item) {
            answer = item.str_prop("text").filter(|text| !trim(text).is_empty()).unwrap_or_default();
        }
    }
    generated_image_paths.reverse();
    let mut sources = previous_sources.cloned();
    for item in items.iter().filter(|item| is_web_search_item(item)) {
        sources = add_codex_web_sources(sources.as_ref(), extract_codex_tool_item(item).and_then(|tool| tool.sources).as_deref());
    }
    TurnItems { text: cited(answer, sources.as_ref()), generated_image_paths }
}

/// A final answer message, not a question the agent asked on the side.
pub(super) fn is_agent_message(item: &Value) -> bool {
    item.str_prop("type") == Some("agentMessage") && item.str_prop("delivery") != Some("async")
}

pub(super) fn read_thread_goal(goal: Option<&Value>) -> Option<ThreadGoal> {
    let goal = goal?;
    let number = |key: &str| goal.f64_prop(key).unwrap_or(0.0);
    Some(ThreadGoal {
        thread_id: goal.str_prop("threadId")?.to_owned(),
        objective: goal.str_prop("objective")?.to_owned(),
        status: GoalStatus::from_name(goal.str_prop("status")?)?,
        token_budget: goal.f64_prop("tokenBudget").map(|budget| budget as u64),
        tokens_used: number("tokensUsed") as u64,
        usage_scope: None,
        time_used_seconds: number("timeUsedSeconds"),
        created_at: number("createdAt"),
        updated_at: number("updatedAt"),
    })
}

pub(super) fn read_goal_response(result: &Value) -> Res<ThreadGoalResponse> {
    let raw = result.prop("goal");
    if raw.is_some_and(Value::is_null) {
        return Ok(ThreadGoalResponse::default());
    }
    // Only a confirmed null means cleared. Unknown/new states must not erase a
    // goal or make a caller claim that no goal exists.
    let goal = read_thread_goal(raw).ok_or_else(|| JsError::new("Invalid Codex goal response"))?;
    Ok(ThreadGoalResponse { goal: Some(goal), session_id: None })
}

/// Read top-level `model` and `model_reasoning_effort` from Codex config.toml files
/// (workspace `.codex/config.toml` taking precedence over `$CODEX_HOME/config.toml`)
/// so a deferred reset to "engine default" while another thread keeps app-server busy
/// resolves Codex's true native default rather than sticking to spawn-time `-c` overrides (#343).
fn parse_top_level_toml_string(content: &str, key: &str) -> Option<String> {
    for raw in content.split('\n') {
        let line = trim(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Stop at first TOML table header
        if line.starts_with('[') {
            break;
        }
        let Some(rest) = line.strip_prefix(key) else { continue };
        if let Some(found) = re!(r#"^\s*=\s*(?:"([^"]*)"|'([^']*)')\s*(?:#.*)?$"#, "").exec(rest) {
            let value = trim(found.get(1).or_else(|| found.get(2)).unwrap_or_default());
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

/// `(model, effort)`
pub(crate) type ModelSettings = (Option<String>, Option<String>);

pub(super) async fn read_codex_config_toml_defaults(cwd: &str, engine_home_path: Option<&str>, env: &Env) -> ModelSettings {
    let mut candidates = Vec::new();
    if !cwd.is_empty() {
        candidates.push(path::join(&[cwd, ".codex", "config.toml"]));
    }
    candidates.push(path::join(&[&resolve_codex_home(engine_home_path, env), "config.toml"]));
    let (mut model, mut effort) = (None, None);
    for file in candidates {
        // A missing or unreadable config.toml says nothing.
        let Ok(text) = fs::read_text(&file).await else { continue };
        model = model.or_else(|| parse_top_level_toml_string(&text, "model"));
        effort = effort.or_else(|| parse_top_level_toml_string(&text, "model_reasoning_effort"));
        if model.is_some() && effort.is_some() {
            break;
        }
    }
    (model, effort)
}

/// A conversation/ticket's model and effort ride turn/start (thread-scoped; verified against
/// Codex CLI 0.165.0+ TurnStartParams). The shared app-server keeps the Bot's
/// `-c` defaults and is never restarted for an override.
pub(super) fn codex_turn_settings(configured: ModelSettings, requested: Option<&EngineOverride>) -> Res<ModelSettings> {
    let requested_model = requested.and_then(|requested| requested.model.as_deref()).filter(|model| !model.is_empty());
    let requested_effort = requested.and_then(|requested| requested.effort).map(Effort::as_str);
    let set = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
    // An unlisted model's max belongs only to this turn, never to the shared
    // app-server process or a different thread being restored in it.
    let target = requested_model.map(str::to_owned).or_else(|| configured.0.clone());
    if is_custom_codex_max(target.as_deref(), requested_effort.or(configured.1.as_deref())) {
        return Ok((target, Some("max".to_owned())));
    }
    if requested_model.is_none() && requested_effort.is_none() {
        return Ok((None, None));
    }
    let (model, effort) = resolve_engine_override(Engine::Codex, configured.clone(), requested)?;
    // turn/start cannot clear the child's configured effort for one thread.
    if let Some(configured) = set(&configured.1).filter(|configured| requested_effort.is_none() && effort.as_ref() != Some(configured)) {
        return Err(unsupported_engine_effort_error(Engine::Codex, &configured, model.as_deref()));
    }
    Ok((model.filter(|_| requested_model.is_some()), effort.filter(|_| requested_effort.is_some())))
}

/// The persona file, trimmed and bounded.
pub(crate) async fn load_instructions(file: &str) -> Option<String> {
    let content = fs::read_text(file).await.ok()?;
    let trimmed = trim(&content);
    if trimmed.is_empty() {
        return None;
    }
    if len16(trimmed) <= MAX_INSTRUCTIONS_CHARS {
        return Some(trimmed.to_owned());
    }
    Some(format!("{}\n\n[Instructions truncated at {MAX_INSTRUCTIONS_CHARS} characters]", head16(trimmed, MAX_INSTRUCTIONS_CHARS)))
}
