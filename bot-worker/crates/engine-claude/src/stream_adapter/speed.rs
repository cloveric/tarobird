//! Changes the session-scoped flag settings used by a running Claude Code process.
use std::time::Duration;

use tb_engine_api::{ObservedSpeed, SetSpeed, SpeedFailure, SpeedTier};
use tb_js::json::ValueExt;
use tb_js::{Map, Promise, Value, json};
use tokio::time::Instant;

use super::ClaudeStreamAdapter;
use super::types::Worker;
use crate::native_control::is_rejected_control;

const SETTINGS_TIMEOUT_MS: u64 = 2_000;

impl ClaudeStreamAdapter {
    pub(super) async fn change_speed_state(&self, session_id: Option<&str>, input: SetSpeed) -> Result<ObservedSpeed, SpeedFailure> {
        let target = match input.tier {
            SpeedTier::Fast => Some(true),
            SpeedTier::Default => Some(false),
            SpeedTier::Follow => None,
            _ => return Err(SpeedFailure { error: "speed_tier_unsupported", detail: None }),
        };

        // The Bot setting is already saved. Only update processes belonging to
        // this Bot, and confirm each native write separately.
        let mut updates = Vec::new();
        for worker in self.distinct_workers().into_iter().filter(|worker| !worker.retired.get() && !worker.control.closed()) {
            if let Some(enabled) = target {
                worker.speed_setting_deferred.set(true);
                updates.push(Promise::start(async move { update_worker_speed(&worker, enabled).await }));
            } else if worker.fast_mode.get().is_some() {
                // Following defaults removes the flag overlay on the next launch.
                worker.speed_setting_deferred.set(true);
            }
        }
        for update in updates {
            let _ = update.await;
        }

        let state = self.speed_state(session_id).filter(|state| state.live);
        Ok(state.unwrap_or(ObservedSpeed { configured: Some(input.tier), ..ObservedSpeed::default() }))
    }
}

async fn update_worker_speed(worker: &Worker, enabled: bool) -> tb_js::Res {
    if worker.retired.get() || worker.control.closed() {
        return Ok(());
    }

    // This is the streaming Agent SDK's applyFlagSettings control. In contrast to
    // updateSettings, it only changes the running process's flag settings layer.
    let deadline = Instant::now() + Duration::from_millis(SETTINGS_TIMEOUT_MS);
    let fields = Map::from_iter([("settings".to_owned(), json!({ "fastMode": enabled }))]);
    if let Err(error) = worker.control.request("apply_flag_settings", fields, SETTINGS_TIMEOUT_MS).await {
        if !is_rejected_control(&error) {
            reset_fast_observation(worker, None);
        }
        return Err(error);
    }
    let remaining = deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
    if remaining == 0 || worker.retired.get() {
        reset_fast_observation(worker, None);
        return Ok(());
    }
    let readback = worker.control.request("get_settings", Map::new(), remaining).await;
    if !readback.is_ok_and(|readback| confirmed_fast_flag(&readback, enabled)) || worker.retired.get() {
        reset_fast_observation(worker, None);
        return Ok(());
    }

    if worker.fast_mode.replace(Some(enabled)) != Some(enabled) || !enabled {
        reset_fast_observation(worker, (!enabled).then_some(false));
    }
    worker.speed_setting_deferred.set(false);
    Ok(())
}

fn reset_fast_observation(worker: &Worker, on: Option<bool>) {
    // The result of an already issued API call must not confirm the new flag.
    worker.skip_fast_mode_result.set(worker.pending_turn.borrow().is_some() || worker.native_turn_open.get());
    worker.observed_fast_mode_on.set(on);
    worker.observed_fast_mode_disabled_reason.take();
}

fn confirmed_fast_flag(readback: &Value, enabled: bool) -> bool {
    let matches = |settings: &Value| settings.bool_prop("fastMode") == Some(enabled);
    readback.prop("effective").is_some_and(matches)
        && readback.arr_prop("sources").is_some_and(|sources| {
            sources.iter().any(|source| source.str_prop("source") == Some("flagSettings") && source.prop("settings").is_some_and(matches))
        })
}
