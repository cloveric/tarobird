//! Tests of the obligation ledger together with the bodies it refers to.
use super::*;
use crate::testing::{list, local, temp};

fn input(chat: &str, reply_to: Option<&str>, content: &str) -> DeliveryObligationInput {
    DeliveryObligationInput {
        channel: DeliveryChannel::Lark,
        chat_id: chat.into(),
        conversation_key: None,
        reply_to: reply_to.map(str::to_owned),
        reply_in_thread: None,
        content: content.into(),
        allow_large_content: chat.starts_with("gw_"),
    }
}
fn row(id: &str, state: &str, more: Value) -> Value {
    let old = tb_js::time::now_ms() - 60_000;
    let mut row = json!({ "id": id, "channel": "lark", "chatId": "oc_chat", "content": "answer", "state": state, "attempts": 0, "createdAt": old, "updatedAt": old, "ownerPid": 99_999_999 });
    tb_js::json::assign(row.as_object_mut().unwrap(), more.as_object().unwrap());
    row
}
fn put(state_dir: &str, rows: &[Value]) {
    std::fs::write(resolve_delivery_obligations_path(state_dir), json!({ "obligations": rows }).to_string()).unwrap();
}
async fn state_of(state_dir: &str, id: &str) -> String {
    read_delivery_obligations(state_dir).await.into_iter().find(|row| row.id() == id).unwrap().state().to_owned()
}
fn age(path: &str, ms: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_millis(ms)).unwrap();
}

#[test]
fn walks_the_lifecycle_and_records_a_turn_once() {
    local(async {
        let root = temp("ledger");
        let answer = DeliveryObligationInput {
            conversation_key: Some("lark:oc_chat".into()),
            reply_in_thread: Some(true),
            ..input("oc_chat", Some("om_1"), "final answer")
        };
        let id = record_delivery_obligation(root.path(), answer.clone()).await.unwrap();
        assert_eq!(id, compute_obligation_id("lark:oc_chat", "om_1", "final answer"));
        assert_eq!(record_delivery_obligation(root.path(), answer).await, Some(id.clone()));
        let rows = read_delivery_obligations(root.path()).await;
        assert_eq!(rows.len(), 1);
        let text = std::fs::read_to_string(resolve_delivery_obligations_path(root.path())).unwrap();
        let expected = format!(
            r#"{{
  "obligations": [
    {{
      "id": "{id}",
      "channel": "lark",
      "chatId": "oc_chat",
      "conversationKey": "lark:oc_chat",
      "replyTo": "om_1",
      "replyInThread": true,
      "content": "final answer",
      "state": "pending",
      "attempts": 0,
      "createdAt": {0},
      "updatedAt": {0},
      "ownerPid": {1}
    }}
  ],
  "schemaVersion": 2
}}"#,
            rows[0].created_at(),
            os::pid()
        );
        assert_eq!(text, expected);
        mark_delivery_attempting(root.path(), &id).await;
        assert_eq!(state_of(root.path(), &id).await, "attempting");
        mark_delivery_failed(root.path(), &id, Some(&"boom ".repeat(500))).await;
        let failed = &read_delivery_obligations(root.path()).await[0];
        assert_eq!((failed.state(), failed.last_error().unwrap().len()), ("failed", 500));
        mark_delivery_delivered(root.path(), &id).await;
        assert_eq!(state_of(root.path(), &id).await, "delivered");
    });
}

#[test]
fn keeps_owed_rows_beyond_the_history_budget() {
    local(async {
        let root = temp("ledger-budget");
        let now = tb_js::time::now_ms();
        let rows: Vec<Value> = (0..202)
            .map(|index| {
                let state = if index < 200 { "failed" } else { ["delivered", "abandoned"][index - 200] };
                row(&format!("existing-{index}"), state, json!({ "updatedAt": now - 60_000 + index as i64, "ownerPid": 99_999_999 }))
            })
            .collect();
        put(root.path(), &rows);
        let latest = record_delivery_obligation(root.path(), input("oc_chat", Some("last_message"), "Last response")).await.unwrap();
        let ids: HashSet<String> = read_delivery_obligations(root.path()).await.iter().map(|row| row.id().to_owned()).collect();
        assert_eq!(ids, (0..200).map(|index| format!("existing-{index}")).chain([latest]).collect());
        let recoverable = sweep_recoverable_deliveries(root.path(), SweepOptions { now: Some(now + 3000), ..SweepOptions::default() }).await;
        assert_eq!(recoverable.len(), 201);
        assert!(recoverable.iter().find(|entry| entry.row.id() == "existing-0").unwrap().needs_marker);
    });
}

