//! Answers that a dead worker still owed: `core-delivery-recovery`, the
//! delivery part of `gateway-delivery-recovery` and `core-delivery-ledger-integration`.
mod support;

use std::cell::RefCell;
use std::rc::Rc;

use support::{TestChannel, local, runtime, temp, write};
use tb_core_api::SendInput;
use tb_delivery::delivery::{DeliverResponse, deliver_core_response};
use tb_delivery::delivery_recovery::{Redelivery, RedeliveryCounts, redeliver_recovered_core_obligations};
use tb_engine_api::Locale;
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::time::now_ms;
use tb_js::{Value, json, obj};
use tb_state::delivery_obligation_store::*;

const DEAD_PID: i64 = 99_999_999;

fn seed(state: &str, rows: Vec<Value>) {
    let full = rows.into_iter().map(|row| {
        let mut record = obj! {
            "channel": "lark", "chatId": "gw_chat", "content": format!("content-{}", row["id"].as_str().unwrap()), "state": "attempting",
            "attempts": 0, "createdAt": now_ms() - 60_000, "updatedAt": now_ms() - 60_000, "ownerPid": DEAD_PID,
        };
        record.as_object_mut().unwrap().extend(row.as_object().unwrap().clone());
        record
    });
    write(&resolve_delivery_obligations_path(state), stringify(&json!({ "obligations": full.collect::<Vec<_>>() })));
}

fn redelivery(fake: &Rc<TestChannel>, state: &str, locale: Locale) -> Redelivery {
    Redelivery {
        channel: fake.channel(),
        in_conversation: Rc::new(|_, recover| recover),
        state_dir: state.into(),
        workspace_override: None,
        instance_name: None,
        locale,
        runtime: runtime(),
        log: None,
    }
}

async fn state_of(state: &str, id: &str) -> (String, f64, Option<String>) {
    let row = read_delivery_obligations(state).await.into_iter().find(|row| row.id() == id).unwrap();
    (row.state().to_owned(), row.attempts(), row.last_error().map(str::to_owned))
}

fn counts(recovered: usize, failed: usize, abandoned: usize) -> RedeliveryCounts {
    RedeliveryCounts { recovered, failed, abandoned }
}

#[test]
fn a_pending_answer_is_sent_plainly_and_an_ambiguous_one_with_the_marker() {
    local(async {
        let (_root, state) = temp();
        seed(&state, vec![json!({ "id": "plain", "state": "pending", "replyTo": "msg_1", "replyInThread": true }), json!({ "id": "marked" })]);
        let fake = TestChannel::new();
        assert_eq!(redeliver_recovered_core_obligations(redelivery(&fake, &state, Locale::Zh)).await, counts(2, 0, 0));
        let sent = fake.sent.borrow().clone();
        assert_eq!(sent[0], json!({ "to": "gw_chat", "content": { "markdown": "content-plain" }, "options": { "replyTo": "msg_1", "replyInThread": true } }));
        let marked = sent[1]["content"].str_prop("markdown").unwrap();
        assert!(marked.starts_with("♻️") && marked.contains("补发") && marked.ends_with("\n\ncontent-marked"));
        assert_eq!((state_of(&state, "plain").await.0, state_of(&state, "marked").await.0), ("delivered".into(), "delivered".into()));
        // Nothing is left for the next start.
        assert_eq!(redeliver_recovered_core_obligations(redelivery(&fake, &state, Locale::Zh)).await, counts(0, 0, 0));
        assert_eq!(fake.calls(), 2);
    });
}

#[test]
fn the_row_says_attempting_on_disk_before_anything_is_sent() {
    local(async {
        let (_root, state) = temp();
        seed(&state, vec![json!({ "id": "plain", "state": "pending" })]);
        let fake = TestChannel::new();
        let seen: Rc<RefCell<Vec<String>>> = Rc::default();
        fake.on_send({
            let (seen, state) = (seen.clone(), state.clone());
            move |_, _| {
                let stored = parse(&std::fs::read_to_string(resolve_delivery_obligations_path(&state)).unwrap()).unwrap();
                seen.borrow_mut().push(stored["obligations"][0].str_prop("state").unwrap().to_owned());
                Box::pin(async { Ok(()) })
            }
        });
        redeliver_recovered_core_obligations(redelivery(&fake, &state, Locale::En)).await;
        assert_eq!(*seen.borrow(), ["attempting"]);
    });
}

