//! Reads what an engine says about its account's limits into a `QuotaSnapshot`
//! (a JSON value checked with `quota_snapshot_schema`).
use tb_engine_api::Engine;
use tb_js::json::{ValueExt, safe_integer};
use tb_js::string::{len16, trim};
use tb_js::{JsError, Map, Res, Value, json, number, obj, re, time};
use tb_protocol::engine_quota::{ENGINE_QUOTA_TTL_MS, quota_snapshot_schema};

pub const QUOTA_TTL_MS: i64 = ENGINE_QUOTA_TTL_MS as i64;

pub const QUOTA_READ: &str = "QuotaReadError";

/// One of `quotaReasonSchema`.
pub type QuotaReason = &'static str;

/// `new QuotaReadError(reason)`; the reason is also the message.
pub fn quota_read_error(reason: QuotaReason) -> JsError {
    JsError::class(&[QUOTA_READ], reason).with_data(reason)
}

pub fn quota_read_reason(error: &JsError) -> Option<QuotaReason> {
    error.data::<QuotaReason>().copied().filter(|_| error.is(QUOTA_READ))
}

fn invalid() -> JsError {
    quota_read_error("invalid_response")
}

type Object = Map<String, Value>;

pub fn quota_object(value: Option<&Value>) -> Res<&Object> {
    value.and_then(Value::as_object).ok_or_else(invalid)
}

/// The value of a key, with `null` and a missing key alike (`== null`).
fn field<'a>(object: &'a Object, key: &str) -> Option<&'a Value> {
    object.get(key).filter(|value| !value.is_null())
}

fn optional_boolean(value: Option<&Value>) -> Res<Option<bool>> {
    value.map(|value| value.as_bool().ok_or_else(invalid)).transpose()
}

pub fn quota_native_identity(value: Option<&Value>) -> Res<Option<String>> {
    let Some(value) = value.filter(|value| !value.is_null()) else { return Ok(None) };
    let text = value.as_str().filter(|text| len16(text) <= 4096 && !re!(r"[\x00-\x1f\x7f]", "").test(text)).ok_or_else(invalid)?;
    Ok(Some(text.to_owned()).filter(|text| !text.is_empty()))
}

fn number(value: Option<&Value>, max: f64) -> Res<f64> {
    value.and_then(Value::as_f64).filter(|value| (0.0..=max).contains(value)).ok_or_else(invalid)
}

fn integer(value: Option<&Value>, max: f64) -> Res<f64> {
    number(value, max).and_then(|value| if value.fract() == 0.0 { Ok(value) } else { Err(invalid()) })
}

fn unix_time(value: Option<&Value>) -> Res<Option<String>> {
    value.filter(|value| !value.is_null()).map(|value| integer(Some(value), 253_402_300_799.0).map(|seconds| time::iso(seconds as i64 * 1000))).transpose()
}

/// A date and time as JavaScript reads it: `None` unless it looks like one.
pub(crate) fn date_time_ms(value: &Value) -> Option<i64> {
    value.as_str().filter(|text| re!(r"^\d{4}-\d\d-\d\dT", "").test(text)).and_then(time::parse)
}

fn iso_time(value: Option<&Value>) -> Res<Option<String>> {
    let Some(value) = value.filter(|value| !value.is_null()) else { return Ok(None) };
    let ms = date_time_ms(value).ok_or_else(invalid)?;
    // agy reports an unused pool's reset as the Unix epoch. That means "no reset scheduled", not a reset in 1970;
    // kept, it would mark every reading expired the moment it arrives (#205).
    Ok((ms > 0).then(|| time::iso(ms)))
}

/// `observedAt` and `expiresAt`
pub(crate) fn observed(now: i64) -> Object {
    let mut fields = Map::new();
    fields.insert("observedAt".to_owned(), json!(time::iso(now)));
    fields.insert("expiresAt".to_owned(), json!(time::iso(now + QUOTA_TTL_MS)));
    fields
}

pub(crate) fn safe_snapshot(value: &Value) -> Res<Value> {
    quota_snapshot_schema().ok(value).ok_or_else(invalid)
}

fn pool_id(value: &str) -> String {
    let mut id = tb_js::hash::sha256_hex(value);
    id.truncate(24);
    id
}

fn availability<'a>(values: impl IntoIterator<Item = &'a str>) -> &'static str {
    let values: Vec<_> = values.into_iter().collect();
    ["blocked", "warning", "allowed"].into_iter().find(|level| values.contains(level)).unwrap_or("unknown")
}

