//! `src/codex/deepseek-models.ts`
use std::collections::HashSet;

use tb_js::json::ValueExt;
use tb_js::string::{decode_uri_component, encode_uri_component, head16, len16, trim};
use tb_js::{JsError, Res, Value, obj, re};
use tb_protocol::config_file_schema::EFFORT_LEVELS;

use crate::model_choice::ModelChoice;
pub use crate::model_choice::{CatalogStatus, ModelIdentity};
use crate::pi_models::has_control;

#[derive(Clone, Debug, PartialEq)]
pub struct DeepSeekModelChoice {
    pub id: String,
    pub label: String,
    pub provider: String,
    pub model_id: String,
    /// `""` first, then known effort levels in their usual order.
    pub efforts: Vec<&'static str>,
}

impl DeepSeekModelChoice {
    pub fn to_value(&self) -> Value {
        obj! { "id": self.id, "provider": self.provider, "modelId": self.model_id, "label": self.label, "efforts": self.efforts }
    }
    /// The same model as a row of the picker.
    pub fn choice(&self) -> ModelChoice {
        ModelChoice {
            id: self.id.clone(),
            label: Some(self.label.clone()),
            provider: Some(self.provider.clone()),
            model_id: Some(self.model_id.clone()),
            efforts: self.efforts.clone(),
        }
    }
}

