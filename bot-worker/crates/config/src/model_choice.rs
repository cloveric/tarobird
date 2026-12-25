//! One row of `ModelSettings["choices"]`: a model as a picker shows it.
use serde::Serialize;
use tb_js::Value;
use tb_js::json::ValueExt;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelChoice {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// `""` is the model's own default, and always the first one.
    pub efforts: Vec<&'static str>,
}

impl ModelChoice {
    pub fn new(id: impl Into<String>, efforts: Vec<&'static str>) -> Self {
        Self { id: id.into(), efforts, ..Self::default() }
    }
    /// Whether the row names a provider and a model of its own.
    pub(crate) fn is_routed(&self) -> bool {
        [&self.provider, &self.model_id].into_iter().all(|part| part.as_ref().is_some_and(|part| !part.is_empty()))
    }
    /// A row that came as JSON; efforts nobody knows are left out.
    pub fn from_value(row: &Value) -> Self {
        let text = |key: &str| row.str_prop(key).map(str::to_owned);
        let known = |effort: &Value| match effort.as_str()? {
            "" => Some(""),
            name => tb_engine_api::Effort::from_name(name).map(|effort| effort.as_str()),
        };
        Self {
            id: text("id").unwrap_or_default(),
            label: text("label"),
            provider: text("provider"),
            model_id: text("modelId"),
            efforts: row.arr_prop("efforts").map(|efforts| efforts.iter().filter_map(known).collect()).unwrap_or_default(),
        }
    }
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

/// What finding a model in a list needs to know about one row.
pub trait ModelIdentity {
    fn id(&self) -> &str;
    fn provider(&self) -> Option<&str>;
    fn model_id(&self) -> Option<&str>;
}

impl ModelIdentity for ModelChoice {
    fn id(&self) -> &str {
        &self.id
    }
    fn provider(&self) -> Option<&str> {
        self.provider.as_deref()
    }
    fn model_id(&self) -> Option<&str> {
        self.model_id.as_deref()
    }
}

/// A row that came as JSON.
impl ModelIdentity for Value {
    fn id(&self) -> &str {
        self.str_prop("id").unwrap_or_default()
    }
    fn provider(&self) -> Option<&str> {
        self.str_prop("provider")
    }
    fn model_id(&self) -> Option<&str> {
        self.str_prop("modelId")
    }
}

/// Whether an engine could say which models it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogStatus {
    Ready,
    NoModels,
    Unavailable,
}

impl CatalogStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::NoModels => "no-models",
            Self::Unavailable => "unavailable",
        }
    }
    /// The status of a list that was read.
    pub fn of(models: usize) -> Self {
        if models > 0 { Self::Ready } else { Self::NoModels }
    }
}
