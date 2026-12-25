//! `src/runtime/pi-model-discovery.ts`
use std::rc::Rc;

use tb_engine_kit::env::{Env, Platform};
use tb_js::hash::sha256_hex;
use tb_js::json::stringify;
use tb_js::{Promise, Res, Value, fs, json, path, time};

use crate::cli_model_discovery::model_discovery_enabled;
use crate::config_text::non_empty;
use crate::model_choice::CatalogStatus;
use crate::model_discovery_cache::ModelDiscoveryCache;
use crate::model_sources::{RpcCatalogQuery, RpcCatalogReader};
use crate::pi_models::{PiModelChoice, encode_pi_model, parse_pi_models};
use tb_engine_kit::pi_executable::resolve_pi_executable;

#[derive(Clone, Debug, PartialEq)]
pub struct PiModelCatalog {
    pub status: CatalogStatus,
    pub models: Vec<PiModelChoice>,
    pub default_model: Option<String>,
}

thread_local!(static CACHE: ModelDiscoveryCache<Rc<PiModelCatalog>> = ModelDiscoveryCache::default());

fn unavailable() -> PiModelCatalog {
    PiModelCatalog { status: CatalogStatus::Unavailable, models: Vec::new(), default_model: None }
}

/// Native metadata only: no prompt, model switch, credentials readback, or
/// session file. Workspace participates in both discovery and the cache key.
/// `reread` skips a settled answer but still joins a read in progress.
pub fn discover_pi_models(query: &RpcCatalogReader, env: &Env, cwd: Option<&str>, reread: bool) -> Promise<Rc<PiModelCatalog>> {
    if !model_discovery_enabled(env) {
        return Promise::resolved(Rc::new(unavailable()));
    }
    let command = resolve_pi_executable(env, Platform::current());
    let key = catalog_key(&command, env, cwd);
    let (query, env, cwd) = (query.clone(), env.clone(), non_empty(cwd).map(str::to_owned));
    CACHE.with(Clone::clone).get(&key, reread, || async move { Ok(Rc::new(read_pi_catalog(query, command, env, cwd).await.unwrap_or_else(|_| unavailable()))) })
}

pub(crate) fn catalog_key(command: &str, env: &Env, cwd: Option<&str>) -> String {
    let variables: Vec<_> = env.iter().collect();
    sha256_hex(stringify(&json!([command, variables, cwd])))
}

async fn read_pi_catalog(query: RpcCatalogReader, command: String, env: Env, cwd: Option<String>) -> Res<PiModelCatalog> {
    // Never treat a shared temporary directory as a trusted Pi project. mkdtemp
    // creates an owner-only empty directory; an explicit workspace stays native.
    let (cwd, temporary) = match cwd {
        Some(cwd) => (cwd, None),
        None => {
            let directory = fs::mkdtemp(path::join(&[&path::tmp(), "tarobird-pi-catalog-"])).await?;
            (directory.clone(), Some(directory))
        }
    };
    let result = query(RpcCatalogQuery { command, extra_args: vec!["--no-mcp"], cwd, env }).await;
    if let Some(temporary) = temporary {
        remove_catalog_directory(temporary).await;
    }
    let result = result?;
    let models = parse_pi_models(result.models.as_array().map(Vec::as_slice).unwrap_or_default());
    let default_model = result.current.map(|(provider, model)| encode_pi_model(&provider, &model));
    Ok(PiModelCatalog {
        status: CatalogStatus::of(models.len()),
        default_model: default_model.filter(|default| models.iter().any(|model| model.id == *default)),
        models,
    })
}

const REMOVE_RETRY_MS: u64 = 250;
/// Longer than the catalog process can take to end: its close escalates to a kill within about eight seconds.
const REMOVE_RETRIES: usize = 48;

/// Remove the private directory a workspace-free read ran in. The catalog
/// process is closed in the background and may still be exiting; Windows does
/// not remove a directory that is some process's working directory (EBUSY,
/// EPERM). A removal that fails must not replace the catalog that was read, and
/// must not make its caller wait: it is tried again, for a bounded time, until
/// the process has gone.
async fn remove_catalog_directory(directory: String) {
    if fs::rm_all(&directory).await.is_ok() {
        return;
    }
    tb_js::promise::spawn(async move {
        for _ in 0..REMOVE_RETRIES {
            time::sleep(REMOVE_RETRY_MS).await;
            if fs::rm_all(&directory).await.is_ok() {
                return;
            }
        }
    });
}

impl PiModelCatalog {
    pub fn to_value(&self) -> Value {
        tb_js::obj! { "status": self.status.as_str(), "models": self.models, "defaultModel" ?: self.default_model.as_ref() }
    }
}