fn availability_of(value: &Value) -> &str {
    value.str_prop("availability").unwrap_or("unknown")
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value.arr_prop(key).map(Vec::as_slice).unwrap_or_default()
}

/// `Math.round(value * 10000) / 100`
pub(crate) fn percent(ratio: f64) -> f64 {
    number::round(ratio * 10_000.0) / 100.0
}

fn help(engine: Engine) -> Option<&'static str> {
    match engine {
        Engine::Codex => Some("codex_usage"),
        Engine::Claude => Some("claude_usage"),
        Engine::Antigravity => Some("antigravity_usage"),
        Engine::Kimi => Some("kimi_usage"),
        Engine::Deepseek => Some("deepseek_balance"),
        _ => None,
    }
}

/// `auth_mode` is one of `quotaAuthModeSchema`; the original's default is
/// `unknown`.
pub fn unavailable_quota(engine: Engine, reason: QuotaReason, now: i64, auth_mode: &str) -> Value {
    let unsupported = matches!(reason, "not_adapted" | "native_unverified" | "mode_not_supported");
    let state = match reason {
        "login_required" | "offline" => reason,
        _ if unsupported => "unsupported",
        "not_loaded" | "no_passive_event" | "auth_changed" | "scope_unverifiable" => "unknown",
        _ => "unavailable",
    };
    let mode = if unsupported {
        "unsupported"
    } else if engine == Engine::Claude {
        "passive"
    } else {
        "active"
    };
    obj! {
        "authMode": auth_mode, "capability": json!({ "mode": mode, "reason": reason }), "state": state, "reason": reason,
        "availability": "unknown", "lastAttemptAt": time::iso(now), "pools": json!([]), "constraints": json!([]), "help" ?: help(engine),
    }
}

/// Whose limits a Codex process reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexAccountMode {
    pub auth_mode: &'static str,
    /// Kept private, including email/workspace as a conservative switch
    /// detector when `user_id` is omitted.
    pub identity: String,
    pub user_id: Option<String>,
    pub account_id: Option<String>,
}

pub fn codex_account_mode(value: Option<&Value>) -> Res<CodexAccountMode> {
    let response = quota_object(value)?;
    let requires_auth = response.get("requiresOpenaiAuth").and_then(Value::as_bool).ok_or_else(invalid)?;
    let Some(account) = field(response, "account") else {
        if requires_auth {
            return Err(quota_read_error("login_required"));
        }
        return Ok(CodexAccountMode { auth_mode: "unknown", identity: "none".to_owned(), user_id: None, account_id: None });
    };
    let account = quota_object(Some(account))?;
    let kind = quota_native_identity(account.get("type"))?;
    let auth_mode = match kind.as_deref() {
        Some("chatgpt") => "subscription",
        Some("apiKey") => "api_key",
        Some("gcp") => "adc",
        _ => "other",
    };
    let user_id = quota_native_identity(response.get("userId"))?;
    let account_id = match field(response, "workspaceRouting") {
        None => None,
        routing => quota_native_identity(quota_object(routing)?.get("chatgptAccountId"))?,
    };
    let identity = json::stringify(&json!([
        kind,
        user_id,
        account_id,
        quota_native_identity(account.get("email"))?,
        quota_native_identity(account.get("workspaceName"))?,
        quota_native_identity(account.get("planType"))?,
    ]));
    Ok(CodexAccountMode { auth_mode, identity, user_id, account_id })
}

fn codex_window(id: &str, label: &str, used_percent: f64, now: i64, resets_at: Option<String>, period_seconds: Option<f64>) -> Value {
    obj! {
        "id": id, "label": label, "metric": "percent", "usedPercent": used_percent, "availability": "unknown",
        ..observed(now), "resetsAt" ?: resets_at, "periodSeconds" ?: period_seconds.filter(|seconds| *seconds != 0.0),
    }
}

