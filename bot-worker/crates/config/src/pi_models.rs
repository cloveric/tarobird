//! `src/codex/pi-models.ts`
use std::collections::{HashMap, HashSet};

use tb_js::json::ValueExt;
use tb_js::string::{decode_uri_component, encode_uri_component, head16, trim};
use tb_js::{Value, re};

pub use crate::model_choice::ModelChoice as PiModelChoice;

/// Pi identifies a model by both provider and model ID. Escape each identity
/// component, retaining readable model path separators and common suffixes.
pub fn encode_pi_model(provider: &str, model_id: &str) -> String {
    let model = encode_uri_component(model_id).replace("%2F", "/").replace("%3A", ":").replace("%5B", "[").replace("%5D", "]");
    format!("{}/{model}", encode_uri_component(provider))
}

/// `(provider, model id)`
pub fn decode_pi_model(value: &str) -> Option<(String, String)> {
    let (provider, model_id) = value.split_once('/')?;
    if provider.is_empty() || model_id.is_empty() || re!(r"[\s\p{Cc}]", "u").test(value) {
        return None;
    }
    let (provider, model_id) = (decode_uri_component(provider)?, decode_uri_component(model_id)?);
    let usable = !provider.is_empty() && !model_id.is_empty() && !has_control(&provider) && !has_control(&model_id);
    usable.then_some((provider, model_id))
}

/// `/\p{Cc}/u`
pub(crate) fn has_control(text: &str) -> bool {
    text.chars().any(char::is_control)
}

pub const PI_THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Mirrors Pi 1.5.2 getSupportedThinkingLevels. Reading metadata avoids
/// changing the session model just to discover its supported levels.
pub fn pi_thinking_levels(model: &Value) -> Vec<&'static str> {
    if model.bool_prop("reasoning") != Some(true) {
        return vec!["off"];
    }
    let map = model.obj_prop("thinkingLevelMap");
    let offered = |level: &&str| match map.and_then(|map| map.get(*level)) {
        Some(mapped) => !mapped.is_null(),
        None => !matches!(*level, "xhigh" | "max"),
    };
    PI_THINKING_LEVELS.into_iter().filter(offered).collect()
}

pub fn parse_pi_models(rows: &[Value]) -> Vec<PiModelChoice> {
    parse_pi_models_with(rows, pi_thinking_levels)
}

pub fn parse_pi_models_with(rows: &[Value], thinking_levels: impl Fn(&Value) -> Vec<&'static str>) -> Vec<PiModelChoice> {
    let (mut choices, mut names, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
    // An identity that is not well-formed text (half a surrogate pair) cannot be encoded, and arrives
    // here with a replacement character. One such row from a custom provider must not take the whole
    // catalog with it.
    let identity = |text: &&str| !text.is_empty() && !has_control(text) && !text.contains('\u{fffd}');
    for row in rows {
        let Some((provider, model_id)) = row.str_prop("provider").filter(identity).zip(row.str_prop("id").filter(identity)) else { continue };
        let id = encode_pi_model(provider, model_id);
        if id.len() > 512 || !seen.insert(id.clone()) {
            continue;
        }
        let name = row.str_prop("name").filter(|name| !trim(name).is_empty() && !has_control(name));
        names.push(name.map_or(model_id, |name| head16(trim(name), 160)));
        let mut efforts = vec![""];
        efforts.extend(thinking_levels(row));
        choices.push(PiModelChoice { id, label: None, provider: Some(provider.to_owned()), model_id: Some(model_id.to_owned()), efforts });
    }
    let label = |name: &str, choice: &PiModelChoice| format!("{name} · {}", choice.provider.as_deref().unwrap_or_default());
    let mut labels: HashMap<String, usize> = HashMap::new();
    for (name, choice) in names.iter().zip(&choices) {
        *labels.entry(label(name, choice)).or_default() += 1;
    }
    // Native catalogs can contain two distinct IDs with the same display name
    // on the same provider. Expose the ID only where the label is ambiguous.
    for (name, choice) in names.iter().zip(&mut choices) {
        let plain = label(name, choice);
        let shown = if labels[&plain] > 1 { label(&format!("{name} ({})", choice.model_id.as_deref().unwrap_or_default()), choice) } else { plain };
        choice.label = Some(shown);
    }
    choices
}
