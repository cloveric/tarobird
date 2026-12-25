//! `src/bus/bus-config.ts`: the `bus` part of a Bot's `config.json`.
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{Value, fs, hash, json, path};
use tb_protocol::config_file_schema::config_file_schema;

/// `BusConfig["peers"]`
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BusPeers {
    /// `"*"`
    All,
    Listed(Vec<String>),
    /// `false`
    Nobody,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BusConfig {
    pub peers: BusPeers,
    pub max_depth: i64,
    pub port: i64,
    pub secret: String,
    pub parallel: Vec<String>,
    pub chain: Vec<String>,
    pub verifier: Option<String>,
    pub crew: Option<BusCrewConfig>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BusCrewRoles {
    pub researcher: String,
    pub analyst: String,
    pub writer: String,
    pub reviewer: String,
}

/// An enabled `research-report` crew; anything else is no crew.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BusCrewConfig {
    pub coordinator: String,
    pub roles: BusCrewRoles,
    pub max_research_questions: i64,
    pub max_revision_rounds: i64,
}

const DEFAULT_MAX_DEPTH: i64 = 3;

fn name(value: Option<&Value>, key: &str) -> Option<String> {
    let name = trim(value?.str_prop(key)?);
    (!name.is_empty()).then(|| name.to_owned())
}

/// `Math.trunc` of a number that passes `accept`.
fn whole(value: &Value, key: &str, accept: impl Fn(f64) -> bool) -> Option<i64> {
    value.f64_prop(key).filter(|number| number.is_finite() && accept(*number)).map(|number| number.trunc() as i64)
}

fn parse_crew_config(raw: Option<&Value>) -> Option<BusCrewConfig> {
    let raw = raw?;
    let roles = raw.prop("roles");
    if raw.bool_prop("enabled") != Some(true) || raw.str_prop("workflow") != Some("research-report") {
        return None;
    }
    let coordinator = name(Some(raw), "coordinator")?;
    let roles = BusCrewRoles {
        researcher: name(roles, "researcher")?,
        analyst: name(roles, "analyst")?,
        writer: name(roles, "writer")?,
        reviewer: name(roles, "reviewer")?,
    };
    let participants = [&coordinator, &roles.researcher, &roles.analyst, &roles.writer, &roles.reviewer];
    if participants.iter().enumerate().any(|(index, name)| participants[..index].contains(name)) {
        return None;
    }
    Some(BusCrewConfig {
        max_research_questions: whole(raw, "maxResearchQuestions", |count| count > 0.0).unwrap_or(5),
        max_revision_rounds: whole(raw, "maxRevisionRounds", |count| count >= 0.0).unwrap_or(1),
        coordinator,
        roles,
    })
}

fn new_secret() -> String {
    hash::random_hex(16)
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().filter_map(|item| item.as_str().map(str::to_owned)).collect()
}

pub fn parse_bus_config(raw: Option<&Value>) -> Option<BusConfig> {
    let raw = raw?;
    if raw == &Value::Bool(true) {
        return Some(BusConfig {
            peers: BusPeers::All,
            max_depth: DEFAULT_MAX_DEPTH,
            port: 0,
            secret: new_secret(),
            parallel: Vec::new(),
            chain: Vec::new(),
            verifier: None,
            crew: None,
        });
    }
    // An array is an object without `peers`.
    let peers = match raw.as_object()?.get("peers") {
        None | Some(Value::Bool(false)) => return None,
        Some(Value::Bool(true)) => BusPeers::All,
        Some(Value::String(all)) if all == "*" => BusPeers::All,
        Some(listed @ Value::Array(_)) => {
            let names = texts(listed);
            if names.is_empty() {
                return None;
            }
            BusPeers::Listed(names)
        }
        Some(_) => BusPeers::Nobody,
    };
    Some(BusConfig {
        peers,
        max_depth: whole(raw, "maxDepth", |depth| depth > 0.0).unwrap_or(DEFAULT_MAX_DEPTH),
        port: whole(raw, "port", |port| port >= 0.0).unwrap_or(0),
        secret: raw.str_prop("secret").filter(|secret| !secret.is_empty()).map_or_else(new_secret, str::to_owned),
        parallel: raw.prop("parallel").map(texts).unwrap_or_default(),
        chain: raw.prop("chain").map(texts).unwrap_or_default(),
        verifier: name(Some(raw), "verifier"),
        crew: parse_crew_config(raw.prop("crew")),
    })
}

/// `None` also for a file that is missing or not a valid configuration.
pub async fn load_bus_config(state_dir: &str) -> Option<BusConfig> {
    let raw = fs::read_text(path::join(&[state_dir, "config.json"])).await.ok()?;
    let config = config_file_schema().ok(&json::parse(&raw).ok()?)?;
    parse_bus_config(config.prop("bus"))
}

pub fn is_peer_allowed(bus_config: &BusConfig, peer_name: &str) -> bool {
    match &bus_config.peers {
        BusPeers::All => true,
        BusPeers::Listed(names) => names.iter().any(|name| name == peer_name),
        BusPeers::Nobody => false,
    }
}
