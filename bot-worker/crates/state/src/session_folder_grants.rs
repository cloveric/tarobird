//! `src/codex/session-folder-grants.ts`: extra folders ever given to a native
//! Antigravity conversation. The CLI keeps an `--add-dir` folder in the
//! conversation itself: neither session/resume nor session/load drops it, and
//! no request lists it. This record is how a later turn with fewer folders
//! knows that it must not resume there. One file per conversation, and none
//! for a conversation that never had an extra folder.
use std::cell::RefCell;
use std::collections::HashMap;

use tb_js::json::ValueExt;
use tb_js::path::{dirname, join};
use tb_js::{Res, Value, hash, json, obj};

use crate::json_store::JsonStore;

pub struct SessionFolderGrants {
    directory: Option<String>,
    /// Without a Bot state folder (embedded use) a record lives as long as the
    /// adapter.
    unsaved: RefCell<HashMap<String, Vec<String>>>,
}

pub fn session_folder_grants(config_path: Option<&str>) -> SessionFolderGrants {
    let config_path = config_path.filter(|path| !path.is_empty());
    SessionFolderGrants::new(config_path.map(|path| join(&[&dirname(path), "antigravity-session-folders"])))
}

impl SessionFolderGrants {
    pub fn new(directory: Option<String>) -> Self {
        Self { directory: directory.filter(|path| !path.is_empty()), unsaved: RefCell::default() }
    }

    fn store(&self, session_id: &str) -> Option<JsonStore<Value>> {
        let directory = self.directory.as_deref()?;
        Some(JsonStore::untyped(join(&[directory, &format!("{}.json", hash::sha256_hex(session_id))])))
    }

    /// `None` when a record exists but cannot be read: treat every folder as
    /// possibly granted.
    pub async fn read(&self, session_id: &str) -> Option<Vec<String>> {
        let Some(store) = self.store(session_id) else {
            return Some(self.unsaved.borrow().get(session_id).cloned().unwrap_or_default());
        };
        let record = store.read(json!({ "folders": [] })).await.ok()?;
        record.arr_prop("folders")?.iter().map(|folder| folder.as_str().map(str::to_owned)).collect()
    }

    /// Call before the folders can take effect. A failed write must fail the
    /// turn.
    pub async fn add(&self, session_id: &str, folders: &[String]) -> Res {
        if folders.is_empty() {
            return Ok(());
        }
        // An unreadable record stays: replacing it would forget folders it may name.
        let Some(known) = self.read(session_id).await else { return Ok(()) };
        let mut all: Vec<String> = Vec::with_capacity(known.len() + folders.len());
        for folder in known.iter().chain(folders) {
            if !all.contains(folder) {
                all.push(folder.clone());
            }
        }
        if folders.iter().all(|folder| known.contains(folder)) {
            return Ok(());
        }
        match self.store(session_id) {
            Some(store) => store.write(&obj! { "folders": all }).await,
            None => {
                self.unsaved.borrow_mut().insert(session_id.to_owned(), all);
                Ok(())
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::testing::{local, temp};

    #[test]
    fn records_folders_given_to_a_conversation() {
        local(async {
            let dir = temp("grants");
            let config = dir.join("bot/config.json");
            let folder = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
            for grants in [session_folder_grants(Some(&config)), session_folder_grants(None)] {
                assert_eq!(grants.read("one").await, Some(vec![]));
                grants.add("one", &[]).await.unwrap();
                grants.add("one", &folder(&["/a", "/b"])).await.unwrap();
                grants.add("one", &folder(&["/b", "/c", "/c"])).await.unwrap();
                assert_eq!(grants.read("one").await, Some(folder(&["/a", "/b", "/c"])));
                assert_eq!(grants.read("two").await, Some(vec![]));
            }
            let records = dir.join("bot/antigravity-session-folders");
            let file = format!("{records}/{}.json", tb_js::hash::sha256_hex("one"));
            let record = tb_js::json::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
            assert_eq!(record, json!({ "folders": ["/a", "/b", "/c"], "schemaVersion": 2 }));
            assert_eq!(std::fs::metadata(&records).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::read_dir(&records).unwrap().count(), 1);
            // A record that cannot be read stays as it is.
            for broken in ["{broken", "{\"folders\":[1]}", "{\"folders\":[],\"schemaVersion\":3}"] {
                std::fs::write(&file, broken).unwrap();
                let grants = session_folder_grants(Some(&config));
                assert_eq!(grants.read("one").await, None);
                grants.add("one", &folder(&["/d"])).await.unwrap();
                assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);
            }
            // A failed write must fail the turn.
            let locked = dir.join("locked");
            std::fs::create_dir(&locked).unwrap();
            std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o500)).unwrap();
            assert!(session_folder_grants(Some(&format!("{locked}/config.json"))).add("one", &folder(&["/a"])).await.is_err());
        });
    }
}
