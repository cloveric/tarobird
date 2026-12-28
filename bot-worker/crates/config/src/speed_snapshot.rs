//! The part of `src/runtime/speed-settings.ts` that works out which speed an
//! engine runs at, and which ones a model offers.
use tb_engine_api::{ObservedSpeed, SpeedTier};
use tb_js::json::number_text;
use tb_js::string::trim;
use tb_js::{Value, json, obj, re};
use tb_protocol::speed::{normalize_codex_service_tier, normalize_omp_service_tier};

use crate::cli_model_discovery::{DiscoveredModel, DiscoveredModels, DiscoveredServiceTier};
use crate::config_text::non_empty;
use crate::instance_config::ConfigFile;
use crate::model_choice::CatalogStatus;
use crate::omp_model_discovery::OmpModelCatalog;
use crate::settings::{or_null, revision, text};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TierOption {
    pub id: SpeedTier,
    label: String,
    description: Option<String>,
    cost_multiplier: Option<f64>,
    billing_impact: &'static str,
    pub eligible: bool,
    pub reason: Option<String>,
}

impl TierOption {
    fn new(id: SpeedTier, label: impl Into<String>) -> Self {
        let billing_impact = match id {
            SpeedTier::Flex => "lower",
            SpeedTier::Default => "standard",
            _ => "higher",
        };
        Self { id, label: label.into(), description: None, cost_multiplier: None, billing_impact, eligible: true, reason: None }
    }
    fn standard() -> Self {
        Self::new(SpeedTier::Default, "Standard")
    }
    /// The reason is kept only for a tier that cannot be chosen.
    fn eligible(self, eligible: bool, reason: impl FnOnce() -> String) -> Self {
        Self { eligible, reason: (!eligible).then(reason), ..self }
    }
    fn to_value(&self) -> Value {
        obj! {
            "id": self.id.as_str(), "label": self.label, "description" ?: self.description.as_ref(), "costMultiplier" ?: self.cost_multiplier,
            "billingImpact": self.billing_impact, "eligible": self.eligible, "reason" ?: self.reason.as_ref(),
        }
    }
}

/// `SpeedSettings`
#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    pub supported: bool,
    scope: &'static str,
    revision: String,
    engine: &'static str,
    pub model: String,
    configured: SpeedTier,
    pub effective: SpeedTier,
    effective_status: &'static str,
    pub reason: Option<String>,
    pub reason_code: Option<String>,
    capability_source: &'static str,
    pub tiers: Vec<TierOption>,
    active_turns: usize,
    pub live_observed: bool,
}

impl Snapshot {
    pub fn tier(&self, id: SpeedTier) -> Option<&TierOption> {
        self.tiers.iter().find(|tier| tier.id == id)
    }
    /// Also names what the tiers offer, which can change without the settings.
    pub fn revision(&self) -> String {
        let tiers: Value = self.tiers.iter().map(|tier| json!([tier.id.as_str(), tier.eligible])).collect();
        revision(&[self.revision.as_str().into(), self.supported.into(), tiers])
    }
    pub fn to_value(&self) -> Value {
        obj! {
            "supported": self.supported, "scope": self.scope, "revision": self.revision(), "engine": self.engine, "model": self.model,
            "configured": self.configured.as_str(), "effective": self.effective.as_str(), "effectiveStatus": self.effective_status,
            "reason" ?: self.reason.as_ref().filter(|reason| !reason.is_empty()), "reasonCode" ?: self.reason_code.as_ref(),
            "capabilitySource": self.capability_source, "tiers": self.tiers.iter().map(TierOption::to_value).collect::<Vec<_>>(),
            "activeTurns": self.active_turns, "liveObserved" ?: self.live_observed.then_some(true),
        }
    }
}

/// How the chosen speed turned out.
struct Outcome {
    effective: SpeedTier,
    status: &'static str,
    reason: Option<String>,
    code: Option<String>,
}

impl Outcome {
    fn new(effective: SpeedTier, status: &'static str) -> Self {
        Self { effective, status, reason: None, code: None }
    }
    fn because(self, code: Option<&str>, reason: Option<String>) -> Self {
        Self { code: code.map(str::to_owned), reason, ..self }
    }
}

const WORKER_DEFERRED: &str = "worker_deferred";