fn codex_pool(id: &str, value: &Value, index: usize, count: usize, now: i64) -> Res<Value> {
    if len16(id) > 4096 {
        return Err(invalid());
    }
    let raw = quota_object(Some(value))?;
    let mut constraints = Vec::new();
    if optional_boolean(field(raw, "spendControlReached"))? == Some(true) {
        constraints.push(json!({ "code": "spend_control", "availability": "blocked" }));
    }
    if let Some(reached) = field(raw, "rateLimitReachedType") {
        let reason = quota_native_identity(Some(reached))?;
        let depleted = matches!(reason.as_deref(), Some("workspace_owner_credits_depleted" | "workspace_member_credits_depleted"));
        constraints.push(json!({ "code": if depleted { "credits_depleted" } else { "other_native_limit" }, "availability": "blocked" }));
    }
    let mut windows = Vec::new();
    for (key, label) in [("primary", "Primary"), ("secondary", "Secondary")] {
        let Some(source) = field(raw, key) else { continue };
        let source = quota_object(Some(source))?;
        let resets_at = unix_time(source.get("resetsAt"))?;
        let minutes = field(source, "windowDurationMins").map(|minutes| integer(Some(minutes), 366.0 * 24.0 * 60.0)).transpose()?;
        let used = integer(source.get("usedPercent"), 2_147_483_647.0)?;
        windows.push(codex_window(key, label, used, now, resets_at, minutes.map(|minutes| minutes * 60.0)));
    }
    if let Some(individual) = field(raw, "individualLimit") {
        let individual = quota_object(Some(individual))?;
        let resets_at = unix_time(individual.get("resetsAt"))?;
        let used = 100.0 - integer(individual.get("remainingPercent"), 100.0)?;
        windows.push(codex_window("individual", "Individual", used, now, resets_at, None));
    }
    let mut balances = Vec::new();
    if let Some(credits) = field(raw, "credits") {
        let credits = quota_object(Some(credits))?;
        let unlimited =
            credits.get("unlimited").and_then(Value::as_bool).filter(|_| credits.get("hasCredits").is_some_and(Value::is_boolean)).ok_or_else(invalid)?;
        let balance = field(credits, "balance").map(|balance| {
            let valid = |text: &&str| len16(text) <= 80 && re!(r"^\d+(?:\.\d+)?$", "").test(text);
            balance.as_str().filter(valid).ok_or_else(invalid)
        });
        balances.push(obj! {
            "id": "credits", "kind": "credits", "amount": balance.transpose()?, "unit": "credits", "unlimited": unlimited, ..observed(now),
        });
    }
    // Native labels may contain account/workspace data. Only a model slug with a conservative grammar is retained.
    let model = raw.get("normalModelSlug").and_then(Value::as_str).filter(|slug| re!("^[a-zA-Z0-9][a-zA-Z0-9._-]{0,79}$", "").test(slug));
    let label = if count == 1 { "Codex".to_owned() } else { format!("Codex {}", index + 1) };
    let available = availability(constraints.iter().map(availability_of));
    Ok(obj! {
        "id": pool_id(id), "label": label, "sharing": if model.is_some() { "model" } else { "unspecified" }, "models" ?: model.map(|model| [model]),
        "windows": windows, "balances": balances, "constraints": constraints, "availability": available,
    })
}

/// Complete account/rateLimits/read reply only. Do not feed sparse
/// account/rateLimits/updated events here.
pub fn parse_codex_quota(account: Option<&Value>, limits: Option<&Value>, now: i64) -> Res<Value> {
    let account = codex_account_mode(account)?;
    if account.auth_mode != "subscription" {
        return Ok(unavailable_quota(Engine::Codex, "mode_not_supported", now, account.auth_mode));
    }
    let reply = quota_object(limits)?;
    let ordinary = optional_boolean(field(reply, "ordinaryUsageAllowed"))?;
    let missing = Value::Null;
    let entries: Vec<(&str, &Value)> = match field(reply, "rateLimitsByLimitId") {
        None => vec![("default", reply.get("rateLimits").unwrap_or(&missing))],
        limits => tb_js::object_order::entries(quota_object(limits)?),
    };
    if entries.len() > 64 {
        return Err(invalid());
    }
    let pools = entries.iter().enumerate().map(|(index, (id, value))| codex_pool(id, value, index, entries.len(), now)).collect::<Res<Vec<_>>>()?;
    let ordinary_availability = match ordinary {
        Some(true) => "allowed",
        Some(false) => "blocked",
        None => "unknown",
    };
    let available = availability(std::iter::once(ordinary_availability).chain(pools.iter().map(availability_of)));
    let has_data = available != "unknown" || pools.iter().any(|pool| ["windows", "balances", "constraints"].iter().any(|key| !list(pool, key).is_empty()));
    let constraints: Vec<_> = (ordinary == Some(false)).then(|| json!({ "code": "ordinary_usage_blocked", "availability": "blocked" })).into_iter().collect();
    let at = time::iso(now);
    safe_snapshot(&obj! {
        "authMode": account.auth_mode, "capability": json!({ "mode": "active" }), "state": if has_data { "ready" } else { "unknown" },
        "availability": available, "observedAt": at, "lastAttemptAt": at, "pools": pools, "constraints": constraints, "help": "codex_usage",
    })
}

