//! `src/runtime/speed-settings.ts`
use std::rc::Rc;
use std::time::Duration;

use tb_engine_api::{Engine, ObservedSpeed, SettingsCancellation, SpeedFailure, SpeedTier};
use tb_engine_kit::Env;
use tb_engine_kit::user_defaults::load_codex_user_defaults;
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::{JsError, Promise, Res, Value, bail, obj};
use tb_protocol::speed::{normalize_codex_service_tier, normalize_omp_service_tier, speed_error_schema, speed_patch_schema, supports_native_speed_engine};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};

use crate::cli_model_discovery::{DiscoveryEngine, discover_cli_models};
use crate::files::now_ms;
use crate::instance_config::{ConfigFile, config_path};
use crate::model_sources::ModelSources;
use crate::omp_model_discovery::discover_omp_models;
use crate::settings::{ActiveTurns, answer, engine_name, put_nonce, read_config, revision, text, workspace};
use crate::settings_write::{assert_settings_write_active, write_settings_json_atomically};
use crate::speed_snapshot::{Input, Snapshot, claude_snapshot, codex_snapshot, omp_snapshot};

const SPEED_OBSERVATION_MS: i64 = 4_000;
const UNREADABLE: &str = "speed_config_unreadable";
const SESSION_UNAVAILABLE: &str = "speed_session_unavailable";

pub type GetSpeed = Rc<dyn Fn() -> LocalFuture<'static, Res<Option<ObservedSpeed>>>>;
/// The tier, the caller's cancellation, and the model the tier was chosen for.
pub type ApplySpeed = Rc<dyn Fn(SpeedTier, Option<SettingsCancellation>, Option<String>) -> LocalFuture<'static, Res<Result<ObservedSpeed, SpeedFailure>>>>;

/// The conversation's running engine; `None` where the adapter cannot do it.
#[derive(Clone, Default)]
pub struct SpeedSessionBridge {
    pub get_speed_state: Option<GetSpeed>,
    // OMP's session setter owns its own persistence and cancellation.
    pub set_speed_state: Option<ApplySpeed>,
    // Bot-wide updates are applied only after the config file commit.
    pub apply_saved_speed: Option<ApplySpeed>,
}

pub struct SpeedRequest {
    pub state_dir: String,
    /// The engine this process runs.
    pub engine: Engine,
    pub active_turns: ActiveTurns,
    /// `None` only reads the settings.
    pub patch: Option<Value>,
    pub session_bridge: SpeedSessionBridge,
    /// The setting of one conversation, not of the Bot.
    pub conversation_scoped: bool,
    pub cancel: Option<SettingsCancellation>,
    /// `process.env` when left out.
    pub env: Option<Env>,
}

async fn observe_speed_for_write(bridge: &SpeedSessionBridge, cancel: Option<&SettingsCancellation>) -> Res<Option<ObservedSpeed>> {
    let Some(get) = &bridge.get_speed_state else { return Ok(None) };
    assert_settings_write_active(cancel)?;
    let remaining = cancel.and_then(|cancel| cancel.deadline_at).map_or(SPEED_OBSERVATION_MS, |deadline| (deadline - now_ms()).clamp(1, SPEED_OBSERVATION_MS));
    // Not waiting for the answer any longer must not stop the question itself.
    let asked = Promise::start(get());
    let aborted = async {
        match cancel.and_then(|cancel| cancel.signal.as_ref()) {
            Some(signal) => drop(signal.cancelled().await),
            None => std::future::pending().await,
        }
    };
    let observed = tokio::select! {
        biased;
        observed = asked => observed.ok(),
        () = aborted => None,
        () = tokio::time::sleep(Duration::from_millis(remaining as u64)) => None,
    };
    assert_settings_write_active(cancel)?;
    observed.ok_or_else(|| JsError::new(SESSION_UNAVAILABLE))
}