#[test]
fn claims_rows_of_dead_owners_only() {
    local(async {
        let root = temp("ledger-sweep");
        #[cfg(unix)]
        let foreign = os::parent_pid();
        #[cfg(not(unix))]
        let foreign = 4;
        put(
            root.path(),
            &[
                row("aaa", "pending", json!({ "note": "kept" })),
                row("bbb", "attempting", json!({})),
                row("ccc", "failed", json!({})),
                row("ddd", "delivered", json!({})),
                row("live", "attempting", json!({ "ownerPid": foreign })),
                row("other", "failed", json!({ "channel": "telegram" })),
                row("elsewhere", "failed", json!({ "chatId": "gw_app" })),
                row("poison", "failed", json!({ "attempts": DELIVERY_MAX_ATTEMPTS })),
                row("ancient", "pending", json!({ "createdAt": tb_js::time::now_ms() - 25 * 60 * 60_000 })),
            ],
        );
        let options =
            SweepOptions { channel: Some(DeliveryChannel::Lark), matches: Some(Rc::new(|row| !row.chat_id().starts_with("gw_"))), ..SweepOptions::default() };
        let claimed = sweep_recoverable_deliveries(root.path(), options.clone()).await;
        assert_eq!(claimed.iter().map(|entry| (entry.row.id(), entry.needs_marker)).collect::<Vec<_>>(), [("aaa", false), ("bbb", true), ("ccc", true)]);
        let rows = read_delivery_obligations(root.path()).await;
        assert_eq!((rows[0].attempts(), rows[0].owner_pid(), rows[0].0.get("note")), (1.0, os::pid() as f64, Some(&json!("kept"))));
        assert_eq!((state_of(root.path(), "poison").await, state_of(root.path(), "ancient").await), ("abandoned".into(), "abandoned".into()));
        for untouched in ["live", "other", "elsewhere"] {
            assert_eq!(rows.iter().find(|row| row.id() == untouched).unwrap().attempts(), 0.0);
        }
        // Rows this process has just claimed are not a recovery case.
        assert!(sweep_recoverable_deliveries(root.path(), options).await.is_empty());
    });
}

#[test]
fn preserves_an_unreadable_ledger() {
    local(async {
        for corrupt in ["{not json", r#"{"obligations":null}"#, r#"{"obligations":[{"id":"partial"}]}"#] {
            let root = temp("ledger-corrupt");
            let path = resolve_delivery_obligations_path(root.path());
            std::fs::write(&path, corrupt).unwrap();
            assert!(sweep_recoverable_deliveries(root.path(), SweepOptions::default()).await.is_empty());
            assert_eq!(record_delivery_obligation(root.path(), input("oc", None, "new")).await, None);
            mark_delivery_delivered(root.path(), "partial").await;
            assert_eq!(std::fs::read_to_string(path).unwrap(), corrupt);
        }
    });
}

#[test]
fn the_environment_can_switch_it_off() {
    for (value, expected) in [(None, true), (Some("off"), false), (Some(" No "), false), (Some("0"), false), (Some("on"), true)] {
        assert_eq!(enabled_by(value), expected);
    }
}

fn long() -> String {
    "完整正文🙂\n".repeat(100_000) + "尾部完整"
}

#[test]
fn only_the_gateway_stores_long_replies_outside_the_index() {
    local(async {
        let (root, long) = (temp("bodies"), long());
        for (channel, chat, allow) in
            [(DeliveryChannel::Telegram, "42", true), (DeliveryChannel::Lark, "oc_feishu", true), (DeliveryChannel::Lark, "gw_app", false)]
        {
            let input = DeliveryObligationInput { channel, allow_large_content: allow, ..input(chat, None, &long) };
            assert_eq!(record_delivery_obligation(root.path(), input).await, None);
        }
        let id = record_delivery_obligation(root.path(), input("gw_app", Some("msg_1"), &long)).await.unwrap();
        let row = read_delivery_obligations(root.path()).await.remove(0);
        assert_eq!(row.content(), "");
        assert_eq!(read_delivery_obligation_content(root.path(), &row).await.unwrap(), long);
        let reference = DeliveryBodyRef::parse(row.content_ref()).unwrap();
        let bodies = root.join("delivery-bodies");
        let file = join(&bodies, &format!("{}.json", reference.sha256));
        let data = std::fs::read(&file).unwrap();
        assert_eq!((reference.sha256, reference.bytes), (sha256_hex(&data), data.len() as u64));
        assert!(std::fs::metadata(resolve_delivery_obligations_path(root.path())).unwrap().len() < 1500);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &str| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&bodies), mode(&file)), (0o700, 0o600));
        }
        assert_eq!(record_delivery_obligation(root.path(), input("gw_app", Some("msg_1"), &long)).await, Some(id));
        record_delivery_obligation(root.path(), input("gw_app", Some("msg_2"), &long)).await.unwrap();
        assert_eq!((read_delivery_obligations(root.path()).await.len(), list(&bodies).len()), (2, 1));
        let mut moved = row.clone();
        moved.set("channel", "telegram");
        assert_eq!(read_delivery_obligation_content(root.path(), &moved).await.unwrap_err().message(), "delivery_body_destination_invalid");
    });
}

