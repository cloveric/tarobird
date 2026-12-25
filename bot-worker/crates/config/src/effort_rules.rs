//! The part of `src/state/instance-config.ts` that says which reasoning
//! efforts an engine and a model take.
use tb_engine_api::{Effort, Engine, EngineOverride};
use tb_engine_kit::model_capabilities::{is_extended_codex_effort, known_codex_model_supports_effort};
use tb_engine_kit::opencode_models::OPENCODE_EFFORT_LEVELS;
use tb_js::string::trim;
use tb_js::{JsError, Res, re};

use crate::config_text::non_empty;

pub const CLAUDE_MODEL_CHOICES: [&str; 5] = ["opus", "claude-opus-5-5[1m]", "fable", "sonnet", "haiku"];
pub const DEFAULT_CLAUDE_MODEL: &str = CLAUDE_MODEL_CHOICES[0];
pub const DEFAULT_CLAUDE_EFFORT: Effort = Effort::Xhigh;
pub const DEFAULT_CODEX_EFFORT: Effort = Effort::Xhigh;
pub const KIMI_EFFORT_LEVELS: [Effort; 3] = [Effort::Low, Effort::High, Effort::Max];
pub const ANTIGRAVITY_EFFORT_LEVELS: [Effort; 5] = [Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh, Effort::Max];
/// DSH reasoning levels are model-owned. This is the shared protocol vocabulary,
/// not a model capability list; catalog/settings and the native adapter validate
/// the exact route. Empty means default, while off is an explicit native choice.
/// DSH does not advertise the persistent mode.
pub const DEEPSEEK_EFFORT_LEVELS: [Effort; 8] =
    [Effort::Off, Effort::Minimal, Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh, Effort::Max, Effort::Ultra];

/// `getEngineEffortValidationError`: why this engine does not take the effort.
pub fn engine_effort_validation_error(engine: Engine, effort: Option<Effort>, model: Option<&str>) -> Option<&'static str> {
    validation_error(engine, effort?.as_str(), model)
}

/// The same for a text that may be no effort at all, as the original also
/// answers for a value read from another program's settings.
fn validation_error(engine: Engine, effort: &str, model: Option<&str>) -> Option<&'static str> {
    let known = Effort::from_name(effort);
    let among = |levels: &[Effort]| known.is_some_and(|effort| levels.contains(&effort));
    let is_mode = matches!(known, Some(Effort::Ultra | Effort::Persistent));
    match engine {
        Engine::Deepseek => return (!among(&DEEPSEEK_EFFORT_LEVELS)).then_some("Unknown DeepSeek Harness effort"),
        Engine::Pi => return is_mode.then_some("Pi thinking supports off, minimal, low, medium, high, xhigh, or max"),
        Engine::Omp => return is_mode.then_some("omp thinking supports off, minimal, low, medium, high, xhigh, or max"),
        // The per-model check is dynamic: the picker and the ACP worker use the selected model's options.
        Engine::Opencode => return (!OPENCODE_EFFORT_LEVELS.contains(&effort)).then_some("Unknown OpenCode effort"),
        _ => {}
    }
    if matches!(known, Some(Effort::Off | Effort::Minimal)) {
        return Some("This engine does not support Pi thinking levels");
    }
    match engine {
        Engine::Codex => {
            let supported =
                known.is_none_or(|effort| !is_extended_codex_effort(Some(effort)) || known_codex_model_supports_effort(model, effort) == Some(true));
            (!supported).then_some("The selected Codex model does not support this effort")
        }
        Engine::Claude if is_mode => Some("Claude effort supports only low, medium, high, xhigh, or max"),
        // Official Claude model capability matrix: legacy models (3.x, Haiku 4.x,
        // Sonnet 4.0/4.5, Opus 4.0) do not support the CLI's effort levels. Aliases
        // (`opus`, `sonnet`, `haiku`) follow the installed CLI model (e.g. Haiku 5.5
        // in Claude Code 2.1.341+ supports low/medium/high/xhigh/max).
        Engine::Claude => {
            let name = re!(r"\[1m\]$").replace(&non_empty(model)?.to_lowercase(), "").replace('.', "-");
            if re!(r"haiku-[34](?:$|[^0-9])|(?:^|[-/])3(?:-\d+)?-haiku|sonnet-4-[05]|opus-4(?:-0)?(?:-20|$)|sonnet-3|opus-3").test(&name) {
                Some("This Claude model does not support effort")
            } else if known == Some(Effort::Xhigh) && re!("(?:opus|sonnet)-4-6").test(&name) {
                Some("This Claude model does not support xhigh")
            } else {
                (matches!(known, Some(Effort::Xhigh | Effort::Max)) && name.contains("opus-4-5"))
                    .then_some("This Claude model supports only low, medium, or high")
            }
        }
        Engine::Kimi => (!among(&KIMI_EFFORT_LEVELS)).then_some("Kimi effort supports only low, high, or max"),
        Engine::Antigravity => (!among(&ANTIGRAVITY_EFFORT_LEVELS)).then_some("Antigravity effort supports only low, medium, high, xhigh, or max"),
        _ => None,
    }
}

/// Phrased like a provider mismatch so Core reports it as engine-settings.
pub fn unsupported_engine_effort_error(engine: Engine, effort: &str, model: Option<&str>) -> JsError {
    let offered = |level: &&Effort| level.as_str() != effort && engine_effort_validation_error(engine, Some(**level), model).is_none();
    let available: Vec<&str> = Effort::ALL.iter().filter(offered).map(|level| level.as_str()).collect();
    let name = non_empty(model).map_or_else(|| format!("{engine}-default"), str::to_owned);
    let name = re!(r"\[1m\]$", "i").replace(&name, "");
    JsError::new(if available.is_empty() {
        format!("Invalid model selection: {name} does not support effort")
    } else {
        format!("Invalid model selection: {name} has no \"{effort}\" effort (available: {})", available.join(", "))
    })
}

/// Overrides the Bot's configured `(model, effort)` field by field. An
/// unsupported requested effort fails the turn; an inherited Bot effort that
/// the requested model does not support is dropped, as config sanitizing does.
pub fn resolve_engine_override(
    engine: Engine,
    configured: (Option<String>, Option<String>),
    requested: Option<&EngineOverride>,
) -> Res<(Option<String>, Option<String>)> {
    let requested_model = requested.and_then(|requested| non_empty(requested.model.as_deref()));
    let requested_effort = requested.and_then(|requested| requested.effort);
    if requested_model.is_none() && requested_effort.is_none() {
        return Ok(configured);
    }
    let model = requested_model.map(str::to_owned).or(configured.0);
    if let Some(effort) = requested_effort {
        return match engine_effort_validation_error(engine, Some(effort), model.as_deref()) {
            Some(_) => Err(unsupported_engine_effort_error(engine, effort.as_str(), model.as_deref())),
            None => Ok((model, Some(effort.as_str().to_owned()))),
        };
    }
    let effort = configured.1.filter(|effort| !effort.is_empty() && validation_error(engine, effort, model.as_deref()).is_none());
    Ok((model, effort))
}

pub fn normalize_model_command_input(engine: Option<Engine>, model: &str) -> String {
    let trimmed = trim(model);
    let spaced = if engine == Some(Engine::Claude) { re!(r"^(\S+)\s+\[1m\]$", "i").exec(trimmed) } else { None };
    spaced.map_or_else(|| trimmed.to_owned(), |spaced| format!("{}[1m]", spaced.at(1)))
}
