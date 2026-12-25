//! `src/codex/custom-catalog-max.ts`: models of the user's own Codex catalog
//! that offer the effort `max`.
use std::collections::HashSet;

use tb_engine_api::Effort;
use tb_engine_kit::env::{Env, Platform};
use tb_engine_kit::model_capabilities::known_codex_model_supports_effort;
use tb_engine_kit::paths::HOST;
use tb_engine_kit::toml_text::parse_toml;
use tb_js::json::ValueExt;
use tb_js::string::{len16, trim};
use tb_js::{Res, bail, fs, re};
use tokio::io::AsyncReadExt;

use crate::cli_model_discovery::{DiscoveryEngine, discover_cli_models};
use crate::config::resolve_default_codex_executable;
use crate::config_text::non_empty;
use crate::files::open_to_read;
use tb_engine_kit::adapter_account_quota::{read_platform_env, resolve_platform_home};

pub fn is_custom_codex_max(model: Option<&str>, effort: Option<&str>) -> bool {
    effort == Some("max")
        && non_empty(model).is_some_and(|model| {
            len16(model) <= 128 && !re!(r"[\s\p{Cc}]", "u").test(model) && known_codex_model_supports_effort(Some(model), Effort::Max).is_none()
        })
}

/// Only the user's explicit catalog may extend the built-in table. Don't follow
/// arbitrary paths in project config, unused profiles or a downloaded cache.
async fn bounded_file(file: &str, limit: u64) -> Res<String> {
    let (mut handle, info) = open_to_read(file).await?;
    if !info.is_file() || info.len() == 0 || info.len() > limit {
        bail!("invalid_catalog_file");
    }
    let mut bytes = Vec::with_capacity(info.len() as usize + 1);
    (&mut handle).take(info.len() + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 != info.len() {
        bail!("catalog_changed");
    }
    Ok(String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
}

pub fn codex_user_config(env: &Env) -> String {
    let platform = Platform::current();
    let home = read_platform_env(env, "CODEX_HOME", platform).map(trim).filter(|home| !home.is_empty());
    let home = home.map_or_else(|| HOST.join(&[&resolve_platform_home(env, platform), ".codex"]), str::to_owned);
    HOST.join(&[&home, "config.toml"])
}

pub async fn codex_catalog_file(env: &Env) -> Option<String> {
    let source = codex_user_config(env);
    let config = parse_toml(&bounded_file(&source, 1024 * 1024).await.ok()?).ok()?;
    let file = config.get("model_catalog_json")?.as_str().filter(|file| !trim(file).is_empty())?;
    Some(HOST.resolve(&[&HOST.dirname(&source), file]))
}

pub async fn declared_codex_max_models(env: &Env) -> HashSet<String> {
    let mut allowed = HashSet::new();
    let Some(file) = codex_catalog_file(env).await else { return allowed };
    let catalog = match bounded_file(&file, 8 * 1024 * 1024).await.and_then(|text| tb_js::json::parse(&text)) {
        Ok(catalog) => catalog,
        Err(_) => return allowed,
    };
    let mut seen = HashSet::new();
    for row in catalog.arr_prop("models").map(Vec::as_slice).unwrap_or_default() {
        let Some(id) = row.str_prop("slug").filter(|id| is_custom_codex_max(Some(id), Some("max"))) else { continue };
        if !seen.insert(id.to_owned()) {
            allowed.remove(id);
            continue;
        }
        let levels = row.arr_prop("supported_reasoning_levels");
        if row.str_prop("visibility") == Some("list") && levels.is_some_and(|levels| levels.iter().any(|level| level.str_prop("effort") == Some("max"))) {
            allowed.insert(id.to_owned());
        }
    }
    allowed
}

/// The original takes `process.env` when `env` is left out.
pub async fn declares_codex_max(model: Option<&str>, effort: Option<&str>, env: Option<&Env>) -> bool {
    let Some(model) = model.filter(|_| is_custom_codex_max(model, effort)) else { return false };
    let models = match env {
        Some(env) => declared_codex_max_models(env).await,
        None => declared_codex_max_models(&Env::current()).await,
    };
    models.contains(model)
}

/// Before creation the default workspace may not exist yet. Only run a
/// probe inside a real absolute directory, never a relative user input.
pub async fn codex_catalog_cwd(cwd: Option<&str>) -> Option<String> {
    let cwd = non_empty(cwd).filter(|cwd| HOST.is_absolute(cwd))?;
    fs::stat(cwd).await.ok().filter(|info| info.is_dir).map(|_| cwd.to_owned())
}

/// Direct writes without a picker receipt require a fresh native answer.
pub async fn verify_custom_codex_max(model: Option<&str>, effort: Option<&str>, env: &Env, cwd: Option<&str>) -> bool {
    if !declares_codex_max(model, effort, Some(env)).await {
        return false;
    }
    let mut env = env.clone();
    env.set("CODEX_EXECUTABLE", resolve_default_codex_executable(&env));
    let catalog = discover_cli_models(DiscoveryEngine::Codex, &env, true, codex_catalog_cwd(cwd).await.as_deref()).await.ok().flatten();
    catalog.is_some_and(|catalog| catalog.models.iter().any(|row| Some(row.id.as_str()) == model && row.efforts.contains(&"max")))
}
