//! Restart-loop circuit breaker. If boot-time recovery work is itself what
//! crashes the process, a supervised deployment enters a tight crash/respawn
//! loop. This detects repeated UNCLEAN boots inside a short window and tells
//! the caller to skip boot recovery for that boot: the service still starts
//! and serves live traffic, it just stops replaying whatever keeps killing it.
//!
//! A clean shutdown releases the lock and clears the window, so operator
//! restarts never trip it. Every failure fails OPEN (no trip): a broken
//! breaker must never wedge a healthy service.
use tb_js::fs::Flag;
use tb_js::json::ValueExt;
use tb_js::{Res, Value, json};

use crate::files::{self, join};

pub const DEFAULT_MAX_UNCLEAN_BOOTS: usize = 3;
pub const DEFAULT_UNCLEAN_BOOT_WINDOW_MS: i64 = 10 * 60_000;

#[derive(Clone, Debug, PartialEq)]
pub struct RestartLoopCheck {
    pub tripped: bool,
    /// Unclean boots (ms epochs) inside the window, including this one.
    pub recent_boots: Vec<f64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RestartLoopOptions {
    pub max_unclean_boots: Option<usize>,
    pub window_ms: Option<i64>,
    pub now: Option<i64>,
}

pub fn resolve_restart_loop_state_path(state_dir: &str) -> String {
    join(state_dir, "restart-loop.json")
}

async fn load_boots(state_dir: &str) -> Vec<f64> {
    let read = async { tb_js::json::parse(&files::read_text(&resolve_restart_loop_state_path(state_dir)).await?) };
    let state = read.await.unwrap_or(Value::Null);
    state.arr_prop("boots").map(|boots| boots.iter().filter_map(Value::as_f64).collect()).unwrap_or_default()
}

async fn save_boots(state_dir: &str, boots: &[f64]) -> Res {
    let path = resolve_restart_loop_state_path(state_dir);
    let temporary = format!("{path}.tmp");
    files::write(&temporary, tb_js::json::stringify(&json!({ "boots": boots })), 0o666, Flag::Replace).await?;
    files::rename(&temporary, &path).await
}

async fn recent_boots(state_dir: &str, options: RestartLoopOptions) -> (Vec<f64>, f64) {
    let window = options.window_ms.unwrap_or(DEFAULT_UNCLEAN_BOOT_WINDOW_MS).max(1_000);
    let now = options.now.unwrap_or_else(tb_js::time::now_ms) as f64;
    let cutoff = now - window as f64;
    let boots = load_boots(state_dir).await.into_iter().filter(|boot| *boot >= cutoff && *boot <= now).collect();
    (boots, now)
}

fn check(boots: Vec<f64>, options: RestartLoopOptions) -> RestartLoopCheck {
    let maximum = options.max_unclean_boots.unwrap_or(DEFAULT_MAX_UNCLEAN_BOOTS);
    RestartLoopCheck { tripped: maximum > 0 && boots.len() >= maximum, recent_boots: boots }
}

/// Record that the service just booted after an UNCLEAN previous shutdown and
/// report whether the crash-loop threshold is now reached. Call only when the
/// boot actually recovered a stale service lock; clean boots must not count.
pub async fn record_unclean_boot_and_check(state_dir: &str, options: RestartLoopOptions) -> RestartLoopCheck {
    let (mut boots, now) = recent_boots(state_dir, options).await;
    boots.push(now);
    let _ = save_boots(state_dir, &boots).await;
    check(boots, options)
}

/// Read-only variant, used at boot when the lock was released cleanly but the
/// previous run may have ended in a fatal error, which records at exit time.
pub async fn is_restart_loop_tripped(state_dir: &str, options: RestartLoopOptions) -> RestartLoopCheck {
    check(recent_boots(state_dir, options).await.0, options)
}

/// Clear the window on clean shutdown so past crashes never haunt a healthy restart.
pub async fn clear_restart_loop_state(state_dir: &str) {
    let _ = files::rm_file(&resolve_restart_loop_state_path(state_dir)).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{list, local, temp};

    fn at(now: i64) -> RestartLoopOptions {
        RestartLoopOptions { now: Some(now), ..Default::default() }
    }

    #[test]
    fn trips_on_the_third_unclean_boot_inside_the_window_and_can_be_cleared() {
        local(async {
            let root = temp("loop");
            assert!(!is_restart_loop_tripped(root.path(), RestartLoopOptions::default()).await.tripped);
            assert!(!record_unclean_boot_and_check(root.path(), at(1_000_000)).await.tripped);
            assert!(!record_unclean_boot_and_check(root.path(), at(1_060_000)).await.tripped);
            let third = record_unclean_boot_and_check(root.path(), at(1_120_000)).await;
            assert_eq!(third, RestartLoopCheck { tripped: true, recent_boots: vec![1_000_000.0, 1_060_000.0, 1_120_000.0] });
            assert_eq!(std::fs::read_to_string(resolve_restart_loop_state_path(root.path())).unwrap(), r#"{"boots":[1000000,1060000,1120000]}"#);
            // Read-only: the window does not grow.
            for _ in 0..2 {
                assert_eq!(is_restart_loop_tripped(root.path(), at(1_150_000)).await, third);
            }
            assert!(!is_restart_loop_tripped(root.path(), at(5_000_000)).await.tripped);
            clear_restart_loop_state(root.path()).await;
            assert!(list(root.path()).is_empty());
            assert_eq!(record_unclean_boot_and_check(root.path(), at(1_130_000)).await.recent_boots.len(), 1);
        });
    }

    #[test]
    fn prunes_old_boots_and_fails_open_on_a_corrupt_file() {
        local(async {
            let root = temp("loop-old");
            for now in [1_000_000, 2_000_000] {
                record_unclean_boot_and_check(root.path(), at(now)).await;
            }
            assert_eq!(record_unclean_boot_and_check(root.path(), at(4_000_000)).await, RestartLoopCheck { tripped: false, recent_boots: vec![4_000_000.0] });
            std::fs::write(resolve_restart_loop_state_path(root.path()), "{corrupt").unwrap();
            assert!(!record_unclean_boot_and_check(root.path(), at(4_000_001)).await.tripped);
        });
    }
}