#[test]
fn a_refused_redelivery_stays_owed_and_the_others_go_on() {
    local(async {
        let (_root, state) = temp();
        seed(&state, vec![json!({ "id": "bad", "state": "pending" }), json!({ "id": "good", "state": "pending" })]);
        let fake = TestChannel::new();
        fake.fail_sends(|_, input| matches!(input, SendInput::Markdown(text) if text.contains("content-bad")));
        let logged: Rc<RefCell<Vec<String>>> = Rc::default();
        let log = logged.clone();
        let input = Redelivery { log: Some(Rc::new(move |line| log.borrow_mut().push(line.to_owned()))), ..redelivery(&fake, &state, Locale::En) };
        assert_eq!(redeliver_recovered_core_obligations(input).await, counts(1, 1, 0));
        assert_eq!(state_of(&state, "bad").await, ("failed".into(), 1.0, Some("recovered delivery remained unconfirmed".into())));
        assert_eq!(state_of(&state, "good").await.0, "delivered");
        assert_eq!(*logged.borrow(), ["delivery recovery failed for obligation bad: recovered delivery remained unconfirmed"]);
    });
}

#[test]
fn files_go_through_the_checks_again_and_no_tag_is_shown() {
    local(async {
        let (root, state) = temp();
        let inside = write(&format!("{state}/workspace/report.png"), "image bytes");
        let custom = write(&format!("{}/custom/other.png", root.0), "custom bytes");
        seed(
            &state,
            vec![
                json!({ "id": "image", "content": format!("Report ready\n\n[send-image:{inside}]") }),
                json!({ "id": "custom", "chatId": "gw_other", "content": format!("[send-image:{custom}]") }),
            ],
        );
        let fake = TestChannel::new();
        let first = redeliver_recovered_core_obligations(redelivery(&fake, &state, Locale::Zh)).await;
        assert_eq!(first, counts(1, 1, 0));
        let contents = fake.contents();
        assert_eq!(fake.sent.borrow()[0], json!({ "upload": "image bytes" }));
        assert_eq!(contents[0]["card"]["body"]["elements"], json!([{ "tag": "img", "img_key": "att_1", "alt": { "tag": "plain_text", "content": "图片" } }]));
        assert!(!fake.all().contains("send-image:"));

        // With the folder this Bot works in, the other one passes too.
        let (_root, state) = temp();
        seed(&state, vec![json!({ "id": "custom", "content": format!("[send-image:{custom}]") })]);
        let input = Redelivery { workspace_override: Some(format!("{}/custom", root.0)), ..redelivery(&fake, &state, Locale::Zh) };
        assert_eq!(redeliver_recovered_core_obligations(input).await, counts(1, 0, 0));
        assert!(fake.sent.borrow().contains(&json!({ "upload": "custom bytes" })));
    });
}

#[test]
fn a_missing_file_of_a_failed_answer_is_given_up_without_repeating_its_siblings() {
    local(async {
        let (_root, state) = temp();
        let valid = write(&format!("{state}/workspace/cover.jpg"), "image bytes");
        let call = json!({ "name": "send.batch", "payload": { "images": [valid, format!("{state}/workspace/page-3.png")] } });
        seed(&state, vec![json!({ "id": "terminal", "state": "failed", "content": format!("Old image set\n```tool-call\n{}\n```", stringify(&call)) })]);
        let fake = TestChannel::new();
        assert_eq!(redeliver_recovered_core_obligations(redelivery(&fake, &state, Locale::Zh)).await, counts(0, 0, 1));
        assert_eq!(fake.calls(), 0);
        let (row, _, error) = state_of(&state, "terminal").await;
        assert_eq!((row.as_str(), error.as_deref()), ("abandoned", Some("unrecoverable delivery directives: not-found")));
    });
}

