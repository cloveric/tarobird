//! `src/client-protocol/antigravity-presets.ts`
use tb_engine_api::Effort;
use tb_js::re;

const PRESET_LEVELS: [Effort; 6] = [Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh, Effort::Max, Effort::Ultra];

/// Family and effort of a preset such as `gemini-3-pro-high`.
pub fn antigravity_preset(model: &str) -> Option<(&str, Effort)> {
    let found = re!(r"^(.+)-(low|medium|high|xhigh|max|ultra)$").exec(model)?;
    Some((found.get(1)?, Effort::from_name(found.at(2))?))
}

pub fn antigravity_family(model: &str) -> &str {
    antigravity_preset(model).map_or(model, |(family, _)| family)
}

/// One entry of a model catalog. An empty effort means "follow the default".
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub id: String,
    pub efforts: Vec<String>,
}

/// Include only concrete presets advertised for this family by the current catalog.
pub fn antigravity_presets(choices: &[Choice], model: &str) -> Vec<(String, Effort)> {
    if model.is_empty() {
        return Vec::new();
    }
    let selected = antigravity_preset(model);
    let exact = choices.iter().find(|choice| choice.id == model);
    if selected.is_none() && exact.is_some_and(|choice| choice.efforts.iter().all(String::is_empty)) {
        return Vec::new();
    }
    let family = selected.map_or(model, |(family, _)| family);
    let presets = PRESET_LEVELS.iter().map(|effort| (format!("{family}-{effort}"), *effort));
    presets.filter(|(id, effort)| choices.iter().any(|choice| choice.id == *id && choice.efforts.iter().any(|known| known == effort.as_str()))).collect()
}
