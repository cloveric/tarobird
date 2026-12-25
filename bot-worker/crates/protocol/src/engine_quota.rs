//! `src/client-protocol/engine-quota.ts`
use tb_js::json::ValueExt;
use tb_js::z::Schema;
use tb_js::{Value, re, schema, time, z};

use crate::as_text;

pub const ENGINE_QUOTA_CAPABILITY: &str = "engines.quota.v1";
/// Unified AGY revisions are process-local. Clients can display a live reading,
/// but cannot confirm its account when they restore persisted or offline data.
pub const ANTIGRAVITY_UNIFIED_QUOTA_REVISION_PREFIX: &str = "agy-unified:";
pub const ENGINE_QUOTA_TTL_MS: u64 = 60_000;
/// How long one explicit refresh may take inside an engine. Antigravity's `agy -p /usage` took 4 to 8 seconds
/// when measured (2026-11-22); Codex and Claude Code keep their own shorter limits. The Gateway and the Hub wait
/// a little longer than this, so the engine's own answer ("timeout" included) is the one that comes back.
pub const ENGINE_QUOTA_REFRESH_MS: u64 = 15_000;

schema! {
    fn identifier() = z::string().min(1).max(128).regex(r"^[a-zA-Z0-9_.:-]+$", "");
    fn label() = z::string().min(1).max(120).refine(|value| !re!(r"[\x00-\x1f\x7f]").test(as_text(value)));
    fn timestamp() = z::string().datetime(true);
    pub fn quota_engine_schema() = z::choice(["codex", "claude", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode"]);
    pub fn quota_state_schema() = z::choice(["ready", "stale", "unknown", "login_required", "offline", "unavailable", "unsupported"]);
    pub fn quota_availability_schema() = z::choice(["allowed", "warning", "blocked", "unknown"]);
    pub fn quota_reason_schema() = z::choice([
        "not_adapted",
        "not_loaded",
        "native_unverified",
        "mode_not_supported",
        "no_passive_event",
        "login_required",
        "auth_changed",
        "scope_unverifiable",
        "offline",
        "timeout",
        "cancelled",
        "rate_limited",
        "invalid_response",
        "cli_unavailable",
        "native_error",
        "host_upgrade_required",
    ]);
    pub fn quota_auth_mode_schema() = z::choice(["subscription", "api_key", "adc", "other", "unknown"]);
    pub fn quota_help_schema() = z::choice(["codex_usage", "claude_usage", "gemini_api_usage", "antigravity_usage", "kimi_usage", "deepseek_balance"]);
}

fn window_fields() -> [(&'static str, Schema); 7] {
    [
        ("id", identifier()),
        ("label", label()),
        ("observedAt", timestamp()),
        ("expiresAt", timestamp()),
        ("periodSeconds", z::number().int().positive().max((366 * 86400) as f64).optional()),
        ("resetsAt", timestamp().optional()),
        ("availability", quota_availability_schema()),
    ]
}

schema! {
    pub fn quota_window_schema() = z::tagged(
        "metric",
        [
            z::object(window_fields())
                .extend([("metric", z::literal("percent")), ("usedPercent", z::number().min(0).max(2147483647))])
                .strict(),
            z::object(window_fields()).extend([("metric", z::literal("unknown"))]).strict(),
        ],
    );
}

/// Native credit balances, and currency balances (a top-up pack, a wallet). They are not token estimates.
/// A "credits" balance keeps the unit it has always had; only a "currency" balance names its own.
fn balance_fields() -> [(&'static str, Schema); 5] {
    [
        ("id", identifier()),
        ("amount", z::string().max(80).regex(r"^\d+(?:\.\d+)?$", "").nullable()),
        ("observedAt", timestamp()),
        ("expiresAt", timestamp()),
        ("unlimited", z::boolean().optional()),
    ]
}

schema! {
    pub fn quota_balance_schema() = z::tagged(
        "kind",
        [
            z::object(balance_fields()).extend([("kind", z::literal("credits")), ("unit", z::literal("credits"))]).strict(),
            z::object(balance_fields())
                .extend([("kind", z::literal("currency")), ("unit", z::string().min(1).max(16).regex(r"^[A-Za-z0-9._-]+$", ""))])
                .strict(),
        ],
    );
    pub fn quota_constraint_schema() = z::object([
        ("code", z::choice(["ordinary_usage_blocked", "spend_control", "credits_depleted", "overage_disabled", "other_native_limit"])),
        ("availability", quota_availability_schema()),
        ("resetsAt", timestamp().optional()),
    ])
    .strict();
    pub fn quota_pool_schema() = z::object([
        ("id", identifier()),
        ("label", label()),
        ("models", z::array(label()).max(32).optional()),
        ("sharing", z::choice(["shared", "model", "unspecified"])),
        ("availability", quota_availability_schema()),
        ("windows", z::array(quota_window_schema()).max(32)),
        ("balances", z::array(quota_balance_schema()).max(16)),
        ("constraints", z::array(quota_constraint_schema()).max(16)),
    ])
    .strict();
    pub fn quota_snapshot_schema() = z::object([
        ("authMode", quota_auth_mode_schema()),
        (
            "capability",
            z::object([("mode", z::choice(["active", "passive", "unsupported"])), ("reason", quota_reason_schema().optional())])
                .strict(),
        ),
        ("state", quota_state_schema()),
        ("reason", quota_reason_schema().optional()),
        ("availability", quota_availability_schema()),
        ("observedAt", timestamp().optional()),
        ("lastAttemptAt", timestamp().optional()),
        ("nextRefreshAt", timestamp().optional()),
        ("pools", z::array(quota_pool_schema()).max(64)),
        ("constraints", z::array(quota_constraint_schema()).max(16)),
        ("help", quota_help_schema().optional()),
    ])
    .strict();
    pub fn quota_scope_schema() = quota_snapshot_schema()
        .extend([
            ("id", identifier()),
            ("revision", identifier()),
            ("engine", quota_engine_schema()),
            ("label", label()),
            // Gateways send "unverified". The Hub sets "verified" with the canonical sorted member botIds only when
            // Host-private native account proofs confirm membership; raw account identifiers and proofs never enter this DTO.
            ("botIds", z::array(identifier()).max(1000)),
            ("sharing", z::choice(["verified", "unverified"])),
        ])
        .strict();
    pub fn native_quota_request_schema() = z::object([("scopeId", identifier()), ("expectedRevision", identifier().optional()), ("refresh", z::boolean())]).strict();
    pub fn native_quota_reply_schema() = z::object([("scopeId", identifier()), ("revision", identifier()), ("value", quota_scope_schema())]).strict();
}

/// The single "no longer current" rule shared by Gateway, CLI output and the App.
/// A reading expires with its own TTL, any window/balance expiry, or any reported
/// reset time, including independent constraints. Expiry never manufactures a refill.
pub fn quota_reading_expired(snapshot: &Value, now: i64) -> bool {
    let past = |value: &Value, key: &str| value.str_prop(key).and_then(time::parse).is_some_and(|at| at <= now);
    let list =
        |value: &Value, key: &str, keys: &[&str]| value.arr_prop(key).is_some_and(|items| items.iter().any(|item| keys.iter().any(|key| past(item, key))));
    snapshot.str_prop("observedAt").and_then(time::parse).is_some_and(|at| at + ENGINE_QUOTA_TTL_MS as i64 <= now)
        || list(snapshot, "constraints", &["resetsAt"])
        || snapshot.arr_prop("pools").is_some_and(|pools| {
            pools.iter().any(|pool| {
                list(pool, "constraints", &["resetsAt"])
                    || list(pool, "windows", &["expiresAt", "resetsAt"])
                    || list(pool, "balances", &["expiresAt", "resetsAt"])
            })
        })
}