struct WindowDetail {
    id: &'static str,
    label: &'static str,
    period_seconds: Option<u32>,
}

const CLAUDE_WINDOWS: [WindowDetail; 6] = [
    WindowDetail { id: "five_hour", label: "5 hours", period_seconds: Some(18_000) },
    WindowDetail { id: "seven_day", label: "7 days", period_seconds: Some(604_800) },
    WindowDetail { id: "seven_day_opus", label: "Opus · 7 days", period_seconds: Some(604_800) },
    WindowDetail { id: "seven_day_sonnet", label: "Sonnet · 7 days", period_seconds: Some(604_800) },
    WindowDetail { id: "seven_day_overage_included", label: "Included extra usage · 7 days", period_seconds: Some(604_800) },
    WindowDetail { id: "overage", label: "Extra usage", period_seconds: None },
];

fn claude_window(id: &str) -> Option<&'static WindowDetail> {
    CLAUDE_WINDOWS.iter().find(|detail| detail.id == id)
}

fn claude_availability(value: Option<&Value>) -> Res<&'static str> {
    match value.and_then(Value::as_str) {
        Some("allowed" | "normal") => Ok("allowed"),
        // Report severity 'critical' is a warning level, not proof that requests are rejected.
        Some("allowed_warning" | "warning" | "critical") => Ok("warning"),
        Some("rejected") => Ok("blocked"),
        _ => Err(invalid()),
    }
}

/// A list inside a snapshot, made if it is missing.
fn list_mut<'a>(value: &'a mut Value, key: &str) -> Res<&'a mut Vec<Value>> {
    let fields = value.as_object_mut().ok_or_else(invalid)?;
    fields.entry(key).or_insert_with(|| json!([])).as_array_mut().ok_or_else(invalid)
}

fn put(value: &mut Value, key: &str, item: impl Into<Value>) {
    if let Some(fields) = value.as_object_mut() {
        fields.insert(key.to_owned(), item.into());
    }
}

fn is_extra_usage_constraint(value: &Value) -> bool {
    matches!(value.str_prop("code"), Some("overage_disabled" | "credits_depleted"))
}

fn apply_claude_reading(snapshot: &mut Value, kind: &str, reading: &Object, now: i64) -> Res {
    let Some(detail) = claude_window(kind) else { return Ok(()) };
    let utilization = field(reading, "utilization").map(|value| number(Some(value), 1.0)).transpose()?;
    let resets_at = unix_time(reading.get("resetsAt"))?;
    let window_availability = match field(reading, "status") {
        None => "unknown",
        status => claude_availability(status)?,
    };
    // The experimental usage-report meter kinds are a different contract.
    // Do not guess an identity mapping or count both reports as separate quota pools.
    let pools = list_mut(snapshot, "pools")?;
    if pools.iter().any(|pool| pool.str_prop("id") == Some("claude-report")) {
        pools.clear();
    }
    let index = pools.iter().position(|pool| pool.str_prop("id") == Some("claude")).unwrap_or_else(|| {
        pools.push(
            json!({ "id": "claude", "label": "Claude", "sharing": "shared", "availability": "unknown", "windows": [], "balances": [], "constraints": [] }),
        );
        pools.len() - 1
    });
    let Some(pool) = pools.get_mut(index) else { return Err(invalid()) };
    let windows = list_mut(pool, "windows")?;
    let slot = windows.iter().position(|window| window.str_prop("id") == Some(kind));
    let mut window = Map::new();
    if utilization.is_none()
        && let Some(old) = slot.and_then(|slot| windows.get(slot)).and_then(Value::as_object)
    {
        window = old.clone();
    }
    let known = !window.is_empty();
    let common = obj! {
        "id": kind, "label": detail.label, "periodSeconds" ?: detail.period_seconds, "resetsAt" ?: resets_at, "availability": window_availability,
    };
    json::assign(&mut window, quota_object(Some(&common))?);
    if !known {
        json::assign(&mut window, &observed(now));
        match utilization {
            None => window.insert("metric".to_owned(), json!("unknown")),
            Some(utilization) => {
                window.insert("metric".to_owned(), json!("percent"));
                window.insert("usedPercent".to_owned(), json!(utilization * 100.0))
            }
        };
    }
    match slot.and_then(|slot| windows.get_mut(slot)) {
        Some(slot) => *slot = Value::Object(window),
        None => windows.push(Value::Object(window)),
    }
    let available = availability(windows.iter().map(availability_of));
    put(pool, "availability", available);
    Ok(())
}

