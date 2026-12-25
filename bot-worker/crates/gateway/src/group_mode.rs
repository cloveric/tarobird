//! `src/gateway/group-mode.ts`
use tb_js::path::join;
use tb_js::{Res, Value, json, obj, schema, z};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::json_store::JsonStore;

use tb_cards::group_mode_store::CoreGroupModeStore;

schema! {
    fn modes_schema() = z::object([("modes", z::record(z::string().regex("^gw_[A-Za-z0-9_-]+$", ""), z::choice(["all", "at"])))]);
}

/// When a Bot answers in a group: to every message or only when mentioned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupReplyMode {
    All,
    At,
}

impl GroupReplyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::At => "at",
        }
    }
}

pub struct GatewayGroupModeStore {
    state_dir: String,
    file: String,
    store: JsonStore<Value>,
}

impl GatewayGroupModeStore {
    pub fn new(state_dir: &str) -> Self {
        let file = join(&[state_dir, "gateway-group-mode.json"]);
        Self { state_dir: state_dir.to_owned(), store: JsonStore::new(file.clone(), |value| modes_schema().parse(&value)), file }
    }

    pub async fn mode(&self, chat_id: &str) -> Res<Option<GroupReplyMode>> {
        let state = self.store.read(json!({ "modes": {} })).await?;
        match state["modes"][chat_id].as_str() {
            Some("all") => return Ok(Some(GroupReplyMode::All)),
            Some(_) => return Ok(Some(GroupReplyMode::At)),
            None => {}
        }
        // Older App builds wrote positive overrides into the shared Feishu
        // file. They hold until an explicit choice in the App replaces them.
        Ok(CoreGroupModeStore::new(&self.state_dir).is_listen_all(chat_id).await?.then_some(GroupReplyMode::All))
    }

    pub async fn set(&self, chat_id: &str, mode: GroupReplyMode) -> Res {
        modes_schema().parse(&json!({ "modes": { chat_id: mode.as_str() } }))?;
        let (store, chat_id) = (self.store.clone(), chat_id.to_owned());
        let write = move || async move {
            let mut state = store.read(json!({ "modes": {} })).await?;
            state["modes"][chat_id] = mode.as_str().into();
            store.write(&obj! { "modes": state["modes"] }).await
        };
        with_file_mutex(&format!("{}.mutex", self.file), write, FileMutexOptions::default()).await
    }
}

/// `default_requires_mention` applies until someone has chosen a mode.
pub async fn gateway_requires_mention(state_dir: &str, chat_id: &str, default_requires_mention: bool) -> Res<bool> {
    let mode = GatewayGroupModeStore::new(state_dir).mode(chat_id).await?;
    Ok(mode.map_or(default_requires_mention, |mode| mode == GroupReplyMode::At))
}
