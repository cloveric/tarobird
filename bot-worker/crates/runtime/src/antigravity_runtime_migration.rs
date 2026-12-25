//! `src/gateway/antigravity-runtime-migration.ts`: moves an ordinary
//! Antigravity Bot from the old print runtime to ACP.
use async_trait::async_trait;
use tb_engine_kit::Env;
use tb_js::{JsError, Map, Res, Value, fs, json, path, warn};
use tb_protocol::approval_mode::{ApprovalMode, normalize_approval_mode, resolve_approval_mode_for_engine};
use tb_protocol::bots::create_bot_schema;

use tb_config::instance_config::{ReadOptions, read_validated_config_file, update_instance_config};

/// What the migration asks the Antigravity adapter
/// (`antigravity-acp-support.ts` and `antigravity-acp-adapter.ts`).
#[async_trait(?Send)]
pub trait AntigravityProbes {
    fn resolve_antigravity_executable(&self, env: &Env) -> String;
    /// `supported`, `timed_out`, `unavailable` or `unsupported`.
    async fn probe_antigravity_acp_version(&self, executable: &str, env: &Env) -> &'static str;
    /// `supported`, or why a saved session cannot be resumed.
    async fn probe_antigravity_acp_resume(&self, executable: &str, env: &Env, mode: ApprovalMode) -> &'static str;
}

const SUPPORTED: &str = "supported";
const CONFIG_CHANGED: &str = "AntigravityRuntimeConfigChanged";

fn eligible_approval(config: &Map<String, Value>) -> Option<ApprovalMode> {
    if config.get("engine").and_then(Value::as_str) != Some("antigravity") || config.contains_key("role") || config.contains_key("antigravityRuntime") {
        return None;
    }
    let mode = config.get("approvalMode");
    if mode.is_some() {
        normalize_approval_mode(mode)?;
    }
    Some(resolve_approval_mode_for_engine("antigravity", mode, false))
}

/// Worker roles exist in the immutable managed specification and may be
/// absent from config.json. Only a positively identified ordinary Bot moves.
async fn is_ordinary_managed_bot(state_dir: &str) -> bool {
    let Ok(raw) = fs::read_text(path::join(&[state_dir, "managed-bot-spec.json"])).await else { return false };
    let spec = json::parse(&raw).ok().and_then(|value| create_bot_schema().ok(&value));
    spec.is_some_and(|spec| spec.get("role").is_none())
}

/// The caller owns the Gateway instance lock and has not started taking work.
pub async fn migrate_managed_legacy_antigravity_runtime(state_dir: &str, env: &Env, probes: &dyn AntigravityProbes) -> Res {
    let options = ReadOptions { for_execution: true, ..ReadOptions::default() };
    let Ok(config) = read_validated_config_file(&path::join(&[state_dir, "config.json"]), options).await else { return Ok(()) };
    let Some(approval) = eligible_approval(&config) else { return Ok(()) };
    if !is_ordinary_managed_bot(state_dir).await {
        return Ok(());
    }
    let executable = probes.resolve_antigravity_executable(env);
    let version = probes.probe_antigravity_acp_version(&executable, env).await;
    if version != SUPPORTED {
        warn!("antigravity_runtime_migration_deferred version_{version}");
        return Ok(());
    }
    let mode = if approval == ApprovalMode::Normal { ApprovalMode::FullAuto } else { approval };
    let resume = probes.probe_antigravity_acp_resume(&executable, env, mode).await;
    if resume != SUPPORTED {
        warn!("antigravity_runtime_migration_deferred acp_{resume}");
        return Ok(());
    }
    let changed = update_instance_config(state_dir, move |current| {
        // Keep an operator's explicit runtime or permission change made while
        // probing. Fail before update_instance_config writes any bytes.
        if eligible_approval(current) != Some(approval) {
            return Err(JsError::class(&[CONFIG_CHANGED], "antigravity_runtime_config_changed"));
        }
        current.insert("antigravityRuntime".to_owned(), "acp".into());
        if approval == ApprovalMode::Normal {
            current.insert("antigravityAcpLegacyTurnApproval".to_owned(), true.into());
        }
        Ok(())
    });
    match changed.await {
        Err(error) if error.is(CONFIG_CHANGED) => Ok(()),
        other => other,
    }
}

#[cfg(test)]
#[path = "antigravity_runtime_migration_tests.rs"]
mod tests;