fn failure(error: &str, detail: Option<&str>) -> Value {
    obj! { "ok": false, "error": error, "detail" ?: detail.filter(|detail| !detail.is_empty()) }
}

/// Read or update native speed settings independently of model & reasoning effort.
/// Never modifies global CLI config files (~/.codex, ~/.claude, ~/.omp).
pub async fn speed_settings(sources: &ModelSources, request: SpeedRequest) -> Res<Value> {
    match settings(sources, request).await {
        Ok(Ok(snapshot)) => Ok(obj! { "ok": true, "settings": snapshot }),
        Ok(Err(refused)) => Ok(refused),
        Err(error) => answer(Err(error), speed_error_schema()),
    }
}

/// `Err` within: the answer that refuses the change.
type Outcome<T> = Res<Result<T, Value>>;

async fn settings(sources: &ModelSources, request: SpeedRequest) -> Outcome<Value> {
    let SpeedRequest { state_dir, engine, active_turns, patch, session_bridge: bridge, conversation_scoped, cancel, env } = request;
    let env = env.unwrap_or_else(Env::current);
    let is_write = patch.is_some();
    assert_settings_write_active(cancel.as_ref())?;
    let file = config_path(&state_dir);
    let initial = read_config(&file, UNREADABLE).await?;
    if engine_name(&initial) != engine.as_str() {
        bail!("speed_engine_changed");
    }
    if !supports_native_speed_engine(Some(engine.as_str())) {
        if is_write {
            return Ok(Err(failure("speed_unsupported", None)));
        }
        let model = trim(text(&initial, "model").unwrap_or_default());
        return Ok(Ok(obj! {
            "supported": false, "scope": "bot", "revision": revision(&[engine.as_str().into(), model.into(), "unsupported".into()]), "engine": engine.as_str(),
            "model": model, "configured": "", "effective": "", "effectiveStatus": "off", "reasonCode": "engine_unsupported",
            "capabilitySource": "unsupported", "tiers": Vec::<Value>::new(), "activeTurns": active_turns(),
        }));
    }
    let configured_workspace = workspace(&initial, &state_dir);
    let place = std::path::Path::new(&configured_workspace).exists().then_some(configured_workspace.as_str());

    // Pre-fetch external CLI capability discovery outside the config file mutex.
    let snapshot: Rc<dyn Fn(&Input) -> Snapshot> = match engine {
        Engine::Codex => {
            let discovering = discover_cli_models(DiscoveryEngine::Codex, &env, is_write, None);
            let defaults = load_codex_user_defaults(&env).await;
            let discovered = discovering.await?;
            Rc::new(move |input| codex_snapshot(input, discovered.as_deref(), defaults.model.as_deref(), defaults.service_tier.as_deref()))
        }
        Engine::Claude => {
            let discovered = discover_cli_models(DiscoveryEngine::Claude, &env, is_write, None).await?;
            Rc::new(move |input| claude_snapshot(input, discovered.as_deref()))
        }
        _ => {
            let catalog = discover_omp_models(&sources.omp, &env, place, is_write, Some(trim(text(&initial, "model").unwrap_or_default()))).await?;
            Rc::new(move |input| omp_snapshot(input, &catalog, conversation_scoped))
        }
    };
    let turns = active_turns.clone();
    let snapshot = move |config: &ConfigFile, observed: Option<&ObservedSpeed>| -> Res<Snapshot> {
        if engine_name(config) != engine.as_str() {
            bail!("speed_engine_changed");
        }
        Ok(snapshot(&Input { config, observed, active_turns: turns() }))
    };
    let Some(patch) = patch else {
        let config = read_config(&file, UNREADABLE).await?;
        let observed = match &bridge.get_speed_state {
            Some(get) => get().await.ok().flatten(),
            None => None,
        };
        return Ok(Ok(snapshot(&config, observed.as_ref())?.to_value()));
    };

    let update = speed_patch_schema().parse(&patch)?;
    let tier = update.str_prop("tier").and_then(SpeedTier::from_name).unwrap_or(SpeedTier::Follow);
    let expected_revision = update.str_prop("revision").unwrap_or_default().to_owned();
    assert_settings_write_active(cancel.as_ref())?;
    let observed = observe_speed_for_write(&bridge, cancel.as_ref()).await?;
    let observed_at = now_ms();
    let can_observe = bridge.get_speed_state.is_some();
    let assert_fresh = move || {
        if can_observe && now_ms() - observed_at >= SPEED_OBSERVATION_MS {
            bail!("{SESSION_UNAVAILABLE}");
        }
        Ok(())
    };
    let verify = {
        let cancel = cancel.clone();
        move |config: &ConfigFile| -> Res {
            assert_settings_write_active(cancel.as_ref())?;
            if engine_name(config) != engine.as_str() {
                bail!("speed_engine_changed");
            }
            if config.get("model") != initial.get("model") || workspace(config, &state_dir) != configured_workspace {
                bail!("speed_conflict");
            }
            assert_fresh()
        }
    };

    // Conversation-scoped OMP speed applies through the session bridge (live RPC + per-session store)
    // without touching Bot-wide config.json.
    if engine == Engine::Omp && conversation_scoped {
        let config = read_config(&file, UNREADABLE).await?;
        verify(&config)?;
        let before = snapshot(&config, observed.as_ref())?;
        if expected_revision != before.revision() || (observed.is_some_and(|observed| observed.live) && !before.live_observed) {
            return Ok(Err(failure("speed_conflict", None)));
        }
        let target = if tier == SpeedTier::Fast { SpeedTier::Priority } else { tier };
        if !matches!(target, SpeedTier::Follow | SpeedTier::Default) {
            let Some(option) = before.tier(target) else { return Ok(Err(failure("speed_tier_unsupported", None))) };
            if !option.eligible {
                return Ok(Err(failure(omp_refusal(&before), option.reason.as_deref())));
            }
        }
        let Some(set) = &bridge.set_speed_state else { return Ok(Err(failure(SESSION_UNAVAILABLE, None))) };
        assert_settings_write_active(cancel.as_ref())?;
        return match set(target, cancel, Some(before.model)).await? {
            Err(refused) => Ok(Err(obj! { "ok": false, "error": refused.error, "detail" ?: refused.detail })),
            Ok(state) => Ok(Ok(snapshot(&config, Some(&state))?.to_value())),
        };
    }

    // Bot-scoped persistence for Codex, Claude, and OMP Bot-default.
    let options = FileMutexOptions::signal(cancel.as_ref().and_then(|cancel| cancel.signal.clone()));
    let target = file.clone();
    let change = move || async move {
        let mut config = read_config(&file, UNREADABLE).await?;
        verify(&config)?;
        let before = snapshot(&config, observed.as_ref())?;
        if expected_revision != before.revision() {
            return Ok(Err(failure("speed_conflict", None)));
        }
        let changed = match engine {
            Engine::Codex => change_codex(&mut config, &before, tier),
            Engine::Claude => change_claude(&mut config, &before, tier),
            _ => change_omp(&mut config, &before, tier),
        };
        if let Err(refused) = changed {
            return Ok(Err(refused));
        }
        put_nonce(&mut config, "_clientSpeedRevision");
        write_settings_json_atomically(&file, &config, cancel.as_ref(), Some(&assert_fresh)).await?;
        // Serialize live updates in the same order as durable writes. A disconnected
        // client or an older CLI cannot undo a setting that has already committed.
        let mut observed = observed;
        if matches!(engine, Engine::Codex | Engine::Claude)
            && let Some(set) = &bridge.apply_saved_speed
        {
            // "Follow" must resolve against the user's CLI defaults, not the old
            // process flags (which can still force Fast).
            let target = if engine == Engine::Codex {
                match normalize_codex_service_tier(config.get("codexServiceTier")) {
                    Some(explicit) => explicit,
                    None => snapshot(&config, None)?.effective,
                }
            } else {
                tier
            };
            if let Ok(Ok(state)) = set(target, None, None).await {
                observed = Some(state);
            }
        }
        Ok(Ok(snapshot(&config, observed.as_ref())?.to_value()))
    };
    with_file_mutex(&target, change, options).await
}

