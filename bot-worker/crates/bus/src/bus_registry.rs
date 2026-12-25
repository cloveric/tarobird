//! `src/bus/bus-registry.ts`: `.bus-registry.json`, in which the Bots of one
//! computer find each other. Every Bot, also one that still runs the
//! TypeScript worker, reads and writes the same file.
use std::time::Duration;

use futures_util::future::join_all;
use indexmap::IndexMap;
use tb_js::fs::{self, Flag};
use tb_js::json::ValueExt;
use tb_js::object_order::order_map;
use tb_js::{JsError, Map, Res, Value, hash, json, obj, path, time};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::os;

use crate::bus_registry_schema::bus_registry_entry_schema;

#[derive(Clone, Debug, PartialEq)]
pub struct BusRegistryEntry {
    pub port: u16,
    pub pid: i64,
    pub secret: String,
    pub updated_at: String,
    /// Keys of a newer version, written back unchanged.
    pub extra: Map<String, Value>,
}

/// `instances` by name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BusRegistryData {
    pub instances: IndexMap<String, BusRegistryEntry>,
}

/// An entry of a list with its `name`.
#[derive(Clone, Debug, PartialEq)]
pub struct RegisteredInstance {
    pub name: String,
    pub entry: BusRegistryEntry,
}

impl BusRegistryEntry {
    fn read(value: &Value) -> Option<Self> {
        let Some(Value::Object(mut fields)) = bus_registry_entry_schema().ok(value) else { return None };
        let port = u16::try_from(json::safe_integer(&fields.shift_remove("port")?)?).ok()?;
        let pid = json::safe_integer(&fields.shift_remove("pid")?)?;
        let secret = fields.shift_remove("secret")?.as_str()?.to_owned();
        let updated_at = fields.shift_remove("updatedAt")?.as_str()?.to_owned();
        Some(Self { port, pid, secret, updated_at, extra: fields })
    }

    fn to_value(&self) -> Value {
        let mut value = obj! { "port": self.port, "pid": self.pid, "secret": self.secret.as_str(), "updatedAt": self.updated_at.as_str(), ..self.extra };
        value.as_object_mut().into_iter().for_each(order_map);
        value
    }
}

impl BusRegistryData {
    fn text(&self) -> String {
        let mut instances: Map<String, Value> = self.instances.iter().map(|(name, entry)| (name.clone(), entry.to_value())).collect();
        order_map(&mut instances);
        json::stringify_pretty(&obj! { "instances": instances }) + "\n"
    }
}

fn resolve_registry_path(channel_root: &str) -> String {
    path::join(&[channel_root, ".bus-registry.json"])
}

pub fn resolve_channel_root(state_dir: &str) -> String {
    path::dirname(state_dir)
}

pub async fn read_registry(channel_root: &str) -> Res<BusRegistryData> {
    let read = async {
        let data = json::parse(&fs::read_text(resolve_registry_path(channel_root)).await?)?;
        let entries: Vec<(String, &Value)> = match data.prop("instances") {
            Some(Value::Object(instances)) => instances.iter().map(|(name, entry)| (name.clone(), entry)).collect(),
            Some(Value::Array(instances)) => instances.iter().enumerate().map(|(index, entry)| (index.to_string(), entry)).collect(),
            _ => return Err(JsError::new("registry root must contain an object-valued instances field")),
        };
        let mut registry = BusRegistryData::default();
        for (name, entry) in entries {
            if let Some(entry) = BusRegistryEntry::read(entry) {
                registry.instances.insert(name, entry);
            }
        }
        Ok(registry)
    };
    match read.await {
        Err(error) if fs::is_missing(&error) => Ok(BusRegistryData::default()),
        Err(error) => Err(JsError::new(format!("Bus registry is unreadable: {}", error.message())).with_cause(error)),
        registry => registry,
    }
}

pub async fn register_instance(channel_root: &str, instance_name: &str, port: u16, secret: &str) -> Res {
    let (name, secret) = (instance_name.to_owned(), secret.to_owned());
    mutate_registry(channel_root, move |registry| {
        registry.instances.insert(name, BusRegistryEntry { port, pid: os::pid(), secret, updated_at: time::now_iso(), extra: Map::new() });
    })
    .await
}

pub async fn deregister_instance(channel_root: &str, instance_name: &str) -> Res {
    let name = instance_name.to_owned();
    mutate_registry(channel_root, move |registry| {
        registry.instances.shift_remove(&name);
    })
    .await
}

pub async fn lookup_instance(channel_root: &str, instance_name: &str) -> Res<Option<BusRegistryEntry>> {
    let Some(entry) = read_registry(channel_root).await?.instances.shift_remove(instance_name) else { return Ok(None) };
    Ok(is_instance_alive(&entry, Some(instance_name)).await.then_some(entry))
}

/// Ports that `fetch` refuses to connect to. A Bus on such a port has never
/// been visible to the other Bots.
const BLOCKED_PORTS: [u16; 82] = [
    1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102, 103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137,
    139, 143, 161, 179, 389, 427, 465, 512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993, 995, 1719, 1720, 1723,
    2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668, 6669, 6679, 6697, 10080,
];

