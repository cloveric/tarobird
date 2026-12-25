//! `src/core/id-map.ts`: proof that the short numeric ids made from chat and
//! user ids still belong to the ids they were made from.
use tb_js::object_order::order_map;
use tb_js::path::join;
use tb_js::{Map, Res, Value, bail, re};
use tb_media::message_normalizer::NormalizedBridgeMessage;
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::json_store::JsonStore;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreNumericIdKind {
    Chat,
    User,
}

impl CoreNumericIdKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::User => "user",
        }
    }
}

pub async fn verify_core_numeric_ids(state_dir: &str, normalized: &NormalizedBridgeMessage) -> Res {
    assert_stable_core_id_mappings(
        state_dir,
        &[
            (CoreNumericIdKind::Chat, normalized.bridge_chat_id, &normalized.conversation_key),
            (CoreNumericIdKind::Chat, normalized.bridge_access_chat_id, &normalized.access_conversation_key),
            (CoreNumericIdKind::User, normalized.bridge_user_id, &normalized.sender_id),
        ],
    )
    .await
}

/// Remembers new mappings and fails when a number already stands for another id.
pub async fn assert_stable_core_id_mappings(state_dir: &str, mappings: &[(CoreNumericIdKind, i64, &str)]) -> Res {
    let mut grouped: Vec<(CoreNumericIdKind, Vec<(i64, String)>)> = Vec::new();
    for (kind, numeric_id, raw_id) in mappings {
        let entry = (*numeric_id, (*raw_id).to_owned());
        match grouped.iter_mut().find(|(known, _)| known == kind) {
            Some((_, entries)) => entries.push(entry),
            None => grouped.push((*kind, vec![entry])),
        }
    }
    for (kind, entries) in grouped {
        let name = kind.as_str();
        let map_path = join(&[state_dir, &format!("{name}-id-map.json")]);
        let legacy = vec![join(&[state_dir, &format!("lark-{name}-id-map.json")])];
        let store = JsonStore::with_legacy(map_path.as_str(), parse_core_id_map, legacy);
        let check = move || async move {
            let mut current = store.read(Map::new()).await?;
            let mut changed = false;
            for (numeric_id, raw_id) in entries {
                let key = numeric_id.to_string();
                match current.get(&key).and_then(Value::as_str).filter(|existing| !existing.is_empty()) {
                    Some(existing) if existing != raw_id => bail!("Conversation {name} numeric ID collision for {numeric_id}"),
                    Some(_) => {}
                    None => {
                        current.insert(key, raw_id.into());
                        changed = true;
                    }
                }
            }
            if changed {
                order_map(&mut current);
                store.write(&current).await?;
            }
            Ok(())
        };
        with_file_mutex(&map_path, check, FileMutexOptions::default()).await?;
    }
    Ok(())
}

fn parse_core_id_map(value: Value) -> Res<Map<String, Value>> {
    let Value::Object(mut map) = value else { return Ok(Map::new()) };
    map.retain(|key, raw| re!(r"^\d+$").test(key) && raw.is_string());
    Ok(map)
}
