//! What the running CLI says about models.
use std::rc::Rc;

use tb_engine_api::{Effort, Engine};
use tb_js::json::ValueExt;
use tb_js::{Res, Value, bail, json, time};

use super::readers::{ModelSettings, read_codex_config_toml_defaults, trimmed};
use super::rpc::RequestOptions;
use super::{CodexAppServerAdapter, ListedModel};
use tb_config::cli_model_discovery::{CodexModelPages, model_discovery_enabled};
use tb_config::custom_catalog_max::{declares_codex_max, is_custom_codex_max};
use tb_config::instance_config::engine_effort_validation_error;

const MODEL_LIST_LIMIT_MS: i64 = 4_000;
const MODEL_DEFAULTS_TIMEOUT_MS: u64 = 5_000;

fn listed_models(result: &Value) -> Vec<ListedModel> {
    let entries = result.arr_prop("data").map(Vec::as_slice).unwrap_or_default();
    entries
        .iter()
        .filter_map(|entry| {
            Some(ListedModel {
                id: trimmed(entry, "id").or_else(|| trimmed(entry, "model"))?,
                is_default: entry.bool_prop("isDefault") == Some(true),
                default_reasoning_effort: trimmed(entry, "defaultReasoningEffort"),
            })
        })
        .collect()
}

impl CodexAppServerAdapter {
    /// Check the actual running CLI, including resumed threads. Reuse its
    /// connection rather than launching a second app-server for every turn.
    pub(super) async fn supports_custom_max(&self, model: &str) -> Res<bool> {
        if !model_discovery_enabled(&self.child_env) || !declares_codex_max(Some(model), Some("max"), Some(&self.child_env)).await {
            return Ok(false);
        }
        let mut pages = CodexModelPages::default();
        let deadline = time::now_ms() + MODEL_LIST_LIMIT_MS;
        loop {
            let left = deadline - time::now_ms();
            if left <= 0 {
                bail!("model_list_incomplete");
            }
            let page = self.request("model/list", pages.params(), RequestOptions::within(left as u64).non_blocking()).await?;
            if let Some(found) = pages.accept(&page)? {
                return Ok(found.models.iter().any(|row| row.id == model && row.efforts.contains(&"max")));
            }
        }
    }

    pub(super) async fn resolve_native_codex_defaults(&self, cwd: &str, effective_model: Option<&str>) -> Res<ModelSettings> {
        let (mut model, mut effort) = read_codex_config_toml_defaults(cwd, self.engine_home_path.as_deref(), &self.child_env).await;
        let effective_model = effective_model.filter(|model| !model.is_empty());
        if let (Some(wanted), Some(effective)) = (&effort, effective_model) {
            // A level this program does not know is Codex's own business.
            let refused = Effort::from_name(wanted).is_some_and(|known| engine_effort_validation_error(Engine::Codex, Some(known), Some(effective)).is_some());
            if refused && !(is_custom_codex_max(Some(effective), Some(wanted)) && self.supports_custom_max(effective).await?) {
                effort = None;
            }
        }
        if model.is_none() || effort.is_none() {
            let cached = self.cached_model_list.borrow().clone();
            let list = match cached {
                Some(list) => list,
                None => {
                    let options = RequestOptions::within(MODEL_DEFAULTS_TIMEOUT_MS).non_blocking();
                    let answer = self.request("model/list", json!({ "limit": 100 }), options).await;
                    let list = Rc::new(answer.map(|answer| listed_models(&answer)).unwrap_or_default());
                    *self.cached_model_list.borrow_mut() = Some(list.clone());
                    list
                }
            };
            let default = list.iter().find(|item| item.is_default);
            model = model.or_else(|| default.map(|item| item.id.clone()));
            if effort.is_none() {
                let target = effective_model.or(model.as_deref());
                let own = target.and_then(|target| list.iter().find(|item| item.id == target));
                let own = own.and_then(|item| item.default_reasoning_effort.clone());
                effort = own.or_else(|| default.and_then(|item| item.default_reasoning_effort.clone()));
            }
        }
        Ok((model, effort))
    }
}