impl ModelIdentity for DeepSeekModelChoice {
    fn id(&self) -> &str {
        &self.id
    }
    fn provider(&self) -> Option<&str> {
        Some(&self.provider)
    }
    fn model_id(&self) -> Option<&str> {
        Some(&self.model_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeepSeekCatalogFailure {
    Timeout,
    ProviderFailure,
}

impl DeepSeekCatalogFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::ProviderFailure => "provider_failure",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeepSeekModelCatalog {
    pub status: CatalogStatus,
    pub models: Vec<DeepSeekModelChoice>,
    pub failure_reason: Option<DeepSeekCatalogFailure>,
    pub source_unavailable: bool,
    pub default_model: Option<String>,
    pub default_effort: Option<String>,
}

impl DeepSeekModelCatalog {
    pub fn unavailable(failure_reason: Option<DeepSeekCatalogFailure>) -> Self {
        Self { status: CatalogStatus::Unavailable, models: Vec::new(), failure_reason, source_unavailable: false, default_model: None, default_effort: None }
    }
}

const PREFIX: &str = "dsh-model:";

fn valid(text: &str) -> bool {
    !text.is_empty() && len16(text) <= 512 && !has_control(text)
}

/// Half a surrogate pair, which the original refuses, arrives here as a
/// replacement character.
fn identity(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| valid(text) && !text.contains('\u{fffd}'))
}

/// Ordinary provider/model paths retain their legacy spelling. Exceptional
/// opaque IDs use a namespace, so '/' in a provider never changes its identity.
pub fn encode_deep_seek_model(provider: &str, model_id: &str) -> Res<String> {
    if !valid(provider) || !valid(model_id) {
        return Err(JsError::new("model_id_invalid"));
    }
    let special = re!(r"[\s%]", "u");
    Ok(if !provider.contains('/') && !special.test(provider) && !special.test(model_id) && !provider.starts_with(PREFIX) {
        format!("{provider}/{model_id}")
    } else {
        format!("{PREFIX}{}/{}", encode_uri_component(provider), encode_uri_component(model_id))
    })
}

/// `(provider, model id)`
pub fn decode_deep_seek_model(value: &str) -> Option<(String, String)> {
    if value.is_empty() || len16(value) > 512 || re!(r"[\s\p{Cc}]", "u").test(value) {
        return None;
    }
    let encoded = value.strip_prefix(PREFIX);
    let (provider, model_id) = encoded.unwrap_or(value).split_once('/')?;
    if provider.is_empty() || model_id.is_empty() {
        return None;
    }
    if encoded.is_none() {
        return Some((provider.to_owned(), model_id.to_owned()));
    }
    let (provider, model_id) = (decode_uri_component(provider)?, decode_uri_component(model_id)?);
    (encode_deep_seek_model(&provider, &model_id).ok()? == value).then_some((provider, model_id))
}

/// Public DSH model catalog projection. Raw failures, credentials, API
/// parameter maps and arbitrary plugin fields never leave this boundary.
pub fn parse_deep_seek_model_catalog(value: &Value) -> DeepSeekModelCatalog {
    let lists = (value.arr_prop("groups"), value.arr_prop("failures"), value.arr_prop("routableProviders"));
    let (Some(groups), Some(failures), Some(routable)) = lists else { return DeepSeekModelCatalog::unavailable(None) };
    if groups.len() > 256 || failures.len() > 256 {
        return DeepSeekModelCatalog::unavailable(None);
    }
    let (mut models, mut seen, mut malformed) = (Vec::new(), HashSet::new(), false);
    for group in groups {
        let usable = identity(group.prop("id")).zip(group.arr_prop("models"));
        let Some((provider, entries)) = usable.filter(|(id, entries)| routable.iter().any(|item| item == *id) && entries.len() <= 4096) else {
            malformed = true;
            continue;
        };
        for model in entries {
            match model_choice(provider, model).filter(|choice| len16(&choice.id) <= 512 && !seen.contains(&choice.id) && models.len() < 4096) {
                None => malformed = true,
                Some(choice) => {
                    seen.insert(choice.id.clone());
                    models.push(choice);
                }
            }
        }
    }
    let selected = value.prop("default");
    let default_model = selected
        .and_then(|selected| identity(selected.prop("provider")).zip(identity(selected.prop("model"))))
        .and_then(|(provider, model)| encode_deep_seek_model(provider, model).ok());
    DeepSeekModelCatalog {
        status: if malformed || !failures.is_empty() { CatalogStatus::Unavailable } else { CatalogStatus::of(models.len()) },
        models,
        failure_reason: (!failures.is_empty()).then_some(DeepSeekCatalogFailure::ProviderFailure),
        source_unavailable: false,
        default_model,
        default_effort: selected.and_then(|selected| selected.str_prop("reasoningEffort")).map(str::to_owned),
    }
}

/// `None` marks the row as malformed.
fn model_choice(provider: &str, model: &Value) -> Option<DeepSeekModelChoice> {
    let model_id = identity(model.prop("id"))?;
    let id = encode_deep_seek_model(provider, model_id).ok()?;
    let levels: Vec<&str> = match model.prop("reasoning") {
        None => Vec::new(),
        Some(reasoning) => reasoning.arr_prop("efforts")?.iter().filter_map(|item| item.str_prop("id")).collect(),
    };
    let efforts = std::iter::once("").chain(EFFORT_LEVELS.into_iter().filter(|level| *level != "persistent" && levels.contains(level))).collect();
    let name = model.str_prop("name").filter(|name| !trim(name).is_empty() && !has_control(name));
    let label = name.map_or(model_id, |name| head16(trim(name), 160)).to_owned();
    Some(DeepSeekModelChoice { id, provider: provider.to_owned(), model_id: model_id.to_owned(), label, efforts })
}

/// Resolve a legacy bare ID only when the current catalog is unambiguous.
pub fn find_deep_seek_model<'a, T: ModelIdentity>(choices: &'a [T], value: &str) -> Option<&'a T> {
    if let Some(exact) = choices.iter().find(|choice| choice.id() == value) {
        return Some(exact);
    }
    let decoded = decode_deep_seek_model(value);
    if decoded.is_none() && value.starts_with(PREFIX) {
        return None;
    }
    let mut matches = choices.iter().filter(|choice| {
        !choice.id().is_empty()
            && match &decoded {
                Some((provider, model_id)) => choice.provider() == Some(provider) && choice.model_id() == Some(model_id),
                None => choice.model_id() == Some(value),
            }
    });
    matches.next().filter(|_| matches.next().is_none())
}

/// `models` as `ModelSettings["choices"]` rows.
pub fn choice_rows(models: &[DeepSeekModelChoice]) -> Vec<Value> {
    models.iter().map(DeepSeekModelChoice::to_value).collect()
}