/// Claude Code's own `fast_mode_disabled_reason` values (2.1.337 schema). Account and provider answers block
/// enabling Fast; the rest describe a check that has not settled or the SDK opt-in, which TaroBird supplies.
/// `(code, blocks enabling)`
fn classify_claude_disabled_reason(reason: Option<&str>) -> (Option<&'static str>, bool) {
    let Some(reason) = non_empty(reason) else { return (None, false) };
    let lower = reason.to_lowercase();
    let (code, blocks) = match &*lower {
        "extra_usage_disabled" | "free" => ("billing_unavailable", true),
        "preference" => ("org_disabled", true),
        "model_not_allowed" => ("model_unsupported", true),
        "not_first_party" | "disabled_by_env" => ("cli_capability_unavailable", true),
        "sdk_opt_in_required" => ("sdk_opt_in_required", false),
        "pending" | "network_error" | "unknown" => ("session_fallback", false),
        lower if re!("org|enterprise|admin|policy|disabled_by").test(lower) => ("org_disabled", true),
        lower if re!("billing|credit|extra_usage|plan|subscription|payment").test(lower) => ("billing_unavailable", true),
        lower if re!("rate_limit|throttl").test(lower) => ("rate_limited", true),
        lower if lower.contains("cooldown") => ("cooldown", true),
        _ => ("session_fallback", false),
    };
    (Some(code), blocks)
}

/// Readable text for native answers the client shows verbatim (codes it localizes keep the native code).
fn readable_claude_reason(reason: &str) -> &str {
    match &*reason.to_lowercase() {
        "model_not_allowed" => "The current Claude model is not in this organization's allowed models, so Fast mode is unavailable.",
        "not_first_party" => "Fast mode is not available on this Claude Code provider.",
        "disabled_by_env" => "Fast mode is disabled in this Claude Code environment.",
        _ => reason,
    }
}

fn find_codex_discovered_model<'a>(discovered: Option<&'a DiscoveredModels>, model: &str) -> Option<&'a DiscoveredModel> {
    let lower = trim(non_empty(Some(model))?).to_lowercase();
    discovered?.models.iter().find(|entry| entry.id.to_lowercase() == lower)
}

/// The name without the suffix of the long-context variant.
fn claude_base(model: &str) -> String {
    let model = trim(model).to_lowercase();
    model.strip_suffix("[1m]").unwrap_or(&model).to_owned()
}

fn find_claude_discovered_model<'a>(discovered: Option<&'a DiscoveredModels>, model: &str) -> Option<&'a DiscoveredModel> {
    let normalized = trim(non_empty(Some(model))?).to_lowercase();
    let base = claude_base(model);
    discovered?.models.iter().find(|entry| {
        let id = entry.id.to_lowercase();
        id == normalized || id == base || entry.resolved_model.as_ref().is_some_and(|resolved| resolved.to_lowercase() == base)
    })
}

fn claude_observed_matches_configured(discovered: Option<&DiscoveredModels>, configured_model: &str, observed_model: Option<&str>) -> bool {
    let Some(observed_model) = non_empty(observed_model).filter(|_| !configured_model.is_empty()) else { return true };
    if claude_base(configured_model) == claude_base(observed_model) {
        return true;
    }
    let entries = find_claude_discovered_model(discovered, configured_model).zip(find_claude_discovered_model(discovered, observed_model));
    entries.is_some_and(|(configured, observed)| configured.id == observed.id)
}

/// Native tiers that TaroBird knows, by their canonical name.
fn known_tiers<'a>(tiers: impl IntoIterator<Item = &'a DiscoveredServiceTier>) -> Vec<(SpeedTier, &'a DiscoveredServiceTier)> {
    let mut known: Vec<(SpeedTier, &DiscoveredServiceTier)> = Vec::new();
    for tier in tiers {
        let id = normalize_codex_service_tier(Some(&tier.id.as_str().into())).filter(|id| *id != SpeedTier::Default);
        if let Some(id) = id.filter(|id| !known.iter().any(|(other, _)| other == id)) {
            known.push((id, tier));
        }
    }
    known
}

fn tier_of<'a>(tiers: &[(SpeedTier, &'a DiscoveredServiceTier)], id: SpeedTier) -> Option<&'a DiscoveredServiceTier> {
    tiers.iter().find(|(known, _)| *known == id).map(|(_, tier)| *tier)
}