fn apply_claude_event(snapshot: &mut Value, info: &Object, now: i64) -> Res {
    put(snapshot, "availability", claude_availability(info.get("status"))?);
    if let Some(utilization) = field(info, "utilization") {
        number(Some(utilization), 1.0)?;
    }
    let mut readings = vec![(quota_native_identity(info.get("rateLimitType"))?, info)];
    // Claude Code 2.1.329 emits this additive map in its public stream-json
    // event (verified with isolated OAuth + a loopback response); older SDK typings omit it.
    if let Some(unified) = field(info, "unifiedWindows") {
        let entries = tb_js::object_order::entries(quota_object(Some(unified))?);
        if entries.len() > 32 {
            return Err(invalid());
        }
        for (key, value) in entries {
            if claude_window(key).is_some() {
                readings.push((Some(key.to_owned()), quota_object(Some(value))?));
            }
        }
    }
    for (kind, reading) in readings {
        if let Some(kind) = kind {
            apply_claude_reading(snapshot, &kind, reading, now)?;
        }
    }
    let available = availability(std::iter::once(availability_of(snapshot)).chain(list(snapshot, "pools").iter().map(availability_of)));
    put(snapshot, "availability", available);
    // Absence in a sparse event does not clear earlier independent constraints.
    if let Some(disabled) = field(info, "overageDisabledReason") {
        let reason = quota_native_identity(Some(disabled))?;
        let constraints = list_mut(snapshot, "constraints")?;
        constraints.retain(|item| !is_extra_usage_constraint(item));
        let code = if reason.as_deref() == Some("out_of_credits") { "credits_depleted" } else { "overage_disabled" };
        constraints.push(obj! { "code": code, "availability": "blocked", "resetsAt" ?: unix_time(info.get("overageResetsAt"))? });
    }
    if let Some(status) = field(info, "overageStatus") {
        let overage = claude_availability(Some(status))?;
        let constraints = list_mut(snapshot, "constraints")?;
        if overage == "allowed" {
            constraints.retain(|item| !is_extra_usage_constraint(item));
        } else if overage == "blocked" && !constraints.iter().any(is_extra_usage_constraint) {
            constraints.push(json!({ "code": "overage_disabled", "availability": overage }));
        }
    }
    Ok(())
}

/// False when the report says nothing about limits.
fn apply_claude_report(snapshot: &mut Value, message: &Object, now: i64) -> Res<bool> {
    let report = quota_object(message.get("usage_report"))?;
    let Some(rate_limits) = field(report, "rate_limits") else { return Ok(false) };
    let Some(limits) = field(quota_object(Some(rate_limits))?, "limits") else { return Ok(false) };
    let limits = limits.as_array().filter(|limits| limits.len() <= 32).ok_or_else(invalid)?;
    let mut windows = Vec::new();
    for (index, entry) in limits.iter().enumerate() {
        let row = quota_object(Some(entry))?;
        let kind = quota_native_identity(row.get("kind"))?.filter(|_| row.get("is_active").is_some_and(Value::is_boolean)).ok_or_else(invalid)?;
        let resets_at = iso_time(row.get("resets_at"))?;
        let label = match kind.as_str() {
            "session" => "Session".to_owned(),
            "weekly_all" => "7 days".to_owned(),
            _ => format!("Usage {}", index + 1),
        };
        windows.push(obj! {
            "id": format!("usage-{}", pool_id(&format!("{kind}:{index}"))), "label": label, "metric": "percent",
            "usedPercent": number(row.get("percent"), 100.0)?, "availability": claude_availability(row.get("severity"))?,
            ..observed(now), "resetsAt" ?: resets_at,
            "periodSeconds" ?: matches!(kind.as_str(), "weekly_all" | "weekly_scoped").then_some(604_800),
        });
    }
    let available = availability(windows.iter().map(availability_of));
    put(
        snapshot,
        "pools",
        json!([{ "id": "claude-report", "label": "Claude", "sharing": "shared", "availability": available, "windows": windows, "balances": [], "constraints": [] }]),
    );
    // Extra-usage amounts are minor currency units, not generic credits. No balance is inferred here.
    put(snapshot, "availability", available);
    Ok(true)
}