/// True when a compatible Agent Bus server is actually listening on the
/// registered port and identifies as the expected instance.
///
/// Bare TCP connect is not enough — any unrelated local service binding the
/// same port would pass, and the caller would then POST the bus secret to a
/// stranger. So we do a quick HTTP GET /api/health and verify the response
/// is JSON with the historical fingerprint (kind="cc-telegram-bridge") and the
/// matching instance name. Keep the fingerprint stable for mixed-version local
/// peers; it identifies the Bus protocol, not a connection to Telegram.
///
/// 500ms timeout is plenty for localhost. On any failure (connect refused,
/// wrong port occupant, JSON mismatch) we return false and the caller treats
/// the entry as stale.
pub async fn is_instance_alive(entry: &BusRegistryEntry, expected_name: Option<&str>) -> bool {
    if entry.port == 0 || BLOCKED_PORTS.contains(&entry.port) {
        return false;
    }
    let probe = async {
        let response = crate::bus_http::client().get(format!("http://127.0.0.1:{}/api/health", entry.port)).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let body = json::parse(&String::from_utf8_lossy(&response.bytes().await.ok()?)).ok()?;
        let matches = body.str_prop("kind") == Some("cc-telegram-bridge")
            && body.str_prop("status") == Some("ok")
            && expected_name.is_none_or(|name| body.str_prop("instance") == Some(name));
        matches.then_some(())
    };
    matches!(tokio::time::timeout(Duration::from_millis(500), probe).await, Ok(Some(())))
}

pub async fn list_registered_instances(channel_root: &str) -> Res<Vec<RegisteredInstance>> {
    let registry = read_registry(channel_root).await?;
    Ok(registry.instances.into_iter().map(|(name, entry)| RegisteredInstance { name, entry }).collect())
}

/// Like `list_registered_instances` but drops entries whose bus server no
/// longer answers. Use for cross-instance delegation and UI — callers that need
/// a live target should never see a corpse.
pub async fn list_active_instances(channel_root: &str) -> Res<Vec<RegisteredInstance>> {
    let all = list_registered_instances(channel_root).await?;
    let alive = join_all(all.iter().map(|instance| is_instance_alive(&instance.entry, Some(&instance.name)))).await;
    Ok(all.into_iter().zip(alive).filter_map(|(instance, alive)| alive.then_some(instance)).collect())
}

/// Remove entries whose port no longer answers and whose registering process
/// has exited. Safe to call at startup before a fresh `register_instance`, to
/// keep `.bus-registry.json` from accumulating corpses.
///
/// One missed 500ms probe is not proof of exit: a busy or briefly blocked live
/// bot keeps its entry, and `list_active_instances`/`lookup_instance` keep
/// hiding it until it answers again. Probes run outside the registry lock;
/// under the lock a name is removed only while it still holds the exact probed
/// entry, so a concurrent re-registration is never deleted by a stale probe.
pub async fn prune_stale_instances(channel_root: &str) -> Res<usize> {
    let all = list_registered_instances(channel_root).await?;
    let stale = join_all(all.into_iter().map(|instance| async move {
        let stale = !is_instance_alive(&instance.entry, Some(&instance.name)).await && is_process_confirmed_dead(instance.entry.pid);
        stale.then_some(instance)
    }));
    let stale: Vec<RegisteredInstance> = stale.await.into_iter().flatten().collect();
    if stale.is_empty() {
        return Ok(0);
    }
    mutate_registry(channel_root, move |current| {
        let before = current.instances.len();
        for RegisteredInstance { name, entry } in &stale {
            if current.instances.get(name) == Some(entry) {
                current.instances.shift_remove(name);
            }
        }
        before - current.instances.len()
    })
    .await
}

/// Only ESRCH proves exit; EPERM means alive and anything else is unknown.
fn is_process_confirmed_dead(pid: i64) -> bool {
    os::probe(pid).is_err_and(|error| error.has_code("ESRCH"))
}

async fn mutate_registry<T: 'static>(channel_root: &str, mutate: impl FnOnce(&mut BusRegistryData) -> T + 'static) -> Res<T> {
    let registry_path = resolve_registry_path(channel_root);
    let (root, path) = (channel_root.to_owned(), registry_path.clone());
    let work = move || async move {
        fs::mkdir_all(&root, Some(0o700)).await?;
        let mut registry = read_registry(&root).await?;
        let result = mutate(&mut registry);
        let temp_path = format!("{path}.{}.tmp", hash::uuid());
        let write = async {
            fs::write(&temp_path, registry.text(), Some(0o600), Flag::Replace).await?;
            fs::sync_file(&temp_path).await?;
            fs::rename(&temp_path, &path).await
        };
        if let Err(error) = write.await {
            let _ = fs::unlink(&temp_path).await;
            return Err(error);
        }
        Ok(result)
    };
    with_file_mutex(&registry_path, work, FileMutexOptions::default()).await
}