/// The first text that says something.
fn first_filled(candidates: [Option<&str>; 3]) -> String {
    candidates.into_iter().find_map(non_empty).unwrap_or_default().to_owned()
}

fn configured_model(config: &ConfigFile) -> &str {
    trim(text(config, "model").unwrap_or_default())
}

fn or(model: &str, other: &str) -> String {
    if model.is_empty() { other.to_owned() } else { model.to_owned() }
}

/// What every engine's snapshot is made from.
pub(crate) struct Input<'a> {
    pub config: &'a ConfigFile,
    pub observed: Option<&'a ObservedSpeed>,
    pub active_turns: usize,
}

pub(crate) fn codex_snapshot(input: &Input, discovered: Option<&DiscoveredModels>, default_model: Option<&str>, default_tier: Option<&str>) -> Snapshot {
    let Input { config, observed, active_turns } = *input;
    let configured = normalize_codex_service_tier(config.get("codexServiceTier")).unwrap_or(SpeedTier::Follow);
    let observed_model = observed.and_then(|observed| observed.model.as_deref());
    let discovered_default = discovered.and_then(|discovered| discovered.default_model.as_deref());
    let active_model = match (configured_model(config), non_empty(observed_model)) {
        ("", Some(observed_model)) => observed_model.to_owned(),
        (model, _) => first_filled([Some(model), default_model, discovered_default]),
    };
    let matched = find_codex_discovered_model(discovered, &active_model);
    let tier = |name: Option<&str>| normalize_codex_service_tier(name.map(Value::from).as_ref());
    let cli_default =
        tier(default_tier).or_else(|| tier(matched.and_then(|matched| matched.default_service_tier.as_ref()?.as_deref()))).unwrap_or(SpeedTier::Default);
    let has_metadata = discovered.is_some_and(|discovered| discovered.has_speed_metadata);

    // Gather all native tiers advertised across the installed CLI catalog so we can
    // present both eligible tiers and explicit model-ineligibility reasons.
    let rows = discovered.filter(|_| has_metadata).map(|discovered| discovered.models.as_slice()).unwrap_or_default();
    let catalog_tiers = known_tiers(rows.iter().filter_map(|row| row.service_tiers.as_ref()).flatten());
    let model_tiers = known_tiers(matched.and_then(|matched| matched.service_tiers.as_ref()).into_iter().flatten());

    let mut tiers = vec![TierOption::standard()];
    if has_metadata {
        for id in [SpeedTier::Priority, SpeedTier::Ultrafast, SpeedTier::Flex] {
            let Some(native) = tier_of(&model_tiers, id).or_else(|| tier_of(&catalog_tiers, id)) else { continue };
            let eligible = matched.is_none() || tier_of(&model_tiers, id).is_some();
            let option = TierOption { description: native.description.clone(), ..TierOption::new(id, &*native.name) };
            tiers.push(option.eligible(eligible, || format!("{} does not offer {}.", or(&active_model, "Current model"), native.name)));
        }
    } else {
        // Older Codex CLI or discovery unavailable: preserve legacy Fast toggle without fabricating Ultrafast.
        tiers.push(TierOption::new(SpeedTier::Priority, "Fast"));
        if configured == SpeedTier::Ultrafast {
            tiers.push(TierOption::new(configured, "Ultrafast").eligible(false, || "Codex CLI did not advertise per-model service tiers.".to_owned()));
        }
    }

    let requested = if configured == SpeedTier::Follow { cli_default } else { configured };
    let label = |id: SpeedTier| tiers.iter().find(|tier| tier.id == id).map_or_else(|| id.as_str().to_owned(), |tier| tier.label.clone());
    let live = observed.filter(|observed| {
        let same_model =
            observed.model.as_deref().is_none_or(|model| model.is_empty() || active_model.is_empty() || model.to_lowercase() == active_model.to_lowercase());
        observed.live
            && same_model
            && (observed.configured.unwrap_or(SpeedTier::Follow) == configured
                || (configured == SpeedTier::Follow && observed.configured == Some(cli_default))
                || observed.reason_code.as_deref() == Some(WORKER_DEFERRED))
    });
    let outcome = if let Some(live) = live {
        let effective = live.effective.unwrap_or(SpeedTier::Default);
        let status = live.effective_status.unwrap_or(if effective == SpeedTier::Default { "off" } else { "active" });
        let code = live.reason_code.as_deref();
        let reason = if code == Some(WORKER_DEFERRED) {
            Some("New speed setting is saved and will apply once active Codex work finishes.".to_owned())
        } else if status == "fallback" && requested != SpeedTier::Default {
            Some(format!("Codex fell back to Standard because {} does not support {}.", or(&active_model, "the current model"), label(requested)))
        } else {
            None
        };
        Outcome::new(effective, status).because(code, reason)
    } else if requested == SpeedTier::Default {
        Outcome::new(SpeedTier::Default, "off").because((!has_metadata).then_some("cli_capability_unavailable"), None)
    } else if has_metadata && matched.is_some() {
        if tier_of(&model_tiers, requested).is_some() {
            Outcome::new(requested, "active")
        } else {
            let code = if model_tiers.is_empty() { "model_unsupported" } else { "tier_unsupported_for_model" };
            let reason = format!("{} does not support {}; Codex falls back to Standard.", or(&active_model, "Current model"), label(requested));
            Outcome::new(SpeedTier::Default, "fallback").because(Some(code), Some(reason))
        }
    } else {
        let reason = "Installed Codex CLI capability catalog is unavailable; effective tier will be confirmed by Codex at turn start.";
        Outcome::new(requested, "unverified").because(Some("cli_capability_unavailable"), Some(reason.to_owned()))
    };
    Snapshot {
        supported: true,
        scope: "bot",
        revision: revision(&["codex".into(), active_model.as_str().into(), configured.as_str().into(), or_null(config, "_clientSpeedRevision")]),
        engine: "codex",
        model: active_model,
        configured,
        effective: outcome.effective,
        effective_status: outcome.status,
        reason: outcome.reason,
        reason_code: outcome.code,
        capability_source: source(live.is_some(), has_metadata),
        tiers,
        active_turns,
        live_observed: live.is_some(),
    }
}