/// Passive only: call on native stream messages already produced by ordinary
/// user activity. No network or model calls. `None` when the message carries
/// no limits.
pub fn apply_claude_quota_event(previous: Option<&Value>, value: &Value, now: i64) -> Res<Option<Value>> {
    let message = quota_object(Some(value))?;
    let kind = message.get("type").and_then(Value::as_str);
    let is_event = kind == Some("rate_limit_event");
    if !is_event && !(kind == Some("assistant") && field(message, "usage_report").is_some()) {
        return Ok(None);
    }
    let mut snapshot = previous.cloned().unwrap_or_else(|| {
        json!({ "authMode": "subscription", "capability": { "mode": "passive" }, "state": "unknown", "availability": "unknown", "pools": [], "constraints": [], "help": "claude_usage" })
    });
    if is_event {
        apply_claude_event(&mut snapshot, quota_object(message.get("rate_limit_info"))?, now)?;
    } else if !apply_claude_report(&mut snapshot, message, now)? {
        return Ok(None);
    }
    let at = time::iso(now);
    put(&mut snapshot, "observedAt", at.clone());
    put(&mut snapshot, "lastAttemptAt", at);
    let stale = list(&snapshot, "pools")
        .iter()
        .flat_map(|pool| list(pool, "windows"))
        .any(|window| window.str_prop("metric") == Some("percent") && window.str_prop("expiresAt").and_then(time::parse).is_some_and(|expires| expires <= now));
    put(&mut snapshot, "state", if stale { "stale" } else { "ready" });
    if let Some(fields) = snapshot.as_object_mut() {
        fields.shift_remove("reason");
    }
    safe_snapshot(&snapshot).map(Some)
}

fn claude_usage_window(id: &str, detail: &WindowDetail, source: &Value, now: i64) -> Res<Option<Value>> {
    let reading = quota_object(Some(source))?;
    let Some(utilization) = field(reading, "utilization") else { return Ok(None) };
    let resets = reading.get("resets_at");
    let resets_at = if resets.is_some_and(Value::is_number) { unix_time(resets) } else { iso_time(resets) }?;
    Ok(Some(obj! {
        "id": id, "label": detail.label, "periodSeconds" ?: detail.period_seconds, "metric": "percent",
        "usedPercent": number(Some(utilization), 100_000.0)?, "availability": "unknown", ..observed(now), "resetsAt" ?: resets_at,
    }))
}

/// The reply to Claude Code's `get_usage` control request, asked of a Bot's own running engine: no prompt, no model call.
/// Observed on Claude Code 2.1.330 on 2026-11-22. A process on an API key answers `rate_limits_available: false`
/// with `rate_limits: null` (isolated probe). A subscription answers one entry per shared window, each `null`
/// (no such window running) or `{ utilization, resets_at }` with utilization already in percent, and
/// `model_scoped: [{ display_name, utilization, resets_at }]` for a model with its own weekly allowance (the
/// same reply lists it under `limits` as kind "weekly_scoped"). A model's window is its own pool naming that
/// model, so it counts only for a Bot on it. Everything else in the reply is ignored.
pub fn parse_claude_usage(value: Option<&Value>, now: i64) -> Res<Value> {
    let reply = quota_object(value)?;
    let limits = field(reply, "rate_limits").filter(|_| reply.get("rate_limits_available") == Some(&Value::Bool(true)));
    let Some(limits) = limits else {
        return Ok(unavailable_quota(Engine::Claude, "mode_not_supported", now, "unknown"));
    };
    let limits = quota_object(Some(limits))?;
    let mut windows = Vec::new();
    for detail in &CLAUDE_WINDOWS {
        if let Some(source) = field(limits, detail.id) {
            windows.extend(claude_usage_window(detail.id, detail, source, now)?);
        }
    }
    let mut pools = Vec::new();
    if !windows.is_empty() {
        pools.push(
            json!({ "id": "claude", "label": "Claude", "sharing": "shared", "availability": "unknown", "windows": windows, "balances": [], "constraints": [] }),
        );
    }
    if let Some(scoped) = field(limits, "model_scoped") {
        let scoped = scoped.as_array().filter(|scoped| scoped.len() <= 32).ok_or_else(invalid)?;
        for (index, entry) in scoped.iter().enumerate() {
            let name = quota_native_identity(quota_object(Some(entry))?.get("display_name"))?;
            // Only a plain model name is kept as a label; anything else is skipped, not guessed.
            let Some(name) = name.filter(|name| re!("^[A-Za-z0-9][A-Za-z0-9 ._-]{0,39}$", "").test(name)) else { continue };
            let Some(detail) = claude_window("seven_day") else { continue };
            if let Some(reading) = claude_usage_window("seven_day", detail, entry, now)? {
                pools.push(json!({ "id": format!("claude-model-{}", pool_id(&format!("{name}:{index}"))), "label": name, "models": [name], "sharing": "model", "availability": "unknown", "windows": [reading], "balances": [], "constraints": [] }));
            }
        }
    }
    let at = time::iso(now);
    safe_snapshot(&json!({
        "authMode": "subscription", "capability": { "mode": "active" }, "state": if pools.is_empty() { "unknown" } else { "ready" },
        "availability": "unknown", "observedAt": at, "lastAttemptAt": at, "pools": pools, "constraints": [], "help": "claude_usage",
    }))
}

