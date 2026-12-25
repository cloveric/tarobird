//! `tests/core-known-chats.test.ts` and the id maps of
//! `tests/naming-compat.test.ts`: old files, damaged files and writes at once.
mod common;

use common::Folder;
use tb_cards::id_map::{CoreNumericIdKind, assert_stable_core_id_mappings};
use tb_cards::known_chats::CoreKnownChatStore;
use tb_js::json::{ValueExt, json, parse, stringify};
use tb_media::message_normalizer::{BridgeChatType, ChatMode, NormalizedBridgeMessage};

fn known(chat: &str, name: Option<&str>) -> NormalizedBridgeMessage {
    NormalizedBridgeMessage {
        history_input_merged: false,
        native_review_admission: false,
        native_input: None,
        teamwork_turn: None,
        teamwork_background: false,
        teamwork_controller: None,
        bot_source: None,
        agent_bus: None,
        group_discussion: None,
        group_schedule: None,
        group_task: None,
        engine_override: None,
        workspace_override: None,
        message_id: "m".into(),
        chat_id: chat.into(),
        chat_mode: Some(ChatMode::Group),
        chat_name: name.map(str::to_owned),
        thread_id: None,
        reply_to_message_id: None,
        sender_id: "sender".into(),
        sender_name: None,
        bridge_chat_id: 1,
        bridge_access_chat_id: 1,
        bridge_user_id: 9,
        bridge_chat_type: BridgeChatType::Group,
        conversation_key: format!("lark:{chat}"),
        access_conversation_key: format!("lark:{chat}"),
        text: String::new(),
        asr_routing_text: None,
        reply_context: None,
        mentions: Vec::new(),
        attachments: Vec::new(),
        goal_objective: None,
    }
}

#[test]
fn known_conversations_survive_old_labels_and_a_broken_file() {
    common::run(async {
        let folder = Folder::new();
        let state = folder.path();
        let path = format!("{state}/known-chats.json");
        let chat = |key: &str, mode: &str, thread: &str, seen: &str| {
            json!({
                "chatId": "gw_group", "conversationKey": key, "bridgeChatId": 1, "bridgeAccessChatId": 1, "chatType": "group", "chatMode": mode,
                "threadId": thread, "label": format!("gw_group / {thread}"), "lastSeenAt": seen,
            })
        };
        std::fs::write(
            &path,
            stringify(&json!({ "chats": [
            chat("lark:gw_group", "group", "reply", "2026-05-29T06:35:15.491Z"), chat("lark:gw_group:topic", "topic", "topic", "2026-05-29T07:57:19.470Z"),
        ] })),
        )
        .unwrap();
        let store = CoreKnownChatStore::new(state);
        let chats = store.list(50).await.unwrap();
        assert_eq!((chats[0].label.as_str(), chats[0].thread_id.as_deref()), ("gw_group / topic", Some("topic")));
        assert_eq!((chats[1].label.as_str(), chats[1].thread_id.as_deref()), ("gw_group", None));

        std::fs::write(&path, "{ this is not valid json").unwrap();
        // Reading and writing at once: the file that is written stays.
        let recovered = known("gw_recovered", Some("Recovered Group"));
        let (listed, recorded) = tokio::join!(store.list(50), store.record(&recovered));
        recorded.unwrap();
        listed.unwrap();
        assert_eq!(store.get("lark:gw_recovered").await.unwrap().unwrap().label, "Recovered Group");
        let names = std::fs::read_dir(state).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap());
        assert_eq!(names.filter(|name| name.starts_with("known-chats.json.corrupt.") && name.ends_with(".bak")).count(), 1);

        let private = NormalizedBridgeMessage {
            thread_id: Some("topic".into()),
            sender_name: Some("Someone".into()),
            chat_mode: Some(ChatMode::P2p),
            bridge_chat_type: BridgeChatType::Private,
            conversation_key: "lark:gw_private:topic".into(),
            ..known("gw_private", None)
        };
        store.record(&private).await.unwrap();
        let private = store.get("lark:gw_private:topic").await.unwrap().unwrap();
        assert_eq!((private.label.as_str(), private.thread_id.as_deref()), ("Someone / topic", Some("topic")));

        // Writes of many conversations at once are all kept.
        let writes: Vec<_> = (0..20).map(|index| store.record(&known(&format!("gw_{index}"), None))).collect();
        for written in writes {
            written.await.unwrap();
        }
        assert_eq!(store.list(500).await.unwrap().len(), 22);
    });
}

#[test]
fn one_number_never_stands_for_two_conversations() {
    use CoreNumericIdKind::{Chat, User};
    common::run(async {
        let folder = Folder::new();
        let state = folder.path();
        let old = format!("{state}/lark-chat-id-map.json");
        std::fs::write(&old, r#"{"42":"lark:gw_original"}"#).unwrap();
        let error = assert_stable_core_id_mappings(state, &[(Chat, 42, "lark:gw_other")]).await.unwrap_err();
        assert_eq!(error.message(), "Conversation chat numeric ID collision for 42");
        let (first, second) = tokio::join!(
            assert_stable_core_id_mappings(state, &[(Chat, 43, "lark:gw_next"), (User, 42, "someone")]),
            assert_stable_core_id_mappings(state, &[(Chat, 44, "lark:gw_last"), (Chat, 42, "lark:gw_original")]),
        );
        first.and(second).unwrap();
        let names = |kind: &str, ids: &[&str]| {
            let map = parse(&std::fs::read_to_string(format!("{state}/{kind}-id-map.json")).unwrap()).unwrap();
            ids.iter().map(|id| map.str_prop(id).unwrap().to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(names("chat", &["42", "43", "44"]), ["lark:gw_original", "lark:gw_next", "lark:gw_last"]);
        assert_eq!(names("user", &["42"]), ["someone"]);
        assert_eq!(std::fs::read_to_string(old).unwrap(), r#"{"42":"lark:gw_original"}"#);
    });
}