fn source(live: bool, has_metadata: bool) -> &'static str {
    match (live, has_metadata) {
        (true, _) => "live_session",
        (_, true) => "cli_catalog",
        _ => "fallback",
    }
}

pub(crate) fn claude_snapshot(input: &Input, discovered: Option<&DiscoveredModels>) -> Snapshot {
    let Input { config, observed, active_turns } = *input;
    let configured = match config.get("claudeFastMode").and_then(Value::as_bool) {
        Some(true) => SpeedTier::Fast,
        Some(false) => SpeedTier::Default,
        None => SpeedTier::Follow,
    };
    let configured_model = configured_model(config);
    let observed_model = observed.and_then(|observed| observed.model.as_deref());
    let active_model = first_filled([Some(configured_model), observed_model, discovered.and_then(|discovered| discovered.default_model.as_deref())]);
    let observed_state = observed.and_then(|observed| observed.fast_mode_state_on);
    let has_metadata = discovered.is_some_and(|discovered| discovered.has_speed_metadata) || observed_state.is_some();
    let supports_fast_mode = if !has_metadata {
        None
    } else if active_model.is_empty() {
        Some(discovered.and_then(|discovered| discovered.default_supports_fast_mode).unwrap_or(false))
    } else {
        find_claude_discovered_model(discovered, &active_model).map(|matched| matched.supports_fast_mode == Some(true))
    };

    // An ended process's native answer (kept by the adapter) for the same model. A refusal there outranks the
    // startup handshake, which answers before Claude Code's own account check returns.
    let same_model = claude_observed_matches_configured(discovered, configured_model, observed_model);
    let native = observed.filter(|observed| observed.live || (observed_state.is_some() && same_model));
    let native_reason = native.and_then(|native| native.fast_mode_disabled_reason.as_deref());
    let raw_reason = native_reason.or_else(|| discovered.and_then(|discovered| discovered.fast_mode_disabled_reason.as_deref()));
    let (code, blocks_enable) = classify_claude_disabled_reason(raw_reason);
    let readable_reason = non_empty(raw_reason).map(|reason| readable_claude_reason(reason).to_owned());

    let snapshot = |outcome: Outcome, live: bool, tiers: Vec<TierOption>| Snapshot {
        supported: true,
        scope: "bot",
        revision: revision(&["claude".into(), active_model.as_str().into(), configured.as_str().into(), or_null(config, "_clientSpeedRevision")]),
        engine: "claude",
        model: active_model.clone(),
        configured,
        effective: outcome.effective,
        effective_status: outcome.status,
        reason: outcome.reason,
        reason_code: outcome.code,
        capability_source: source(live, has_metadata),
        tiers,
        active_turns,
        live_observed: live,
    };

    // Older Claude CLI answered initialize without any fast_mode / supportsFastMode fields.
    if discovered.is_some() && !has_metadata {
        let reason = || "Installed Claude Code CLI does not advertise Fast mode.".to_owned();
        let chosen = configured == SpeedTier::Fast;
        let tiers = if chosen { vec![TierOption::standard(), TierOption::new(configured, "Fast").eligible(false, reason)] } else { Vec::new() };
        let outcome = Outcome::new(SpeedTier::Default, if chosen { "fallback" } else { "off" }).because(Some("cli_capability_unavailable"), Some(reason()));
        return Snapshot { supported: false, capability_source: "cli_catalog", ..snapshot(outcome, false, tiers) };
    }

    let fast_eligible = !blocks_enable && supports_fast_mode != Some(false);
    let ineligible_reason = if blocks_enable {
        readable_reason.clone()
    } else {
        (supports_fast_mode == Some(false)).then(|| format!("{} does not support Fast mode.", or(&active_model, "Current Claude model")))
    };
    let fast = TierOption {
        description: Some("Faster output using Claude Fast mode (higher token usage and separate prompt cache).".to_owned()),
        eligible: fast_eligible,
        reason: ineligible_reason.clone(),
        ..TierOption::new(SpeedTier::Fast, "Fast")
    };
    let tiers = vec![TierOption::standard(), fast];

    let live = observed.filter(|observed| {
        observed.live && same_model && (observed.configured == Some(configured) || observed.reason_code.as_deref() == Some(WORKER_DEFERRED))
    });
    if live.is_some_and(|state| state.reason_code.as_deref() == Some(WORKER_DEFERRED) && state.effective_status == Some("unverified"))
        && observed_state.is_none()
    {
        let outcome = Outcome::new(configured, "unverified").because(Some(WORKER_DEFERRED), None);
        return snapshot(outcome, false, tiers);
    }
    if let Some((live, state_on)) = live.zip(observed_state) {
        let running = if state_on { Outcome::new(SpeedTier::Fast, "active") } else { Outcome::new(SpeedTier::Default, "off") };
        let outcome = if live.reason_code.as_deref() == Some(WORKER_DEFERRED) {
            running.because(Some(WORKER_DEFERRED), Some("New Fast mode setting is saved and will apply once active Claude background tasks finish.".to_owned()))
        } else if configured == SpeedTier::Fast && !state_on {
            let code = if blocks_enable { code } else { Some(if supports_fast_mode == Some(false) { "model_unsupported" } else { "session_fallback" }) };
            let reason = readable_reason.or(ineligible_reason).unwrap_or_else(|| "Claude Fast mode is off for the active session.".to_owned());
            Outcome::new(SpeedTier::Default, "fallback").because(code, Some(reason))
        } else if state_on || code.is_none() {
            running
        } else {
            running.because(code, readable_reason)
        };
        return snapshot(outcome, true, tiers);
    }
    let outcome = if configured == SpeedTier::Fast {
        if !has_metadata {
            let reason = "Claude Code capability check is unavailable; --settings fastMode=true will be passed at worker launch.";
            Outcome::new(configured, "unverified").because(Some("cli_capability_unavailable"), Some(reason.to_owned()))
        } else if !fast_eligible {
            Outcome::new(SpeedTier::Default, "fallback").because(if blocks_enable { code } else { Some("model_unsupported") }, ineligible_reason)
        } else {
            // Nothing native has confirmed Fast for this conversation yet. Claude Code checks the account
            // asynchronously, so only the next turn's system/init and result can say whether it applies.
            let reason = "Fast mode is saved. Claude Code confirms whether it applies when the next task starts.";
            Outcome::new(configured, "unverified").because(Some("no_live_session"), Some(reason.to_owned()))
        }
    } else {
        let off = Outcome::new(SpeedTier::Default, "off");
        if !has_metadata {
            off.because(Some("cli_capability_unavailable"), None)
        } else if blocks_enable {
            off.because(code, readable_reason)
        } else if supports_fast_mode == Some(false) {
            off.because(Some("model_unsupported"), ineligible_reason)
        } else if code == Some("sdk_opt_in_required") {
            off.because(code, Some("Non-interactive Claude Code sessions default to off until Fast mode is explicitly enabled.".to_owned()))
        } else {
            off.because(code, readable_reason.filter(|_| code.is_some()))
        }
    };
    snapshot(outcome, false, tiers)
}

