//! The groups in which the Bot hears every message, as several stores of one
//! process keep them.
mod common;

use tb_cards::group_mode_store::CoreGroupModeStore;
use tb_js::json::{Value, json, parse};

struct Folder(String);

impl Folder {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("tb-group-mode-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path.to_string_lossy().into_owned())
    }
    fn write(&self, name: &str, text: &str) {
        std::fs::write(format!("{}/{name}", self.0), text).unwrap();
    }
    fn ids(&self) -> Value {
        parse(&std::fs::read_to_string(format!("{}/group-mode.json", self.0)).unwrap()).unwrap()["listenAllChatIds"].clone()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn remembers_the_groups_that_hear_everything() {
    common::run(async {
        let dir = Folder::new();
        let store = CoreGroupModeStore::new(&dir.0);
        assert!(!store.is_listen_all("oc_1").await.unwrap());
        assert_eq!(store.count_listen_all().await.unwrap(), 0);
        store.set_listen_all("oc_1", true).await.unwrap();
        store.set_listen_all("oc_1", true).await.unwrap();
        store.set_listen_all("oc_2", true).await.unwrap();
        assert!(store.is_listen_all("oc_1").await.unwrap());
        assert_eq!(dir.ids(), json!(["oc_1", "oc_2"]));
        store.set_listen_all("oc_1", false).await.unwrap();
        assert_eq!(store.count_listen_all().await.unwrap(), 1);
        store.clear_listen_all().await.unwrap();
        assert_eq!(dir.ids(), json!([]));
    });
}

#[test]
fn writes_of_several_stores_do_not_overtake_each_other() {
    common::run(async {
        let dir = Folder::new();
        let writes: Vec<_> = (0..8).map(|index| CoreGroupModeStore::new(&dir.0).set_listen_all(&format!("oc_{index}"), true)).collect();
        for written in writes {
            written.await.unwrap();
        }
        assert_eq!(CoreGroupModeStore::new(&dir.0).count_listen_all().await.unwrap(), 8);
    });
}

#[test]
fn reads_the_older_file_and_drops_what_is_no_id() {
    common::run(async {
        let dir = Folder::new();
        dir.write("lark-group-mode.json", r#"{ "listenAllChatIds": ["oc_1", " ", 3, "oc_1", null, "oc_2"] }"#);
        let store = CoreGroupModeStore::new(&dir.0);
        assert_eq!(store.count_listen_all().await.unwrap(), 2);
        store.set_listen_all("oc_3", true).await.unwrap();
        assert_eq!(dir.ids(), json!(["oc_1", "oc_2", "oc_3"]));
        for broken in ["[]", "null", r#"{ "listenAllChatIds": "oc_1" }"#] {
            dir.write("group-mode.json", broken);
            assert_eq!(store.count_listen_all().await.unwrap(), 0);
        }
        dir.write("group-mode.json", "{");
        assert!(store.is_listen_all("oc_1").await.is_err());
    });
}
