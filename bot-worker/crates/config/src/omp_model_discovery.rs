//! `src/runtime/omp-model-discovery.ts`
use std::collections::HashMap;
use std::rc::Rc;

use tb_engine_kit::engine_process::{executable_signature, file_signature};
use tb_engine_kit::env::{Env, Platform};
use tb_js::json::ValueExt;
use tb_js::object_order::entries;
use tb_js::string::trim;
use tb_js::{Promise, Res, Value, bail, fs, json, path};

use crate::cli_model_discovery::model_discovery_enabled;
use crate::config_text::non_empty;
use crate::model_choice::CatalogStatus;
use crate::model_discovery_cache::ModelDiscoveryCache;
use crate::model_sources::{RpcCatalogAnswer, RpcCatalogQuery, RpcCatalogReader};
use crate::pi_model_discovery::catalog_key;
use crate::pi_models::{PI_THINKING_LEVELS, PiModelChoice, encode_pi_model, parse_pi_models_with};
use tb_engine_kit::omp_executable::{omp_state_files, resolve_omp_executable};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OmpModelSpeedMetadata {
    pub service_tiers: Option<Vec<String>>,
    /// Empty when the program named no cost.
    pub service_tier_cost: Vec<(String, f64)>,
}

/// Session state flags; a flag the program did not send is `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OmpDefaultState {
    pub fast_mode_supported: Option<bool>,
    pub fast_mode_enabled: Option<bool>,
    pub fast_mode_active: Option<bool>,
    pub slow_mode_supported: Option<bool>,
    pub slow_mode_enabled: Option<bool>,
    pub slow_mode_scope: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OmpModelCatalog {
    pub status: CatalogStatus,
    pub models: Vec<PiModelChoice>,
    pub default_model: Option<String>,
    /// Per encoded model id speed metadata (`serviceTiers` and `serviceTierCost`) from OMP 19.4.1+.
    pub speed_by_model: HashMap<String, OmpModelSpeedMetadata>,
    /// Initial session state flags observed from OMP `get_state` for the default model.
    pub default_state: Option<OmpDefaultState>,
}

thread_local!(static CACHE: ModelDiscoveryCache<Rc<OmpModelCatalog>> = ModelDiscoveryCache::default());

fn unavailable() -> OmpModelCatalog {
    OmpModelCatalog { status: CatalogStatus::Unavailable, models: Vec::new(), default_model: None, speed_by_model: HashMap::new(), default_state: None }
}

/// How long an answer holds for a model it lists, and for one it does not.
const KNOWN_MODEL_MS: i64 = 24 * 60 * 60_000;
const UNKNOWN_MODEL_MS: i64 = 5 * 60_000;

/// Each read starts an omp process that works for seconds. A caller that only
/// wants to know about one `model` ("" for omp's default) gets the earlier
/// answer, as long as omp and its files are the same.
pub fn discover_omp_models(query: &RpcCatalogReader, env: &Env, cwd: Option<&str>, reread: bool, model: Option<&str>) -> Promise<Rc<OmpModelCatalog>> {
    if !model_discovery_enabled(env) {
        return Promise::resolved(Rc::new(unavailable()));
    }
    let command = resolve_omp_executable(env, Platform::current());
    let files: Vec<Value> = omp_state_files(env, &path::home(), cwd).iter().map(|file| file_signature(file)).collect();
    let key = format!("{} {}", catalog_key(&command, env, cwd), json!([executable_signature(&command, env), files]));
    let (query, env, cwd) = (query.clone(), env.clone(), non_empty(cwd).map(str::to_owned));
    CACHE.with(Clone::clone).get_kept(
        &key,
        reread,
        || async move { Ok(Rc::new(read_omp_catalog(query, command, env, cwd).await.unwrap_or_else(|_| unavailable()))) },
        |catalog, age| {
            let Some(model) = model.filter(|_| catalog.status == CatalogStatus::Ready) else { return false };
            let wanted = non_empty(Some(model)).or(catalog.default_model.as_deref());
            let known = catalog.models.iter().any(|listed| Some(&*listed.id) == wanted);
            age < if known { KNOWN_MODEL_MS } else { UNKNOWN_MODEL_MS }
        },
    )
}

