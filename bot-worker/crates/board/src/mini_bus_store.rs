//! `src/state/mini-bus-store.ts`
use std::rc::Rc;

use tb_js::json::{Value, ValueExt};
use tb_js::promise::Chain;
use tb_js::string::trim;
use tb_js::{Res, bail, obj, path, re, time, z};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::json_store::JsonStore;

use crate::mini_bus_store_schema::{MiniBusStoreState, mini_bus_store_state_schema};

pub use crate::mini_bus_store_schema::{MiniBusCrewOptions, MiniBusCrewRole, MiniBusGroupRecord, MiniBusPeerRecord};

#[derive(Clone, Debug)]
pub struct MiniBusPeerInput {
    pub name: String,
    pub chat_id: i64,
    pub message_thread_id: Option<i64>,
    pub conversation_key: String,
}

pub const MINI_BUS_CREW_ROLES: [MiniBusCrewRole; 4] =
    [MiniBusCrewRole::Researcher, MiniBusCrewRole::Analyst, MiniBusCrewRole::Writer, MiniBusCrewRole::Reviewer];
const DEFAULT_MINI_CREW_MAX_RESEARCH_QUESTIONS: f64 = 4.0;
const DEFAULT_MINI_CREW_MAX_REVISION_ROUNDS: f64 = 1.0;

pub fn resolve_mini_bus_store_path(state_dir: &str) -> String {
    path::join(&[state_dir, "mini-bus.json"])
}

pub fn normalize_mini_bus_peer_name(name: &str) -> Option<String> {
    let normalized = trim(name).to_lowercase();
    re!("^[a-z0-9][a-z0-9_-]{0,31}$").test(&normalized).then_some(normalized)
}

pub fn normalize_mini_bus_crew_role(role: &str) -> Option<MiniBusCrewRole> {
    let normalized = trim(role).to_lowercase();
    MINI_BUS_CREW_ROLES.into_iter().find(|role| role.as_str() == normalized)
}

fn normalize_name_list<S: AsRef<str>>(names: impl IntoIterator<Item = S>) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    for name in names.into_iter().filter_map(|name| normalize_mini_bus_peer_name(name.as_ref())) {
        if !list.contains(&name) {
            list.push(name);
        }
    }
    list
}

fn set_role(roles: &mut Vec<(MiniBusCrewRole, String)>, role: MiniBusCrewRole, name: String) {
    match roles.iter_mut().find(|(known, _)| *known == role) {
        Some(entry) => entry.1 = name,
        None => roles.push((role, name)),
    }
}

/// `normalizeGroup`, from an object the schema accepted.
fn normalize_group(group: &Value) -> MiniBusGroupRecord {
    let mut peers: Vec<MiniBusPeerRecord> = Vec::new();
    for peer in group.arr_prop("peers").into_iter().flatten().filter_map(Value::as_object) {
        let Some(name) = peer.get("name").and_then(Value::as_str).and_then(normalize_mini_bus_peer_name) else { continue };
        let mut record = MiniBusPeerRecord(peer.clone());
        record.0.insert("name".to_owned(), name.as_str().into());
        match peers.iter_mut().find(|known| known.name() == name) {
            Some(known) => *known = record,
            None => peers.push(record),
        }
    }
    let mut roles = Vec::new();
    for (role, name) in group.obj_prop("roles").into_iter().flatten() {
        if let Some(role) = normalize_mini_bus_crew_role(role)
            && let Some(name) = name.as_str().and_then(normalize_mini_bus_peer_name)
        {
            set_role(&mut roles, role, name);
        }
    }
    let names = |key: &str| normalize_name_list(group.arr_prop(key).into_iter().flatten().filter_map(Value::as_str));
    let option = |key: &str| group.prop("crew")?.f64_prop(key).filter(|value| value.is_finite());
    MiniBusGroupRecord {
        peers,
        parallel: names("parallel"),
        chain: names("chain"),
        verifier: group.str_prop("verifier").and_then(normalize_mini_bus_peer_name),
        roles,
        crew: MiniBusCrewOptions {
            max_research_questions: option("maxResearchQuestions").filter(|value| *value > 0.0).map_or(DEFAULT_MINI_CREW_MAX_RESEARCH_QUESTIONS, f64::trunc),
            max_revision_rounds: option("maxRevisionRounds").filter(|value| *value >= 0.0).map_or(DEFAULT_MINI_CREW_MAX_REVISION_ROUNDS, f64::trunc),
        },
    }
}

fn parse_mini_bus_store_state(value: Value) -> Res<MiniBusStoreState> {
    match mini_bus_store_state_schema().safe_parse(Some(&value)) {
        Ok(state) => {
            let state = state.unwrap_or_default();
            let groups = state.obj_prop("groups").into_iter().flatten();
            Ok(MiniBusStoreState { groups: groups.map(|(chat_id, group)| (chat_id.clone(), normalize_group(group))).collect() })
        }
        Err(issues) => bail!("invalid mini bus store state: {}", z::zod_error(&issues).message()),
    }
}

fn find_group(state: &MiniBusStoreState, chat_id: i64) -> Option<&MiniBusGroupRecord> {
    let key = chat_id.to_string();
    state.groups.iter().find(|(known, _)| *known == key).map(|(_, group)| group)
}

/// `state.groups[chatId]`, created if it is not there.
fn group_mut(state: &mut MiniBusStoreState, chat_id: i64) -> &mut MiniBusGroupRecord {
    let key = chat_id.to_string();
    let groups = &mut state.groups;
    let index = groups.iter().position(|(known, _)| *known == key).unwrap_or_else(|| {
        groups.push((key, normalize_group(&Value::Null)));
        groups.len() - 1
    });
    &mut groups[index].1
}