fn plain_name(value: &str) -> String {
    re!("[^a-z0-9]", "g").replace_all(&value.to_lowercase(), "")
}

fn models(pool: &Value) -> Vec<&str> {
    list(pool, "models").iter().filter_map(Value::as_str).collect()
}

/// A running Claude process states its model, so which pools count for it is decided here: the shared ones, and
/// a model's own pool only when the process is on that model. A pool that counts no longer names models: the
/// reading then counts for the Bot whatever name its configuration uses for the model (or none, for the default).
pub fn claude_quota_for_model(snapshot: &Value, model: Option<&str>) -> Value {
    let Some(model) = model.filter(|model| !model.is_empty()) else { return snapshot.clone() };
    let id = plain_name(model);
    let mut pools = Vec::new();
    for pool in list(snapshot, "pools") {
        let names = models(pool);
        if names.is_empty() {
            pools.push(pool.clone());
        } else if names.iter().map(|name| plain_name(name)).any(|name| !name.is_empty() && id.contains(&name)) {
            let mut pool = pool.clone();
            if let Some(fields) = pool.as_object_mut() {
                fields.shift_remove("models");
            }
            put(&mut pool, "sharing", "shared");
            pools.push(pool);
        }
    }
    let mut result = snapshot.clone();
    if pools.is_empty() && snapshot.str_prop("state") == Some("ready") {
        put(&mut result, "state", "unknown");
    }
    put(&mut result, "pools", pools);
    result
}

/// Use the standalone reader starting at 1.5.22. On older versions a
/// positional "usage" could be a prompt, so select the command before spawning.
pub fn antigravity_quota_args(version_output: &str) -> Option<&'static [&'static str]> {
    let found = re!(r"\bv?(\d+)\.(\d+)\.(\d+)(-[^\s+]*)?(?:\+[^\s]*)?\b", "").exec(trim(version_output))?;
    let part = |group: usize| found.at(group).parse::<f64>().ok().and_then(|value| safe_integer(&json!(value)));
    let version = (part(1)?, part(2)?, part(3)?);
    if version < (1, 1, 11) {
        return None;
    }
    let prerelease = found.get(4).is_some_and(|text| !text.is_empty());
    let standalone = version > (1, 5, 22) || (version == (1, 5, 22) && !prerelease);
    Some(if standalone { &["usage", "--json"] } else { &["-p", "/usage", "--output-format", "json"] })
}

/// The models one usage group covers. agy 1.5.14 states them as "Models within this group: A, B" in the
/// group's description; a group without that sentence is named after its own model ("Gemini 4 Argon").
/// The names are those of `agy models` without the effort suffix. No other prose of the description is kept.
pub fn antigravity_group_models(name: &str, description: Option<&Value>) -> Vec<String> {
    // Any other description (prose, several lines, not text) simply states no list; it never fails the reading.
    let description = description.and_then(Value::as_str).unwrap_or_default();
    let listed: Vec<String> = match re!(r"^Models within this group:[ \t]*([^\x00-\x1f\x7f]+)$", "").exec(description) {
        Some(found) => found.at(1).split(',').map(|item| trim(item).to_owned()).filter(|item| !item.is_empty()).collect(),
        None => Vec::new(),
    };
    let usable = !listed.is_empty() && listed.len() <= 32 && listed.iter().all(|item| len16(item) <= 120);
    if usable { listed } else { vec![name.to_owned()] }
}

/// A row of `agy models`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogModel {
    pub id: String,
    pub label: Option<String>,
}

