//! `src/core/group-mode-store.ts`: the groups in which the Bot reads every
//! message, not only those that mention it. The App keeps its own choice in
//! `gateway-group-mode.json` and reads this file for older ones.
use serde::Serialize;
use tb_js::json::ValueExt;
use tb_js::path::join;
use tb_js::string::trim;
use tb_js::{Promise, Res, Value};
use tb_state::json_store::JsonStore;

use crate::write_queue::enqueue_write;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GroupModeState {
    listen_all_chat_ids: Vec<String>,
}

fn parse_state(value: Value) -> Res<GroupModeState> {
    let mut listen_all_chat_ids: Vec<String> = Vec::new();
    for id in value.arr_prop("listenAllChatIds").into_iter().flatten().filter_map(Value::as_str) {
        if !trim(id).is_empty() && !listen_all_chat_ids.iter().any(|known| known == id) {
            listen_all_chat_ids.push(id.to_owned());
        }
    }
    Ok(GroupModeState { listen_all_chat_ids })
}

pub struct CoreGroupModeStore {
    store: JsonStore<GroupModeState>,
}

impl CoreGroupModeStore {
    pub fn new(state_dir: &str) -> Self {
        let legacy = vec![join(&[state_dir, "lark-group-mode.json"])];
        Self { store: JsonStore::with_legacy(join(&[state_dir, "group-mode.json"]), parse_state, legacy) }
    }

    pub async fn is_listen_all(&self, chat_id: &str) -> Res<bool> {
        Ok(self.store.read(GroupModeState::default()).await?.listen_all_chat_ids.iter().any(|id| id == chat_id))
    }

    pub fn set_listen_all(&self, chat_id: &str, enabled: bool) -> Promise<()> {
        let (store, chat_id) = (self.store.clone(), chat_id.to_owned());
        enqueue_write(self.store.file_path(), async move {
            let mut state = store.read(GroupModeState::default()).await?;
            if !enabled {
                state.listen_all_chat_ids.retain(|entry| *entry != chat_id);
            } else if !state.listen_all_chat_ids.contains(&chat_id) {
                state.listen_all_chat_ids.push(chat_id);
            }
            store.write(&state).await
        })
    }

    pub fn clear_listen_all(&self) -> Promise<()> {
        let store = self.store.clone();
        enqueue_write(self.store.file_path(), async move { store.write(&GroupModeState::default()).await })
    }

    pub async fn count_listen_all(&self) -> Res<usize> {
        Ok(self.store.read(GroupModeState::default()).await?.listen_all_chat_ids.len())
    }
}