struct Inner {
    store: JsonStore<MiniBusStoreState>,
    file_path: String,
    writes: Chain,
}

#[derive(Clone)]
pub struct MiniBusStore(Rc<Inner>);

impl MiniBusStore {
    pub fn new(state_dir: &str) -> Self {
        let file_path = resolve_mini_bus_store_path(state_dir);
        let store = JsonStore::new(file_path.clone(), parse_mini_bus_store_state);
        Self(Rc::new(Inner { store, file_path, writes: Chain::new() }))
    }

    pub async fn list_peers(&self, chat_id: i64) -> Res<Vec<MiniBusPeerRecord>> {
        Ok(self.get_group(chat_id).await?.peers)
    }

    /// An empty group if there is none.
    pub async fn get_group(&self, chat_id: i64) -> Res<MiniBusGroupRecord> {
        let state = self.0.store.read(MiniBusStoreState::default()).await?;
        Ok(find_group(&state, chat_id).cloned().unwrap_or_else(|| normalize_group(&Value::Null)))
    }

    pub async fn get_peer(&self, chat_id: i64, name: &str) -> Res<Option<MiniBusPeerRecord>> {
        let Some(name) = normalize_mini_bus_peer_name(name) else { return Ok(None) };
        Ok(self.list_peers(chat_id).await?.into_iter().find(|peer| peer.name() == name))
    }

    pub async fn upsert_peer(&self, input: MiniBusPeerInput) -> Res<MiniBusPeerRecord> {
        let Some(name) = normalize_mini_bus_peer_name(&input.name) else { bail!("invalid mini bus peer name") };
        self.enqueue_write(move |state| {
            let group = group_mut(state, input.chat_id);
            let timestamp = time::now_iso();
            let existing = group.peers.iter().position(|peer| peer.name() == name);
            let created_at = existing.and_then(|index| group.peers[index].0.get("createdAt").cloned());
            let record = obj! {
                "name": name,
                "chatId": input.chat_id,
                "messageThreadId" ?: input.message_thread_id,
                "conversationKey": input.conversation_key,
                "createdAt": created_at.unwrap_or_else(|| timestamp.as_str().into()),
                "updatedAt": timestamp,
            };
            let record = MiniBusPeerRecord(record.as_object().cloned().unwrap_or_default());
            match existing {
                Some(index) => group.peers[index] = record.clone(),
                None => group.peers.push(record.clone()),
            }
            Ok((record, true))
        })
        .await
    }

    pub async fn set_parallel(&self, chat_id: i64, names: &[String]) -> Res<Vec<String>> {
        let names = normalize_name_list(names);
        self.enqueue_write(move |state| {
            group_mut(state, chat_id).parallel.clone_from(&names);
            Ok((names, true))
        })
        .await
    }

    pub async fn set_chain(&self, chat_id: i64, names: &[String]) -> Res<Vec<String>> {
        let names = normalize_name_list(names);
        self.enqueue_write(move |state| {
            group_mut(state, chat_id).chain.clone_from(&names);
            Ok((names, true))
        })
        .await
    }

    /// `None`, or a name that is not valid, takes the verifier away.
    pub async fn set_verifier(&self, chat_id: i64, name: Option<&str>) -> Res<Option<String>> {
        let verifier = name.and_then(normalize_mini_bus_peer_name);
        self.enqueue_write(move |state| {
            group_mut(state, chat_id).verifier.clone_from(&verifier);
            Ok((verifier, true))
        })
        .await
    }

    pub async fn set_role(&self, chat_id: i64, role: MiniBusCrewRole, name: &str) -> Res<String> {
        let Some(name) = normalize_mini_bus_peer_name(name) else { bail!("invalid mini bus peer name") };
        self.enqueue_write(move |state| {
            set_role(&mut group_mut(state, chat_id).roles, role, name.clone());
            Ok((name, true))
        })
        .await
    }

    pub async fn remove_peer(&self, chat_id: i64, name: &str) -> Res<bool> {
        let Some(name) = normalize_mini_bus_peer_name(name) else { return Ok(false) };
        self.enqueue_write(move |state| {
            if !find_group(state, chat_id).is_some_and(|group| group.peers.iter().any(|peer| peer.name() == name)) {
                return Ok((false, false));
            }
            let group = group_mut(state, chat_id);
            group.peers.retain(|peer| peer.name() != name);
            group.parallel.retain(|peer| *peer != name);
            group.chain.retain(|peer| *peer != name);
            group.roles.retain(|(_, peer)| *peer != name);
            group.verifier = group.verifier.take().filter(|verifier| *verifier != name);
            Ok((true, true))
        })
        .await
    }

    /// Reads the file, changes it and writes it if `change` says so, after all
    /// earlier writes of this store and with the file to itself.
    async fn enqueue_write<T: Clone + 'static>(&self, change: impl FnOnce(&mut MiniBusStoreState) -> Res<(T, bool)> + 'static) -> Res<T> {
        let this = self.clone();
        let step = self.0.writes.push(async move {
            let file_path = this.0.file_path.clone();
            let task = move || async move {
                let mut state = this.0.store.read(MiniBusStoreState::default()).await?;
                let (result, changed) = change(&mut state)?;
                if changed {
                    this.0.store.write(&state).await?;
                }
                Ok(result)
            };
            with_file_mutex(&file_path, task, FileMutexOptions::default()).await
        });
        step.await
    }
}