async fn read_omp_catalog(query: RpcCatalogReader, command: String, env: Env, cwd: Option<String>) -> Res<OmpModelCatalog> {
    let (cwd, temporary) = match cwd {
        Some(cwd) => (cwd, None),
        None => {
            let directory = fs::mkdtemp(path::join(&[&path::tmp(), "tarobird-omp-catalog-"])).await?;
            (directory.clone(), Some(directory))
        }
    };
    let result = query(RpcCatalogQuery { command, extra_args: Vec::new(), cwd, env }).await;
    if let Some(temporary) = temporary {
        let _ = fs::rm_all(&temporary).await;
    }
    omp_catalog(&result?)
}

fn thinking_levels(model: &Value) -> Vec<&'static str> {
    // Mandatory thinking normalizes off to the lowest effort unless the provider
    // can suppress it. Older catalogs omit these flags and still support off.
    let thinking = model.prop("thinking");
    let flag = |name: &str| thinking.and_then(|thinking| thinking.bool_prop(name)) == Some(true);
    let can_disable = !flag("requiresEffort") || flag("suppressWhenOff");
    let efforts = thinking.and_then(|thinking| thinking.arr_prop("efforts")).filter(|_| model.bool_prop("reasoning") == Some(true));
    let offered = |level: &&str| if *level == "off" { can_disable } else { efforts.is_some_and(|efforts| efforts.iter().any(|effort| effort == *level)) };
    PI_THINKING_LEVELS.into_iter().filter(offered).collect()
}

fn speed_metadata(model: &Value) -> Option<OmpModelSpeedMetadata> {
    let name = |text: &str| trim(text).to_lowercase();
    let service_tiers = model.arr_prop("serviceTiers").map(|tiers| tiers.iter().filter_map(Value::as_str).map(name).filter(|tier| !tier.is_empty()).collect());
    let mut service_tier_cost: Vec<(String, f64)> = Vec::new();
    for (tier, cost) in model.obj_prop("serviceTierCost").map(entries).unwrap_or_default() {
        let Some(cost) = cost.as_f64().filter(|cost| *cost > 0.0) else { continue };
        let tier = name(tier);
        match service_tier_cost.iter_mut().find(|(known, _)| *known == tier) {
            Some(known) => known.1 = cost,
            None => service_tier_cost.push((tier, cost)),
        }
    }
    (service_tiers.is_some() || !service_tier_cost.is_empty()).then_some(OmpModelSpeedMetadata { service_tiers, service_tier_cost })
}

fn omp_catalog(result: &RpcCatalogAnswer) -> Res<OmpModelCatalog> {
    let rows: &[Value] = match &result.models {
        Value::Array(rows) => rows,
        Value::Null => &[],
        _ => bail!("models are not a list"),
    };
    let models = parse_pi_models_with(rows, thinking_levels);
    let mut speed_by_model = HashMap::new();
    for row in rows {
        if let Some((provider, id)) = row.str_prop("provider").zip(row.str_prop("id"))
            && let Some(speed) = speed_metadata(row)
        {
            speed_by_model.insert(encode_pi_model(provider, id), speed);
        }
    }
    let current = result.current.as_ref().map(|(provider, model)| encode_pi_model(provider, model));
    let default_model = current.filter(|current| models.iter().any(|model| model.id == *current));
    let default_state = result.state.as_ref().filter(|_| default_model.is_some()).map(|state| OmpDefaultState {
        fast_mode_supported: state.bool_prop("fastModeSupported"),
        fast_mode_enabled: state.bool_prop("fastModeEnabled"),
        fast_mode_active: state.bool_prop("fastModeActive"),
        slow_mode_supported: state.bool_prop("slowModeSupported"),
        slow_mode_enabled: state.bool_prop("slowModeEnabled"),
        slow_mode_scope: state.str_prop("slowModeScope").map(str::to_owned),
    });
    Ok(OmpModelCatalog {
        status: CatalogStatus::of(models.len()),
        models,
        default_model,
        speed_by_model,
        default_state: default_state.filter(|state| *state != OmpDefaultState::default()),
    })
}
