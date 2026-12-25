//! MCP connector definitions a Bot shares with the user's own Harness, and the
//! ones it made itself.
use std::collections::BTreeSet;

use tb_js::json::{self, Map, ValueExt};
use tb_js::object_order::ordered;
use tb_js::string::compare_code_units;
use tb_js::{Value, path, re};

use super::home::{ensure_real_private_directory, remove_if_exists};
use crate::disk::{Done, lstat, read, write_private_file_atomically};

const MCP_CONNECTOR_UNIT: &str = "mcp_connector";
const SHARED_MCP_KEYS_FILE: &str = ".tarobot-shared-mcp-keys.json";
const LAST_MCP_HOME_FILE: &str = "dsh-mcp-last-home.json";

type Connections = Map<String, Value>;

/// A readable storage file. Objects list their keys as JavaScript does.
struct Document {
    doc: Map<String, Value>,
    connections: Connections,
    is_symlink: bool,
    /// The version in the `unit` header.
    unit: Option<i64>,
    version: Option<i64>,
}

fn connector_version(value: Option<&Value>) -> Option<i64> {
    value.and_then(json::safe_integer).filter(|version| *version >= 0)
}

/// `Ok(None)` is a missing file, `Err(())` one that must not be touched.
fn read_mcp_connector_document(file: &str) -> Result<Option<Document>, ()> {
    let is_symlink = match lstat(file) {
        Ok(info) if info.is_link || info.is_file => info.is_link,
        Err(error) if error.is(&["ENOENT"]) => return Ok(None),
        _ => return Err(()),
    };
    let parsed = read(file).ok().and_then(|raw| json::parse(&String::from_utf8_lossy(&raw)).ok()).ok_or(())?;
    let Value::Object(doc) = ordered(parsed) else { return Err(()) };
    let unit = match doc.get("unit") {
        None => None,
        Some(header) if header.str_prop("name") == Some(MCP_CONNECTOR_UNIT) => Some(connector_version(header.prop("version")).ok_or(())?),
        Some(_) => return Err(()),
    };
    let connections = match doc.get("tables") {
        None if unit.is_none() => None,
        Some(Value::Object(tables)) => tables.get("connections"),
        _ => return Err(()),
    };
    let connections = match connections {
        None => Connections::new(),
        Some(Value::Object(connections)) => connections.clone(),
        Some(_) => return Err(()),
    };
    let version = unit.or_else(|| connector_version(doc.get("version")));
    Ok(Some(Document { doc, connections, is_symlink, unit, version }))
}

fn sorted(mut texts: Vec<String>) -> Vec<String> {
    texts.sort_by(|a, b| compare_code_units(a, b));
    texts
}

fn read_json(file: &str) -> Option<Value> {
    json::parse(&String::from_utf8_lossy(&read(file).ok()?)).ok()
}

fn read_tracked_shared_mcp_keys(home: &str) -> Vec<String> {
    let Some(Value::Array(keys)) = read_json(&path::join(&[home, SHARED_MCP_KEYS_FILE])) else { return Vec::new() };
    let keys: BTreeSet<String> = keys.iter().filter_map(Value::as_str).map(str::to_owned).collect();
    sorted(keys.into_iter().collect())
}

fn write_tracked_shared_mcp_keys(home: &str, keys: &[String]) -> Done {
    let file = path::join(&[home, SHARED_MCP_KEYS_FILE]);
    remove_if_exists(&file)?;
    if keys.is_empty() {
        return Ok(());
    }
    write_private_file_atomically(&file, format!("{}\n", json::stringify(&Value::from(keys.to_vec()))).as_bytes())
}

fn read_last_mcp_home_name(state_dir: &str) -> Option<String> {
    let parsed = read_json(&path::join(&[state_dir, LAST_MCP_HOME_FILE]))?;
    let name = parsed.str_prop("homeName")?;
    (!name.is_empty() && path::basename(name) == name && name != "." && name != "..").then(|| name.to_owned())
}

fn write_last_mcp_home_name(state_dir: &str, home_name: &str) -> Done {
    let file = path::join(&[state_dir, LAST_MCP_HOME_FILE]);
    remove_if_exists(&file)?;
    write_private_file_atomically(&file, format!("{}\n", json::stringify(&serde_json::json!({ "homeName": home_name }))).as_bytes())
}

fn legacy_private_home_names(state_dir: &str, current: &str) -> Vec<String> {
    let entries = std::fs::read_dir(state_dir).into_iter().flatten().flatten();
    let directories = entries.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()));
    let names = directories.map(|entry| entry.file_name().to_string_lossy().into_owned());
    sorted(names.filter(|name| name != current && (name == "dsh-home" || re!(r"^dsh-desktop-home-[0-9a-f]{16}$").test(name))).collect())
}

pub(super) struct SyncInput<'a> {
    pub shared_home: &'a str,
    pub home: &'a str,
    pub state_dir: &'a str,
}