/// Sets a tier, or removes it to follow the engine again.
fn put_tier(config: &mut ConfigFile, key: &str, tier: SpeedTier) {
    if tier == SpeedTier::Follow {
        config.shift_remove(key);
    } else {
        // An explicit "default" is kept, so resumed threads and inherited CODEX_HOME/config.toml
        // service_tier settings cleanly override back to Standard without editing global CLI files.
        config.insert(key.to_owned(), tier.as_str().into());
    }
}

/// The tier under the engine's own name; following the engine has none.
fn canonical(tier: SpeedTier, normalize: fn(Option<&Value>) -> Option<SpeedTier>) -> Result<SpeedTier, Value> {
    if tier == SpeedTier::Follow { Ok(tier) } else { normalize(Some(&tier.as_str().into())).ok_or_else(|| failure("speed_tier_unsupported", None)) }
}

fn change_codex(config: &mut ConfigFile, before: &Snapshot, tier: SpeedTier) -> Result<(), Value> {
    let target = canonical(tier, normalize_codex_service_tier)?;
    if !matches!(target, SpeedTier::Follow | SpeedTier::Default) {
        let Some(option) = before.tier(target) else { return Err(failure("speed_tier_unsupported", None)) };
        if !option.eligible {
            let others = before.tiers.iter().any(|tier| tier.id != SpeedTier::Default && tier.eligible);
            return Err(failure(if others { "speed_tier_unsupported" } else { "speed_model_unsupported" }, option.reason.as_deref()));
        }
    }
    put_tier(config, "codexServiceTier", target);
    Ok(())
}