#[test]
fn reminders_and_other_tools_never_run_again() {
    local(async {
        let (_root, state) = temp();
        let post = stringify(&json!({ "name": "send.post", "payload": { "post": { "text": "Do not repeat" } } }));
        let cron = stringify(&json!({ "in": "1h", "prompt": "Do not reschedule" }));
        seed(
            &state,
            vec![
                json!({ "id": "tools", "state": "pending", "content": format!("Keep this answer.\n```tool-call\n{post}\n```\n[cron-add:{cron}]") }),
                json!({ "id": "only", "chatId": "gw_two", "state": "pending", "content": format!("[cron-add:{cron}]") }),
            ],
        );
        let fake = TestChannel::new();
        assert_eq!(redeliver_recovered_core_obligations(redelivery(&fake, &state, Locale::Zh)).await, counts(2, 0, 0));
        assert_eq!(fake.texts(), ["Keep this answer.", "恢复的回复只包含不适合自动重跑的操作，因此已跳过这些操作。"]);
    });
}

#[test]
fn only_this_apps_conversations_are_claimed_and_each_takes_its_turn() {
    local(async {
        let (_root, state) = temp();
        seed(&state, vec![json!({ "id": "mine", "state": "pending" }), json!({ "id": "feishu", "chatId": "oc_previous" })]);
        let fake = TestChannel::new();
        let turns: Rc<RefCell<Vec<String>>> = Rc::default();
        let noted = turns.clone();
        let in_conversation = Rc::new(move |chat: String, recover| {
            noted.borrow_mut().push(chat);
            recover
        });
        let input = Redelivery { in_conversation, ..redelivery(&fake, &state, Locale::Zh) };
        assert_eq!(redeliver_recovered_core_obligations(input).await, counts(1, 0, 0));
        assert_eq!(*turns.borrow(), ["gw_chat"]);
        assert_eq!(state_of(&state, "feishu").await, ("attempting".into(), 0.0, None));
    });
}

#[test]
fn a_long_answer_with_its_own_file_comes_back_whole() {
    local(async {
        let (_root, state) = temp();
        let text = format!("{}LONG_LEDGER_END", "完整正文🙂\n".repeat(100_000));
        let owed = DeliveryObligationInput {
            channel: DeliveryChannel::Lark,
            chat_id: "gw_chat".into(),
            conversation_key: Some("lark:gw_chat".into()),
            reply_to: None,
            reply_in_thread: None,
            content: text.clone(),
            allow_large_content: true,
        };
        let id = record_delivery_obligation(&state, owed).await.unwrap();
        mark_delivery_attempting(&state, &id).await;
        let path = resolve_delivery_obligations_path(&state);
        let stored = std::fs::read_to_string(&path).unwrap();
        assert!(stored.len() < 2000);
        let mut stored = parse(&stored).unwrap();
        stored["obligations"][0]["ownerPid"] = DEAD_PID.into();
        write(&path, stringify(&stored));
        let fake = TestChannel::new();
        assert_eq!(redeliver_recovered_core_obligations(redelivery(&fake, &state, Locale::Zh)).await, counts(1, 0, 0));
        let texts = fake.texts();
        assert!(texts.len() == 1 && texts[0].starts_with("♻️") && texts[0].ends_with(&text));
    });
}

#[test]
fn a_whole_file_answer_gets_the_marker_in_a_message_of_its_own() {
    local(async {
        let (_root, state) = temp();
        seed(&state, vec![json!({ "id": "file", "content": "```file:note.md\n# Hi\n```" })]);
        let fake = TestChannel::new();
        assert_eq!(redeliver_recovered_core_obligations(redelivery(&fake, &state, Locale::En)).await, counts(1, 0, 0));
        let contents = fake.contents();
        assert!(contents[0].str_prop("markdown").unwrap().starts_with("♻️"));
        assert_eq!(contents[1]["file"].str_prop("fileName"), Some("note.md"));
    });
}

#[test]
fn valid_siblings_are_delivered_beside_a_missing_file() {
    local(async {
        let (_root, state) = temp();
        let valid = write(&format!("{state}/workspace/ok.txt"), "ok");
        let fake = TestChannel::new();
        let text = format!("Both files\n[send-file:{valid}]\n[send-file:{state}/workspace/missing.txt]");
        let done = deliver_core_response(DeliverResponse::new(fake.channel(), runtime(), "gw_chat", text, state.as_str())).await.unwrap();
        assert!(!done.ok && done.text_delivered);
        let contents = fake.contents();
        assert_eq!(contents[0], json!({ "file": { "source": "ok", "fileName": "ok.txt" } }));
        assert_eq!(contents.last().unwrap(), &json!({ "markdown": "Both files" }));
        assert_eq!(contents.len(), 3);
    });
}
