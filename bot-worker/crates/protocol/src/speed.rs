//! `src/client-protocol/speed.ts`
use tb_engine_api::SpeedTier;
use tb_js::string::trim;
use tb_js::{Value, schema, z};

use crate::field;

/// Host/Bot native speed mode settings (independent of model and reasoning effort).
pub const SPEED_SETTINGS_CAPABILITY: &str = "speed.settings.v1";

schema! {
    fn id_schema() = z::string().min(1).max(128).regex(r"^[A-Za-z0-9_-]+$", "");
    /// Native speed tier identifiers across supported engines.
    /// - `""`: follow engine default (no explicit TaroBird override).
    /// - `"default"`: explicit standard / off (overrides a prior session tier or CLI config default).
    /// - `"priority"`: Codex / OMP native Fast tier (legacy Codex `"fast"` normalizes here).
    /// - `"ultrafast"`: Codex / OMP native Ultrafast tier (model/account gated).
    /// - `"flex"`: Codex / OMP native Slow / Flex tier (lower cost, higher latency).
    /// - `"fast"`: Claude Code native Fast mode (`--settings '{"fastMode":true}'`).
    pub fn speed_tier_id_schema() = z::choice(["", "default", "priority", "ultrafast", "flex", "fast"]);
    pub fn speed_billing_impact_schema() = z::choice(["standard", "higher", "lower"]);
    pub fn speed_reason_code_schema() = z::choice([
        "engine_unsupported",
        "cli_capability_unavailable",
        "model_unsupported",
        "tier_unsupported_for_model",
        "sdk_opt_in_required",
        "org_disabled",
        "billing_unavailable",
        "rate_limited",
        "cooldown",
        "session_fallback",
        "worker_deferred",
        "no_live_session",
    ]);
    pub fn speed_tier_option_schema() = z::object([
        ("id", speed_tier_id_schema()),
        // Native display name advertised by the CLI (e.g. "Fast", "Ultrafast", "Slow (Flex)", "Standard").
        ("label", z::string().min(1).max(80)),
        // Native description advertised by the CLI, if any.
        ("description", z::string().max(240).optional()),
        // Cost/usage direction relative to standard tier.
        ("billingImpact", speed_billing_impact_schema()),
        // Optional native usage/cost multiplier advertised by the CLI (e.g. OMP serviceTierCost).
        ("costMultiplier", z::number().positive().max(1000).optional()),
        // Whether the currently active model/session advertises eligibility for this tier.
        ("eligible", z::boolean()),
        // Native eligibility or fallback note when unavailable or restricted.
        ("reason", z::string().max(240).optional()),
    ])
    .strict();
    pub fn speed_settings_schema() = z::object([
        ("supported", z::boolean()),
        ("scope", z::choice(["bot", "conversation"])),
        ("revision", z::string().regex(r"^[a-f0-9]{64}$", "")),
        ("engine", z::choice(["codex", "claude", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode", "custom-acp"])),
        // Model currently governing speed eligibility (live session model if available, else Bot config).
        ("model", z::string().max(512)),
        // Configured override in TaroBird (`""` = follow default, `"default"` = explicit off, or native tier id).
        ("configured", speed_tier_id_schema()),
        // Effective tier resolved from the live session, CLI catalog, or fallback state.
        ("effective", speed_tier_id_schema()),
        ("effectiveStatus", z::choice(["active", "off", "fallback", "unverified"])),
        // Native eligibility/fallback/disabled reason when available.
        ("reason", z::string().max(300).optional()),
        ("reasonCode", speed_reason_code_schema().optional()),
        ("capabilitySource", z::choice(["live_session", "cli_catalog", "fallback", "unsupported"])),
        ("tiers", z::array(speed_tier_option_schema()).max(16)),
        ("activeTurns", z::number().int().nonnegative()),
        ("liveObserved", z::boolean().optional()),
    ])
    .strict();
    pub fn speed_patch_schema() = z::object([
        ("revision", field(&speed_settings_schema(), "revision")),
        ("tier", speed_tier_id_schema()),
        ("conversationId", id_schema().optional()),
    ])
    .strict();
    pub fn speed_error_schema() = z::choice([
        "speed_unsupported",
        "speed_conflict",
        "speed_tier_unsupported",
        "speed_model_unsupported",
        "speed_config_unreadable",
        "speed_engine_changed",
        "speed_session_busy",
        "speed_session_unavailable",
        "speed_apply_failed",
    ]);
    pub fn speed_result_schema() = z::tagged(
        "ok",
        [
            z::object([("ok", z::literal(true)), ("settings", speed_settings_schema())]).strict(),
            z::object([("ok", z::literal(false)), ("error", speed_error_schema()), ("detail", z::string().max(300).optional())])
                .strict(),
        ],
    );
}

/// Engines with a verified native speed/service-tier control independent of model & effort.
pub fn supports_native_speed_engine(engine: Option<&str>) -> bool {
    matches!(engine, Some("codex" | "claude" | "omp"))
}

/// Normalize legacy/alias Codex service tier values onto Codex 0.172.0's canonical IDs.
pub fn normalize_codex_service_tier(value: Option<&Value>) -> Option<SpeedTier> {
    match trim(value?.as_str()?).to_lowercase().as_str() {
        "fast" | "priority" => Some(SpeedTier::Priority),
        "ultrafast" => Some(SpeedTier::Ultrafast),
        "flex" => Some(SpeedTier::Flex),
        "default" => Some(SpeedTier::Default),
        _ => None,
    }
}

/// Normalize OMP service tier values onto OMP 19.4.1's canonical IDs.
pub fn normalize_omp_service_tier(value: Option<&Value>) -> Option<SpeedTier> {
    match trim(value?.as_str()?).to_lowercase().as_str() {
        "fast" | "priority" => Some(SpeedTier::Priority),
        "ultrafast" => Some(SpeedTier::Ultrafast),
        "flex" | "slow" => Some(SpeedTier::Flex),
        "default" | "none" | "off" => Some(SpeedTier::Default),
        _ => None,
    }
}