#[test]
fn never_reads_a_missing_tampered_or_redirected_body() {
    local(async {
        let (root, long) = (temp("bodies-bad"), long());
        let reference = write_delivery_body(root.path(), &long).await.unwrap();
        let file = root.join(&format!("delivery-bodies/{}.json", reference.sha256));
        let read = async |value: Value| read_delivery_body(root.path(), Some(&value)).await.map_err(|error| error.message().to_owned());
        let stored = serde_json::to_value(&reference).unwrap();
        assert_eq!(read(stored.clone()).await.unwrap(), long);
        let mut data = std::fs::read(&file).unwrap();
        data[0] = b'x';
        std::fs::write(&file, &data).unwrap();
        assert_eq!(read(stored.clone()).await.unwrap_err(), "delivery_body_checksum_mismatch");
        std::fs::write(&file, "short").unwrap();
        assert_eq!(read(stored.clone()).await.unwrap_err(), "delivery_body_size_mismatch");
        std::fs::remove_file(&file).unwrap();
        assert!(read(stored.clone()).await.unwrap_err().starts_with("ENOENT"));
        for bad in [
            json!({ "sha256": "../outside", "bytes": 5 }),
            json!({ "sha256": reference.sha256, "bytes": -1 }),
            json!({ "sha256": reference.sha256, "bytes": 5, "x": 1 }),
        ] {
            assert_eq!(read(bad).await.unwrap_err(), "delivery_body_reference_invalid");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = root.join("outside.json");
            std::fs::write(&outside, tb_js::json::stringify(&long)).unwrap();
            symlink(&outside, &file).unwrap();
            assert!(read(stored).await.unwrap_err().contains(", open '"));
            std::fs::remove_dir_all(root.join("delivery-bodies")).unwrap();
            std::fs::create_dir(root.join("outside")).unwrap();
            symlink(root.join("outside"), root.join("delivery-bodies")).unwrap();
            let error = write_delivery_body(root.path(), &long).await.unwrap_err();
            // Creating through the link succeeds, so the check after it decides.
            assert_eq!(error.message(), "delivery_body_directory_invalid");
            assert_eq!(record_delivery_obligation(root.path(), input("gw_app", None, &long)).await, None);
            assert!(std::fs::metadata(outside).is_ok());
        }
    });
}

#[test]
fn removes_only_expired_bodies_nobody_refers_to() {
    local(async {
        let (root, long) = (temp("bodies-prune"), long());
        let id = record_delivery_obligation(root.path(), input("gw_app", None, &long)).await.unwrap();
        let row = read_delivery_obligations(root.path()).await.remove(0);
        let at = |reference: &DeliveryBodyRef| root.join(&format!("delivery-bodies/{}.json", reference.sha256));
        let file = at(&DeliveryBodyRef::parse(row.content_ref()).unwrap());
        let (expired, young) = (write_delivery_body(root.path(), "old orphan").await.unwrap(), write_delivery_body(root.path(), "young orphan").await.unwrap());
        let unrelated = root.join("delivery-bodies/notes.txt");
        std::fs::write(&unrelated, "keep operator content").unwrap();
        let eight_days = 8 * 86_400_000;
        for path in [&file, &at(&expired), &unrelated] {
            age(path, eight_days);
        }
        mark_delivery_delivered(root.path(), &id).await;
        let settled = read_delivery_obligations(root.path()).await.remove(0);
        assert_eq!(read_delivery_obligation_content(root.path(), &settled).await.unwrap(), long);
        let exists = |path: &str| std::path::Path::new(path).exists();
        assert!(!exists(&at(&expired)) && exists(&at(&young)) && exists(&unrelated));
        // Once its settled index row expires, the same old body may be collected.
        let mut old = settled.clone();
        old.set("updatedAt", tb_js::time::now_ms() - eight_days as i64);
        put(root.path(), &[Value::Object(old.0)]);
        record_delivery_obligation(root.path(), input("gw_app", None, "new short reply")).await.unwrap();
        assert!(!exists(&file) && exists(&at(&young)));
    });
}