fn change_claude(config: &mut ConfigFile, before: &Snapshot, tier: SpeedTier) -> Result<(), Value> {
    match tier {
        SpeedTier::Follow => drop(config.shift_remove("claudeFastMode")),
        SpeedTier::Default => drop(config.insert("claudeFastMode".into(), false.into())),
        SpeedTier::Fast => {
            if !before.supported {
                return Err(failure("speed_unsupported", before.reason.as_deref()));
            }
            let option = before.tier(tier);
            if !option.is_some_and(|option| option.eligible) {
                let reason = option.and_then(|option| option.reason.as_deref());
                let is_model =
                    before.reason_code.as_deref() == Some("model_unsupported") || reason.is_some_and(|reason| reason.contains("does not support Fast mode"));
                return Err(failure(if is_model { "speed_model_unsupported" } else { "speed_unsupported" }, reason));
            }
            config.insert("claudeFastMode".into(), true.into());
        }
        _ => return Err(failure("speed_tier_unsupported", None)),
    }
    Ok(())
}

fn omp_refusal(before: &Snapshot) -> &'static str {
    if before.reason_code.as_deref() == Some("model_unsupported") { "speed_model_unsupported" } else { "speed_tier_unsupported" }
}

/// OMP's default for the whole Bot.
fn change_omp(config: &mut ConfigFile, before: &Snapshot, tier: SpeedTier) -> Result<(), Value> {
    let target = canonical(tier, normalize_omp_service_tier)?;
    if !matches!(target, SpeedTier::Follow | SpeedTier::Default) {
        let option = before.tier(target);
        if !option.is_some_and(|option| option.eligible) {
            return Err(failure(omp_refusal(before), option.and_then(|option| option.reason.as_deref())));
        }
    }
    put_tier(config, "ompServiceTier", target);
    Ok(())
}