pub(crate) fn omp_snapshot(input: &Input, catalog: &OmpModelCatalog, conversation: bool) -> Snapshot {
    let Input { config, observed, active_turns } = *input;
    let bot_default = normalize_omp_service_tier(config.get("ompServiceTier")).unwrap_or(SpeedTier::Follow);
    let configured = observed.filter(|_| conversation).and_then(|observed| observed.configured).unwrap_or(bot_default);
    let configured_model = configured_model(config);
    let observed_model = observed.and_then(|observed| observed.model.as_deref());
    let active_model = first_filled([Some(configured_model), observed_model, catalog.default_model.as_deref()]);
    let model_or = |other: &str| or(&active_model, other);
    let live = observed.filter(|observed| observed.live && (configured_model.is_empty() || Some(configured_model) == observed_model));
    let metadata = catalog.speed_by_model.get(&active_model).filter(|_| !active_model.is_empty());
    let live_tiers = live.and_then(|live| live.service_tiers.as_ref());
    let service_tiers = live_tiers.or_else(|| metadata.and_then(|metadata| metadata.service_tiers.as_ref())).map(Vec::as_slice).unwrap_or_default();
    let offers = |tier: &str| service_tiers.iter().any(|offered| offered == tier);
    let costs = live.and_then(|live| live.service_tier_cost.as_ref()).or_else(|| metadata.map(|metadata| &metadata.service_tier_cost));
    let cost = |tier: &str| costs.and_then(|costs| costs.iter().find(|(name, _)| name == tier)).map(|(_, cost)| *cost);
    let default_state = catalog.default_state.as_ref();
    let is_default_model = Some(active_model.as_str()) == catalog.default_model.as_deref() || (active_model.is_empty() && catalog.default_model.is_none());
    let model_state = default_state.filter(|_| is_default_model);
    let live_fast_supported = live.and_then(|live| live.fast_mode_supported);
    let fast_supported = live_fast_supported.or_else(|| model_state.and_then(|state| state.fast_mode_supported));
    let slow_supported = live
        .and_then(|live| live.slow_mode_supported)
        .or_else(|| model_state.and_then(|state| state.slow_mode_supported))
        .unwrap_or_else(|| cost("flex").is_some());

    let any_offers =
        |tier: &str| catalog.speed_by_model.values().any(|speed| speed.service_tiers.as_ref().is_some_and(|tiers| tiers.iter().any(|offered| offered == tier)));
    let any_priority = default_state.and_then(|state| state.fast_mode_supported) == Some(true) || any_offers("priority");
    let live_says = live
        .is_some_and(|live| live_fast_supported.is_some() || live.fast_mode_enabled.is_some() || live.slow_mode_supported.is_some() || live_tiers.is_some());
    let has_metadata = live_says || (catalog.status == CatalogStatus::Ready && (!catalog.speed_by_model.is_empty() || default_state.is_some()));

    // A cost of zero says nothing, as in the original.
    let priced = |id: SpeedTier, label: &str, with_cost: &dyn Fn(&str) -> String, without: &str| {
        let cost = cost(id.as_str()).filter(|cost| *cost != 0.0 && !cost.is_nan());
        let description = cost.map_or_else(|| without.to_owned(), |cost| with_cost(&number_text(cost)));
        TierOption { description: Some(description), cost_multiplier: cost, ..TierOption::new(id, label) }
    };
    let mut tiers = vec![TierOption::standard()];
    let priority_eligible = fast_supported.unwrap_or_else(|| offers("priority"));
    let fast_active = live.and_then(|live| live.fast_mode_active) == Some(true);
    if fast_supported.is_some() || priority_eligible || any_priority || configured == SpeedTier::Priority || fast_active {
        let option = priced(SpeedTier::Priority, "Fast", &|cost| format!("Priority service tier ({cost}x usage)."), "Priority service tier (higher usage).");
        tiers.push(option.eligible(priority_eligible, || format!("{} does not offer Fast (priority) tier.", model_or("Current model"))));
    }
    let no_ultrafast_command = live.and_then(|live| live.supports_ultrafast_command) == Some(false);
    let ultrafast_eligible = offers("ultrafast") && !no_ultrafast_command;
    if offers("ultrafast") || any_offers("ultrafast") || configured == SpeedTier::Ultrafast {
        let option =
            priced(SpeedTier::Ultrafast, "Ultrafast", &|cost| format!("Ultrafast service tier ({cost}x usage)."), "Ultrafast service tier (higher usage).");
        tiers.push(option.eligible(ultrafast_eligible, || {
            if offers("ultrafast") {
                "This OMP session does not expose the /ultrafast command.".to_owned()
            } else {
                format!("{} does not offer Ultrafast tier.", model_or("Current model"))
            }
        }));
    }
    if slow_supported || configured == SpeedTier::Flex {
        let label = if cost("flex").is_some() { "Slow (Flex)" } else { "Slow" };
        let option = priced(
            SpeedTier::Flex,
            label,
            &|cost| format!("Flex tier ({cost}x usage, higher latency)."),
            "Lower-priority / flex tier (lower cost, higher latency).",
        );
        tiers.push(option.eligible(slow_supported, || format!("{} does not support Slow mode.", model_or("Current model"))));
    }

    let any_eligible = priority_eligible || ultrafast_eligible || slow_supported;
    let no_controls = |model: String| format!("{model} has no native service-tier controls in OMP.");
    let outcome = if let Some(live) = live {
        let (effective, status, code) = (live.effective.unwrap_or(SpeedTier::Default), live.effective_status.unwrap_or("off"), live.reason_code.as_deref());
        let running = Outcome::new(effective, status);
        if status == "fallback" {
            let label = tiers.iter().find(|tier| tier.id == configured).map_or(configured.as_str(), |tier| &tier.label);
            let reason = if code == Some("session_fallback") {
                "OMP did not activate the selected speed.".to_owned()
            } else {
                format!("{} does not support {label}; OMP is running at Standard speed.", model_or("Current model"))
            };
            running.because(code, Some(reason))
        } else if !any_eligible {
            running.because(Some("model_unsupported"), Some(no_controls(model_or("Current model"))))
        } else {
            running.because(code, None)
        }
    } else if !has_metadata {
        let chosen = !matches!(configured, SpeedTier::Follow | SpeedTier::Default);
        let effective = if configured == SpeedTier::Follow { SpeedTier::Default } else { configured };
        Outcome::new(effective, if chosen { "unverified" } else { "off" })
            .because(Some("cli_capability_unavailable"), Some("OMP capability catalog is unavailable.".to_owned()))
    } else if matches!(configured, SpeedTier::Follow | SpeedTier::Default) {
        let off = Outcome::new(SpeedTier::Default, "off");
        if any_eligible || active_model.is_empty() { off } else { off.because(Some("model_unsupported"), Some(no_controls(active_model.clone()))) }
    } else {
        let chosen = tiers.iter().find(|tier| tier.id == configured);
        if chosen.is_some_and(|chosen| chosen.eligible) {
            Outcome::new(configured, "active")
        } else {
            let code = if any_eligible { "tier_unsupported_for_model" } else { "model_unsupported" };
            let reason =
                chosen.and_then(|chosen| chosen.reason.clone()).unwrap_or_else(|| format!("{} does not support {configured}.", model_or("Current model")));
            Outcome::new(SpeedTier::Default, "fallback").because(Some(code), Some(reason))
        }
    };
    let scope = if conversation { "conversation" } else { "bot" };
    let supported = has_metadata || configured != SpeedTier::Follow;
    Snapshot {
        supported,
        scope,
        revision: revision(&[
            "omp".into(),
            scope.into(),
            active_model.as_str().into(),
            configured.as_str().into(),
            outcome.effective.as_str().into(),
            outcome.status.into(),
            or_null(config, "_clientSpeedRevision"),
        ]),
        engine: "omp",
        model: active_model,
        configured,
        effective: outcome.effective,
        effective_status: outcome.status,
        reason: outcome.reason,
        reason_code: outcome.code,
        capability_source: source(live.is_some(), has_metadata),
        tiers: if supported { tiers } else { Vec::new() },
        active_turns,
        live_observed: live.is_some(),
    }
}