/// `/usage` names a group's models by their `agy models` display name ("Orchestrator (Neon)"), while a Bot stores
/// the model id ("gemini-pro-orchestrator-neon"); not every id spells its display name. Add the ids whose display
/// name is one of the group's names, with or without an effort word, so a reading can be matched to the Bot (#205).
pub fn with_antigravity_model_ids(snapshot: &Value, catalog: &[CatalogModel]) -> Value {
    if catalog.is_empty() {
        return snapshot.clone();
    }
    let extended = |pool: &Value| {
        let known = models(pool);
        if known.is_empty() {
            return pool.clone();
        }
        let names: Vec<_> = known.iter().map(|name| plain_name(name)).filter(|name| !name.is_empty()).collect();
        let is_named = |label: &str| {
            names
                .iter()
                .any(|name| label.strip_prefix(name.as_str()).is_some_and(|rest| matches!(rest, "" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra")))
        };
        let mut all: Vec<&str> = Vec::new();
        let ids = catalog.iter().filter(|model| {
            let label = model.label.as_deref().map(plain_name).unwrap_or_default();
            re!("^[a-zA-Z0-9][a-zA-Z0-9._/-]{0,119}$", "").test(&model.id) && !label.is_empty() && is_named(&label)
        });
        for name in known.iter().copied().chain(ids.map(|model| model.id.as_str())) {
            if !all.contains(&name) {
                all.push(name);
            }
        }
        all.truncate(32);
        let mut pool = pool.clone();
        if all.len() != known.len() {
            let all = json!(all);
            put(&mut pool, "models", all);
        }
        pool
    };
    let pools: Vec<_> = list(snapshot, "pools").iter().map(extended).collect();
    let mut result = snapshot.clone();
    put(&mut result, "pools", pools);
    result
}

fn antigravity_window(raw: &Value, index: usize, now: i64) -> Res<Value> {
    let bucket = quota_object(Some(raw))?;
    let raw_id = quota_native_identity(bucket.get("id"))?.ok_or_else(invalid)?;
    let id = if re!("^[a-zA-Z0-9_.:-]{1,128}$", "").test(&raw_id) { raw_id } else { pool_id(&format!("{raw_id}:{index}")) };
    let kind = quota_native_identity(bucket.get("window"))?;
    let name = quota_native_identity(bucket.get("name"))?.filter(|name| len16(name) <= 120);
    let known = match kind.as_deref() {
        Some("5h") => Some(("5 hours", 18_000)),
        Some("weekly") => Some(("7 days", 604_800)),
        _ => None,
    };
    let label = known.map(|(label, _)| label.to_owned()).or(name).unwrap_or_else(|| format!("Window {}", index + 1));
    let resets_at = iso_time(bucket.get("reset_time"))?;
    let used = field(bucket, "remaining_fraction").map(|remaining| number(Some(remaining), 1.0).map(|remaining| percent(1.0 - remaining))).transpose()?;
    Ok(obj! {
        "id": id, "label": label, "availability": "unknown", ..observed(now), "periodSeconds" ?: known.map(|(_, seconds)| seconds),
        "resetsAt" ?: resets_at, "metric": if used.is_some() { "percent" } else { "unknown" }, "usedPercent" ?: used,
    })
}

/// Both `agy usage --json` and legacy `-p /usage` must return a successful, zero-turn usage command.
pub fn parse_antigravity_quota(value: Option<&Value>, now: i64) -> Res<Value> {
    let reply = quota_object(value)?;
    if reply.get("num_turns").and_then(Value::as_f64) != Some(0.0) || reply.get("status").and_then(Value::as_str) != Some("SUCCESS") {
        return Err(invalid());
    }
    let command = quota_object(reply.get("command"))?;
    if command.get("name").and_then(Value::as_str) != Some("usage") {
        return Err(invalid());
    }
    let data = quota_object(command.get("data"))?;
    let groups = data.get("groups").and_then(Value::as_array).filter(|groups| groups.len() <= 64).ok_or_else(invalid)?;
    let mut pools = Vec::new();
    for (index, entry) in groups.iter().enumerate() {
        let group = quota_object(Some(entry))?;
        let name = quota_native_identity(group.get("name"))?.filter(|name| len16(name) <= 120).ok_or_else(invalid)?;
        let buckets = group.get("buckets").and_then(Value::as_array).filter(|buckets| buckets.len() <= 32).ok_or_else(invalid)?;
        let windows = buckets.iter().enumerate().map(|(index, bucket)| antigravity_window(bucket, index, now)).collect::<Res<Vec<_>>>()?;
        pools.push(json!({
            "id": pool_id(&format!("{name}:{index}")), "label": name, "models": antigravity_group_models(&name, group.get("description")),
            "sharing": "model", "availability": "unknown", "windows": windows, "balances": [], "constraints": [],
        }));
    }
    let has_data = pools.iter().any(|pool| !list(pool, "windows").is_empty());
    let at = time::iso(now);
    safe_snapshot(&json!({
        "authMode": "subscription", "capability": { "mode": "active" }, "state": if has_data { "ready" } else { "unknown" },
        "availability": "unknown", "observedAt": at, "lastAttemptAt": at, "pools": pools, "constraints": [], "help": "antigravity_usage",
    }))
}