/// An error means the files stay as they are.
pub(super) fn sync_shared_mcp_connector_connections(input: &SyncInput) -> Result<(), ()> {
    let file_in = |home: &str| path::join(&[home, "storages", &format!("{MCP_CONNECTOR_UNIT}.json")]);
    let target_file = file_in(input.home);
    let shared = read_mcp_connector_document(&file_in(input.shared_home))?;
    let target = read_mcp_connector_document(&target_file)?;
    let target_version = target.as_ref().and_then(|target| target.version);
    let shared_version = shared.as_ref().and_then(|shared| shared.version);
    if target_version.zip(shared_version).is_some_and(|(target, shared)| target != shared) {
        return Ok(());
    }
    let mut version = target_version.or(shared_version);
    let mut unit = target.as_ref().and_then(|target| target.unit).or_else(|| shared.as_ref().and_then(|shared| shared.unit));

    let prev_shared_keys = read_tracked_shared_mcp_keys(input.home);
    let has_shared = shared.is_some();
    let shared_connections = shared.map(|shared| shared.connections).unwrap_or_default();
    let next_shared_keys = sorted(shared_connections.keys().cloned().collect());

    // When switching between web and desktop private homes, carry over any
    // Bot-owned connections (keys not sourced from the previous shared home).
    // Once `last_home_name` is recorded, switching homes treats it as
    // authoritative for Bot-owned connections so deletions and edits made in the
    // previously active home are never resurrected or reverted by a stale copy
    // left behind in the other home. Without a marker this is a one-time legacy
    // migration from an older release: symlinked files (manual shared links) are
    // skipped, keys present in the current shared home are tracked as shared so
    // later Desktop/Web deletions propagate, and remaining non-shared keys in
    // other legacy homes are carried conservatively (we cannot inspect the other
    // source's shared directory to distinguish manual copies from Bot-created keys).
    let current_home_name = path::basename(input.home);
    let last_home_name = read_last_mcp_home_name(input.state_dir);
    let switched_tracked_home = last_home_name.as_deref().is_some_and(|last| last != current_home_name);
    let previous_home_names = match &last_home_name {
        Some(last) if switched_tracked_home => vec![last.clone()],
        Some(_) => Vec::new(),
        None => legacy_private_home_names(input.state_dir, current_home_name),
    };
    let mut carried = Connections::new();
    let mut switched_authoritative = false;
    for previous_home_name in previous_home_names {
        let previous_home = path::join(&[input.state_dir, &previous_home_name]);
        let Ok(previous) = read_mcp_connector_document(&file_in(&previous_home)) else { continue };
        let previous_version = previous.as_ref().and_then(|previous| previous.version);
        if previous_version.zip(version).is_some_and(|(previous, version)| previous != version) {
            // Keep the last active home and both versions intact on a tracked switch.
            if switched_tracked_home {
                return Ok(());
            }
            continue;
        }
        switched_authoritative |= switched_tracked_home;
        let Some(previous) = previous else { continue };
        // A legacy symlinked mcp_connector.json points at a shared file rather than
        // Bot-owned connections; never carry its entries as Bot-owned.
        if last_home_name.is_none() && previous.is_symlink {
            continue;
        }
        let previous_shared = read_tracked_shared_mcp_keys(&previous_home);
        for (key, value) in previous.connections {
            if !previous_shared.contains(&key) && !shared_connections.contains_key(&key) && !carried.contains_key(&key) {
                carried.insert(key, value);
                // A Bot's native file can be the only source of a header on a switch.
                unit = unit.or(previous.unit);
                version = version.or(previous.version);
            }
        }
    }

    let unit_header = |version: i64| serde_json::json!({ "name": MCP_CONNECTOR_UNIT, "version": version });
    let projected_header = || {
        let mut header = Map::new();
        if let Some(unit) = unit {
            header.insert("unit".into(), unit_header(unit));
        } else if let Some(version) = version {
            header.insert("version".into(), version.into());
        }
        header
    };

    let next = match target {
        // Project the storage header and connections so DSH can open the private file
        // without inheriting the source's global state or unrelated tables.
        None => (has_shared || !carried.is_empty()).then(|| {
            let mut merged = carried;
            merged.extend(shared_connections);
            let mut doc = projected_header();
            doc.insert("tables".into(), serde_json::json!({ "connections": merged }));
            ordered(Value::Object(doc))
        }),
        Some(target) => {
            let mut merged = if switched_authoritative {
                // Switching back from another tracked home: the previously active home's
                // non-shared entries are authoritative (carries additions, edits, and deletions).
                carried
            } else {
                let mut own = target.connections;
                own.retain(|key, _| !prev_shared_keys.contains(key) || shared_connections.contains_key(key));
                for (key, value) in carried {
                    if !own.contains_key(&key) && !shared_connections.contains_key(&key) {
                        own.insert(key, value);
                    }
                }
                own
            };
            merged.extend(shared_connections);
            // A legacy link may point at shared storage. Preserve extra fields only in a private file.
            let mut candidate = if target.is_symlink { projected_header() } else { target.doc.clone() };
            if let (None, Some(unit)) = (target.unit, unit) {
                candidate.insert("unit".into(), unit_header(unit));
            }
            let mut tables = candidate.get("tables").and_then(Value::as_object).cloned().unwrap_or_default();
            tables.insert("connections".into(), Value::Object(merged));
            candidate.insert("tables".into(), Value::Object(tables));
            let candidate = ordered(Value::Object(candidate));
            (target.is_symlink || json::stringify(&candidate) != json::stringify(&Value::Object(target.doc))).then_some(candidate)
        }
    };

    if let Some(next) = next {
        ensure_real_private_directory(&path::join(&[input.home, "storages"])).map_err(drop)?;
        write_private_file_atomically(&target_file, format!("{}\n", json::stringify_pretty(&next)).as_bytes()).map_err(drop)?;
    }
    if next_shared_keys != prev_shared_keys {
        write_tracked_shared_mcp_keys(input.home, &next_shared_keys).map_err(drop)?;
    }
    if last_home_name.as_deref() != Some(current_home_name) {
        write_last_mcp_home_name(input.state_dir, current_home_name).map_err(drop)?;
    }
    Ok(())
}
