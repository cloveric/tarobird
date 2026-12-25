//! What delivery keeps on disk: audit and timeline entries, usage limits and
//! received files.
mod support;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use support::{TestChannel, local, temp, write};
use tb_core_api::AppDeliveryReceipt;
use tb_delivery::app_delivery::strip_already_delivered_app_artifacts;
use tb_delivery::delivery_followup::{DeliveryDirectivePreflight, preflight_core_response_delivery_directives};
use tb_delivery::files::*;
use tb_delivery::redaction::redact_core_sensitive_text;
use tb_delivery::shared::turn_bookkeeping::*;
use tb_delivery::stale_response_guard::*;
use tb_engine_api::{AdapterUsage, Locale};
use tb_js::hash::sha256_hex;
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::time::now_ms;
use tb_js::{JsError, Value, json};
use tb_media::delivery_preflight::CoreDeliveryPreflightInput;
use tb_media::message_normalizer::{AttachmentKind, NormalizedAttachment};
use tb_state::delivery_obligation_store::*;

fn message() -> CommandMessage {
    CommandMessage {
        chat_id: 123,
        user_id: 456,
        chat_type: "private".into(),
        message_thread_id: None,
        conversation_key: "chat:123".into(),
        text: "hello".into(),
    }
}

type Sent = Rc<RefCell<Vec<String>>>;

fn context() -> (TurnContext, Sent) {
    let sent = Sent::default();
    let noted = sent.clone();
    let context = TurnContext {
        send_message: Rc::new(move |text| {
            noted.borrow_mut().push(text);
            Box::pin(async { Ok(()) })
        }),
        instance_name: Some("default".into()),
        update_id: Some(77),
        on_handle_outcome: None,
    };
    (context, sent)
}

fn lines(state: &str, name: &str) -> Vec<Value> {
    std::fs::read_to_string(format!("{state}/{name}")).unwrap_or_default().lines().map(|line| parse(line).unwrap()).collect()
}

/// Every field of `part` is in `whole` with the same value.
#[track_caller]
fn includes(whole: &Value, part: Value) {
    for (key, value) in part.as_object().unwrap() {
        if value.is_object() { includes(&whole[key], value.clone()) } else { assert_eq!(&whole[key], value, "{key} of {whole}") }
    }
}

