//! `src/runtime/deepseek-source-settings.ts`
use tb_config::deepseek_config_source::{DEEPSEEK_DESKTOP_SOURCE_UNAVAILABLE, DeepSeekConfigSource, resolve_deep_seek_config_home};
use tb_config::instance_config::update_instance_config;
use tb_engine_kit::Env;
use tb_js::json::{Map, Value, ValueExt, parse, stringify};
use tb_js::{JsError, Res, bail, fs, hash, json, path};
use tb_protocol::bots::{deepseek_source_error_schema, deepseek_source_patch_schema};
use tb_protocol::config_file_schema::config_file_schema;

#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    source: DeepSeekConfigSource,
    revision: String,
}

/// The source in a configuration that must be whole.
fn snapshot(raw: Option<&Value>) -> Res<Snapshot> {
    let config = config_file_schema().safe_parse(raw).ok().flatten();
    let Some(config) = config else { bail!("deepseek_source_config_unreadable") };
    if config.str_prop("engine") != Some("deepseek") {
        bail!("deepseek_source_wrong_engine");
    }
    let source = DeepSeekConfigSource::from_config(config.prop("deepseekConfigSource")).unwrap_or_default();
    let revision = config.prop("_deepseekSourceRevision").cloned().unwrap_or_default();
    Ok(Snapshot { source, revision: hash::sha256_hex(stringify(&json!([source.as_str(), revision]))) })
}

/// Both managed and separately run Gateways persist the same Bot-level setting.
/// The original's `beforeWrite` is only given by the Hub.
pub async fn deepseek_source_settings(state_dir: &str, env: &Env, patch: Option<&Value>) -> Res<Value> {
    match read_or_change(state_dir, env, patch).await {
        Ok(settings) => Ok(json!({ "ok": true, "settings": settings })),
        Err(error) if deepseek_source_error_schema().accepts(&Value::from(error.message())) => Ok(json!({ "ok": false, "error": error.message() })),
        Err(error) => Err(error),
    }
}

async fn read_or_change(state_dir: &str, env: &Env, patch: Option<&Value>) -> Res<Value> {
    let raw = fs::read_text(path::join(&[state_dir, "config.json"])).await.and_then(|text| parse(&text)).ok();
    let mut current = snapshot(raw.as_ref())?;
    let input = patch.map(|patch| deepseek_source_patch_schema().parse(patch)).transpose()?;
    let conflict = || JsError::new("deepseek_source_conflict");
    if input.as_ref().is_some_and(|input| input.str_prop("revision") != Some(&current.revision)) {
        return Err(conflict());
    }
    let selected = input.as_ref().map_or(current.source, |input| DeepSeekConfigSource::from_config(input.prop("source")).unwrap_or_default());
    let available = match resolve_deep_seek_config_home(env, selected).await {
        Ok(_) if selected == DeepSeekConfigSource::Desktop => true,
        Ok(home) => fs::stat(path::join(&[&home, "profiles"])).await.is_ok_and(|info| info.is_dir),
        Err(_) => false,
    };
    if input.is_some() && selected != current.source {
        if !available {
            bail!("{}", if selected == DeepSeekConfigSource::Desktop { DEEPSEEK_DESKTOP_SOURCE_UNAVAILABLE } else { "deepseek_web_source_unavailable" });
        }
        let revision = current.revision;
        let change = move |latest: &mut Map<String, Value>| {
            let as_value = |config: &Map<String, Value>| Value::Object(config.clone());
            if snapshot(Some(&as_value(latest)))?.revision != revision {
                return Err(conflict());
            }
            latest.insert("deepseekConfigSource".into(), selected.as_str().into());
            // Preferences belong to the old catalog. Follow the new source's defaults.
            latest.shift_remove("model");
            latest.shift_remove("effort");
            let change = Value::from(hash::uuid());
            latest.insert("_deepseekSourceRevision".into(), change.clone());
            latest.insert("_clientEffortRevision".into(), change);
            snapshot(Some(&as_value(latest)))
        };
        current = update_instance_config(state_dir, change).await?;
    }
    Ok(json!({ "source": current.source.as_str(), "revision": current.revision, "available": available }))
}
