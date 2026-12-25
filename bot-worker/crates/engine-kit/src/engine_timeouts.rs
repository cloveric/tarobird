pub const ENGINE_DEFAULT_TURN_TIMEOUT_MS: u64 = 60 * 60_000;
pub const ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS: u64 = 30 * 60_000;

/// `Math.max(1, Math.round(ms / 60_000))`
pub fn timeout_minutes(ms: u64) -> u64 {
    ((ms + 30_000) / 60_000).max(1)
}

/// `1 minute`, `30 minutes`
pub fn format_timeout_minutes(ms: u64) -> String {
    let minutes = timeout_minutes(ms);
    format!("{minutes} {}", if minutes == 1 { "minute" } else { "minutes" })
}