#[test]
fn commands_and_replies_are_audited() {
    local(async {
        let (_root, state) = temp();
        let outcomes: Rc<RefCell<Vec<(&str, Option<String>)>>> = Rc::default();
        let noted = outcomes.clone();
        let observe: Rc<dyn Fn(&'static str, Option<&str>)> = Rc::new(move |outcome, detail| noted.borrow_mut().push((outcome, detail.map(str::to_owned))));
        let context = TurnContext { on_handle_outcome: Some(observe), ..context().0 };
        let done = CommandSuccess { started_at: now_ms() - 25, command: "help", response_text: Some("hello world"), metadata: Default::default() };
        append_command_success_audit_event_best_effort(&state, &context, &message(), done).await;
        let failed = AuditDetail { detail: Some("unauthorized".into()), metadata: None };
        append_update_handle_audit_event_best_effort(&state, &context, &message(), "error", failed).await;
        let reply = AuditDetail { detail: Some("Pair this chat".into()), metadata: json!({ "attachments": 1 }).as_object().cloned() };
        append_update_reply_audit_event_best_effort(&state, &context, &message(), reply).await;

        let audit = lines(&state, "audit.log.jsonl");
        includes(
            &audit[0],
            json!({
                "type": "update.handle", "instanceName": "default", "chatId": 123, "userId": 456, "updateId": 77, "outcome": "success",
                "metadata": { "command": "help", "attachments": 0, "responseChars": 11, "chunkCount": 1 },
            }),
        );
        assert!(audit[0]["metadata"].i64_prop("durationMs").unwrap() >= 25);
        includes(&audit[1], json!({ "outcome": "error", "detail": "unauthorized", "metadata": { "failureCategory": "auth" } }));
        includes(
            &audit[2],
            json!({ "type": "update.reply", "updateId": 77, "outcome": "reply", "detail": "Pair this chat", "metadata": { "attachments": 1 } }),
        );
        let timeline = lines(&state, "timeline.log.jsonl");
        includes(
            &timeline[0],
            json!({ "type": "command.handled", "channel": "gateway", "outcome": "success", "metadata": { "command": "help", "responseChars": 11 } }),
        );
        assert_eq!(*outcomes.borrow(), [("success", None), ("error", Some("unauthorized".into()))]);
    });
}

#[test]
fn a_used_up_budget_is_told_and_recorded() {
    local(async {
        let (_root, state) = temp();
        let (context, sent) = context();
        assert!(!maybe_reply_with_budget_exhausted(&state, Some(0.5), Locale::En, &context, &message()).await.unwrap());
        let usage = AdapterUsage { input_tokens: 11, output_tokens: 7, cached_tokens: Some(2), cost_usd: Some(0.75), ..AdapterUsage::default() };
        record_turn_usage_and_budget_audit(&state, Some(0.5), &context, &message(), Some(&usage)).await.unwrap();
        assert!(sent.borrow().is_empty());
        assert!(maybe_reply_with_budget_exhausted(&state, Some(0.5), Locale::En, &context, &message()).await.unwrap());
        assert!(!maybe_reply_with_budget_exhausted(&state, None, Locale::En, &context, &message()).await.unwrap());
        assert!(sent.borrow().len() == 1 && sent.borrow()[0].contains("Budget exhausted"));
        let details: Vec<Value> = lines(&state, "audit.log.jsonl").iter().map(|entry| entry["detail"].clone()).collect();
        assert_eq!(details, ["budget threshold reached: $0.7500 / $0.50", "budget exhausted"]);
        let timeline = lines(&state, "timeline.log.jsonl");
        includes(&timeline[0], json!({ "type": "budget.threshold_reached", "channel": "gateway", "detail": "budget threshold reached: $0.7500 / $0.50" }));
        includes(&timeline[1], json!({ "type": "budget.blocked", "channel": "gateway", "detail": "budget exhausted" }));
    });
}

fn attachment(name: Option<&str>, key: &str, size: Option<f64>) -> NormalizedAttachment {
    NormalizedAttachment {
        kind: AttachmentKind::File,
        file_key: key.into(),
        file_name: name.map(str::to_owned),
        file_size: size,
        mime: None,
        recording: None,
        source_message_id: None,
    }
}

#[test]
fn received_files_keep_apart_and_an_oversize_one_is_not_fetched() {
    local(async {
        let (_root, state) = temp();
        let fake = TestChannel::new();
        for key in ["one", "two", "three"] {
            fake.files.borrow_mut().insert(key.into(), Ok(key.into()));
        }
        let channel = fake.channel();
        let fetch = async |attachments: &[NormalizedAttachment]| {
            download_core_attachments(DownloadAttachments { channel: &channel, state_dir: &state, message_id: "m/1", attachments }).await
        };
        let same =
            [attachment(Some("IMG_001.jpg"), "one", None), attachment(Some("IMG_001.jpg"), "two", None), attachment(Some("IMG_001-2.jpg"), "three", None)];
        let files = fetch(&same).await.unwrap();
        let contents: Vec<String> = files.iter().map(|file| std::fs::read_to_string(&file.local_path).unwrap()).collect();
        assert_eq!(contents, ["one", "two", "three"]);
        // A merged burst: the App gives a file only for the message that has it.
        fetch(&[NormalizedAttachment { source_message_id: Some("m/0".into()), ..attachment(None, "one", None) }, attachment(None, "two", None)]).await.unwrap();
        let fetched = fake.fetched.take();
        assert_eq!(fetched[3..], [("m/0".to_owned(), "one".to_owned()), ("m/1".to_owned(), "two".to_owned())]);
        let error = fetch(&[attachment(Some("big.iso"), "one", Some(6.0 * 1024.0 * 1024.0 * 1024.0))]).await.unwrap_err();
        assert_eq!(attachment_too_large(&error).unwrap().attachment_name.as_deref(), Some("big.iso"));
        let error = fetch(&[attachment(Some("gone.txt"), "none", None)]).await.unwrap_err();
        assert_eq!(error.message(), "Lark attachment download failed for file gone.txt: missing resource");
        // An error that already says so is passed on.
        fake.files.borrow_mut().insert("large".into(), Err(error_too_large()));
        assert!(attachment_too_large(&fetch(&[attachment(None, "large", None)]).await.unwrap_err()).is_some());
    });
}

fn error_too_large() -> JsError {
    attachment_too_large_error(AttachmentTooLarge { attachment_kind: AttachmentKind::File, attachment_bytes: 2.0, limit_bytes: 1.0, attachment_name: None })
}

#[test]
fn old_working_copies_go_after_their_time() {
    local(async {
        for retention in [0.0, 3.0] {
            let (_root, state) = temp();
            for name in [".tarobot-files", ".lark-files"] {
                for id in ["current", "expired", "recent"] {
                    let folder = format!("{state}/workspace/{name}/{id}");
                    write(&format!("{folder}/file.txt"), id);
                    if id == "expired" {
                        let old = SystemTime::now() - Duration::from_secs(5 * 86_400);
                        std::fs::File::open(&folder).unwrap().set_modified(old).unwrap();
                    }
                }
            }
            cleanup_core_message_artifacts(&state, "current", retention).await.unwrap();
            for name in [".tarobot-files", ".lark-files"] {
                let mut left: Vec<String> =
                    std::fs::read_dir(format!("{state}/workspace/{name}")).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
                left.sort();
                assert_eq!(left, if retention > 0.0 { ["current", "recent"] } else { ["expired", "recent"] });
            }
        }
    });
}

#[test]
fn a_cut_repeat_of_an_old_answer_is_only_suspected_after_tools_ran() {
    const OLD: &str = "可以，这版更像微信一点，但抓手还在：第一，保留核心结论；第二，补充执行步骤；第三，明确下一步负责人。";
    const CUT: &str = "可以，这版更像微信一点，但抓手还在。";
    assert!(is_replay_safe_core_tool_name("WebSearch") && is_replay_safe_core_tool_name("Read"));
    assert!(!is_replay_safe_core_tool_name("Write") && !is_replay_safe_core_tool_name("mcp__unknown__lookup"));
    assert!(is_truncated_previous_core_response(CUT, OLD));
    assert!(!is_truncated_previous_core_response("检查完成，没有发现新的错误。", "检查完成，没有发现新的错误。"));
    assert!(!is_truncated_previous_core_response("检查完成", "检查完成后我继续运行了全量测试，并确认所有服务均已恢复。"));
    assert!(!is_truncated_previous_core_response("目前没有发现问题。", "目前没有发现问题。可以继续。"));
    local(async {
        let (_root, state) = temp();
        let owed = DeliveryObligationInput {
            channel: DeliveryChannel::Lark,
            chat_id: "gw_chat".into(),
            conversation_key: Some("lark:gw_chat".into()),
            reply_to: Some("msg_previous".into()),
            reply_in_thread: None,
            content: OLD.into(),
            allow_large_content: false,
        };
        let id = record_delivery_obligation(&state, owed).await.unwrap();
        mark_delivery_delivered(&state, &id).await;
        let suspected = async |response_text: &str, reply_to: &str, tools: bool, unsafe_tools: bool| {
            let input = SuspectedStaleResponse {
                state_dir: &state,
                conversation_key: "lark:gw_chat",
                reply_to,
                response_text,
                saw_tool_activity: tools,
                saw_unsafe_tool_activity: unsafe_tools,
            };
            is_suspected_stale_core_response(input).await
        };
        assert!(suspected(CUT, "msg_current", true, false).await);
        assert!(!suspected(CUT, "msg_current", false, false).await);
        assert!(!suspected(CUT, "msg_current", true, true).await);
        assert!(!suspected(CUT, "msg_previous", true, false).await);
        assert!(!suspected(&format!("{CUT}\n[send-file:/tmp/result.txt]"), "msg_current", true, false).await);
    });
}

#[test]
fn secrets_are_removed_from_details() {
    let text = redact_core_sensitive_text(r#"app_secret=sk-live {"token":"abc123"} Authorization: Bearer tenant-token"#);
    assert!(!text.contains("sk-live") && !text.contains("abc123") && !text.contains("tenant-token"), "{text}");
}

#[test]
fn a_file_already_sent_by_the_engines_tool_is_not_sent_again() {
    local(async {
        let (_root, state) = temp();
        let actual = write(&format!("{state}/workspace/draft paper.txt"), "delivered");
        let encoded = format!("{state}/workspace/draft%20paper.txt");
        let receipt = [AppDeliveryReceipt { path: actual.clone(), message_id: "m".into(), sha256: sha256_hex("delivered") }];
        let marker = format!("[send-file:{encoded}]");
        assert_eq!(strip_already_delivered_app_artifacts(&marker, &receipt, &[]).await, "");
        assert_eq!(strip_already_delivered_app_artifacts(&marker, &[], std::slice::from_ref(&actual)).await, "");
        assert_eq!(strip_already_delivered_app_artifacts(&marker, &[], std::slice::from_ref(&encoded)).await, "");
        let other = format!("{state}/workspace/other.txt");
        let call = stringify(&json!({ "name": "send.batch", "payload": { "files": [{ "path": actual }, { "path": other, "caption": "other caption" }] } }));
        let text = format!("[send-file:{actual}]\n`[send-file:{actual}]`\n```tool-call\n{call}\n```");
        let cleaned = strip_already_delivered_app_artifacts(&text, &receipt, &[]).await;
        assert_eq!(cleaned.matches("draft paper.txt").count(), 1);
        assert!(cleaned.contains(&format!("`[send-file:{actual}]`")) && cleaned.contains("other caption") && cleaned.contains("other.txt"));
        // New bytes at the same path are a new file, and a literal name wins.
        write(&actual, "new version");
        assert_eq!(strip_already_delivered_app_artifacts(&marker, &receipt, &[]).await, marker);
        write(&encoded, "literal");
        assert_eq!(strip_already_delivered_app_artifacts(&marker, &[], std::slice::from_ref(&actual)).await, marker);
    });
}

#[test]
fn encoded_spaces_find_the_file_and_nothing_else_is_decoded() {
    local(async {
        let (root, state) = temp();
        let workspace = format!("{state}/workspace");
        let context = CoreDeliveryPreflightInput { state_dir: Some(state.clone()), workspace_override: Some(workspace.clone()), ..Default::default() };
        let check = async |text: String| -> DeliveryDirectivePreflight { preflight_core_response_delivery_directives(&text, &context).await };
        let tag = |file: &str| format!("[send-file:{workspace}/{file}]");
        let real = write(&format!("{workspace}/preview + draft.txt"), "test");
        let batch = format!("[tool:{}]", stringify(&json!({ "name": "send.batch", "payload": { "files": [real.replace(" + ", "%20+%20")] } })));
        let both = check(format!("{batch}\n[send-file:{real}]")).await;
        assert_eq!((both.issues.len(), both.artifact_count, both.accepted_artifacts.len()), (0, 2, 1));
        assert_eq!(both.accepted_artifacts[0].path, real);
        for name in ["a b.txt", "a%20b.txt", "a+b.txt"] {
            write(&format!("{workspace}/{name}"), name);
        }
        assert_eq!(check(format!("{}\n{}", tag("a%20b.txt"), tag("a b.txt"))).await.accepted_artifacts.len(), 2);
        for name in ["a%2520b.txt", "a%2Bb.txt", "a%20b.txt%20", "a%ZZb.txt"] {
            assert_eq!(check(tag(name)).await.issues[0].reason.as_str(), "not-found", "{name}");
        }
        write(&format!("{workspace}/safe dir/.env"), "fixture");
        write(&format!("{}/outside file.txt", root.0), "fixture");
        let refused = check(format!("{}\n[send-file:{}/outside%20file.txt]", tag("safe%20dir/.env"), root.0)).await;
        let reasons: Vec<&str> = refused.issues.iter().map(|issue| issue.reason.as_str()).collect();
        assert_eq!(reasons, ["credentials-file", "outside-workspace"]);
    });
}
