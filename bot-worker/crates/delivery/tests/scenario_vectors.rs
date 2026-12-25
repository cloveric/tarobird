//! Replays whole deliveries that `bot-worker/vectors/delivery-scenarios.ts`
//! recorded from the TypeScript: every message, every refusal, the timeline,
//! the reminders and the tracked cards.
#![cfg(unix)]
mod support;

use std::rc::Rc;

use async_trait::async_trait;
use futures_util::StreamExt;
use support::{TestChannel, local, runtime, temp, write};
use tb_core_api::{Scheduler, SendInput};
use tb_delivery::delivery::{CronMutations, DeliverResponse, deliver_core_response};
use tb_delivery::delivery_followup::{DeliveryDirectivePreflight, preflight_core_response_delivery_directives, should_repair_core_delivery_followup};
use tb_js::json::{Value, ValueExt, parse, stringify};
use tb_js::{JsError, Res, json, obj, re};
use tb_media::delivery_preflight::CoreDeliveryPreflightInput;
use tb_state::cron_store::{CronChannel, CronJobInput, CronStore};
use tb_state::cron_store_schema::{CronDeliveryMode, CronJobRecord};

struct TestScheduler(Rc<TestChannel>);

#[async_trait(?Send)]
impl Scheduler for TestScheduler {
    async fn refresh(&self) -> Res {
        self.0.sent.borrow_mut().push(json!({ "scheduler": "refresh" }));
        Ok(())
    }
    async fn run_job_now(&self, job_id: &str) -> Res<bool> {
        self.0.sent.borrow_mut().push(json!({ "scheduler": "run", "id": job_id }));
        Ok(true)
    }
}

/// `prepare` in the recorder. `state` and its workspace exist already.
fn prepare(root: &str, state: &str, scenario: &Value) {
    let workspace = format!("{state}/workspace");
    std::fs::create_dir_all(format!("{workspace}/folder")).unwrap();
    let files: [(&str, &[u8]); 11] = [
        ("a.txt", b"A"),
        ("b.png", b"\x89PNG\r\n\x1a\npng"),
        ("c.MP4", b"mp4"),
        ("d.mp3", b"mp3"),
        ("报告 (1).pdf", b"pdf"),
        ("empty.txt", b""),
        (".env", b"K=1"),
        ("e.png", b"e"),
        ("f.jpg", b"f"),
        ("g.webp", b"g"),
        ("out/r.txt", b"r"),
    ];
    for (name, body) in files {
        write(&format!("{workspace}/{name}"), body);
    }
    for (name, body) in [("outside/o.txt", "o"), ("outside/p.png", "p"), ("extra/x.txt", "x")] {
        write(&format!("{root}/{name}"), body);
    }
    for (index, mib) in scenario.f64_prop("big").into_iter().flat_map(|mib| (0..4).map(move |index| (index, mib as u64))) {
        std::fs::File::create(format!("{workspace}/big{index}.png")).unwrap().set_len(mib * 1024 * 1024).unwrap();
    }
    std::os::unix::fs::symlink(format!("{workspace}/a.txt"), format!("{workspace}/link.txt")).unwrap();
    std::os::unix::fs::symlink(format!("{root}/outside/o.txt"), format!("{workspace}/away.txt")).unwrap();
    std::fs::hard_link(format!("{workspace}/a.txt"), format!("{workspace}/hard.txt")).unwrap();
    let locale = scenario.str_prop("locale").unwrap_or("zh");
    let bypass = (scenario["bypass"] == true).then_some("bypass");
    write(&format!("{state}/config.json"), stringify(&obj! { "engine": "codex", "timezone": "Asia/Tokyo", "locale": locale, "approvalMode" ?: bypass }));
}

async fn add_jobs(store: &CronStore) -> String {
    let job = |cron_expr: &str, prompt: &str| CronJobInput {
        channel: Some(CronChannel::Lark),
        chat_id: 11,
        user_id: 12,
        chat_type: Some("private".into()),
        lark_chat_id: Some("gw_1".into()),
        conversation_key: Some("lark:gw_1".into()),
        locale: Some("zh".into()),
        cron_expr: cron_expr.into(),
        prompt: prompt.into(),
        ..Default::default()
    };
    let first = store.add(CronJobInput { delivery_mode: Some(CronDeliveryMode::Agent), ..job("0 9 * * *", "每天的事") }).await.unwrap();
    let once = CronJobInput {
        target_at: Some("2031-05-27T04:30:00.000Z".into()),
        run_once: Some(true),
        description: Some("说明".into()),
        delivery_mode: Some(CronDeliveryMode::Notify),
        enabled: Some(false),
        ..job("30 13 27 5 *", "一次的事")
    };
    store.add(once).await.unwrap();
    let other = CronJobInput { chat_id: 99, conversation_key: Some("lark:gw_2".into()), lark_chat_id: Some("gw_2".into()), ..job("0 9 * * *", "别人的") };
    store.add(other).await.unwrap();
    first.id
}

fn show_preflight(preflight: &DeliveryDirectivePreflight) -> Value {
    let issues = preflight.issues.iter().map(|issue| {
        obj! {
            "path": issue.path.as_str(), "kind" ?: issue.kind.map(|kind| kind.as_str()), "caption" ?: issue.caption.as_deref(),
            "reason": issue.reason.as_str(), "realPath" ?: issue.real_path.as_deref(), "fileBytes" ?: issue.file_bytes,
            "workspaceRoot" ?: issue.workspace_root.as_deref(),
        }
    });
    let accepted = preflight.accepted_artifacts.iter().map(|artifact| {
        obj! {
            "path": artifact.path.as_str(), "kind": artifact.kind.as_str(), "caption" ?: artifact.caption.as_deref(),
            "fileIdentity" ?: artifact.file_identity.as_ref().map(|_| "#"),
        }
    });
    json!({
        "sawDirective": preflight.saw_directive, "artifactCount": preflight.artifact_count, "issues": issues.collect::<Vec<_>>(),
        "acceptedArtifacts": accepted.collect::<Vec<_>>(), "deliveryMessages": preflight.delivery_messages,
    })
}

/// `asError` in the recorder.
fn as_error(failure: &Value) -> JsError {
    let mut error = JsError::new(failure.str_prop("message").unwrap());
    for (key, value) in failure.as_object().unwrap() {
        error = match key.as_str() {
            "message" => error,
            "cause" => error.with_cause(as_error(value)),
            "code" => error.with_code(value.as_str().unwrap()),
            _ => error.with(key, value.clone()),
        };
    }
    error
}

fn pictures(input: &SendInput) -> usize {
    let SendInput::Card(card) = input else { return 0 };
    card.body["body"].arr_prop("elements").into_iter().flatten().filter(|element| element.str_prop("tag") == Some("img")).count()
}

async fn replay(scenario: &Value) -> Value {
    let (root, state) = temp();
    let root = root.0.as_str();
    prepare(root, &state, scenario);
    let store = CronStore::new(&state, Some("Asia/Tokyo"));
    let job = if scenario["seeded"] == true { add_jobs(&store).await } else { String::new() };
    let real = |text: &str| text.replace("{ROOT}", root).replace("{JOB}", &job);
    let fake = TestChannel::new();
    let refused: Vec<u64> = scenario.arr_prop("fail").into_iter().flatten().filter_map(Value::as_u64).collect();
    let error = scenario.prop("error").map_or_else(|| JsError::new("send refused"), as_error);
    let card_limit = scenario.i64_prop("cardLimit").map_or(usize::MAX, |limit| limit as usize);
    let removed = |kind: &str| scenario.prop("removes").filter(|removes| removes["on"] == kind).map(|removes| real(removes.str_prop("file").unwrap()));
    let remove = |removed: &Option<String>, index: usize| {
        if let Some(file) = removed.as_ref().filter(|_| index == 0) {
            let _ = std::fs::remove_file(file);
        }
    };
    let gone = removed("send");
    fake.on_send(move |index, input| {
        remove(&gone, index);
        let fails = pictures(input) > card_limit || refused.contains(&(index as u64));
        let result = if fails { Err(error.clone()) } else { Ok(()) };
        Box::pin(async { result })
    });
    let (gone, no_keys) = (removed("upload"), scenario["noKeys"] == true);
    let bad_uploads: Vec<u64> = scenario.arr_prop("badUploads").into_iter().flatten().filter_map(Value::as_u64).collect();
    *fake.on_upload.borrow_mut() = Some(Rc::new(move |index| {
        remove(&gone, index);
        if bad_uploads.contains(&(index as u64)) {
            return Err(JsError::new("upload_failed"));
        }
        Ok(Some(if no_keys { String::new() } else { format!("att_{}", index + 1) }))
    }));
    let folders = match &scenario["folders"] {
        Value::Array(folders) => Ok(folders.iter().map(|folder| real(folder.as_str().unwrap())).collect()),
        Value::String(_) => Err(JsError::new("offline")),
        _ => Ok(Vec::new()),
    };
    *fake.folders.borrow_mut() = Some(folders);
    let service = runtime();
    if scenario["cron"] == true {
        *service.scheduler.borrow_mut() = Some(Rc::new(TestScheduler(fake.clone())));
    }
    let text = real(scenario.str_prop("text").unwrap());
    let given = &scenario["input"];
    let own = |key: &str| given.str_prop(key).map(&real);
    let input = DeliverResponse {
        reply_to: own("replyTo"),
        reply_in_thread: given["replyInThread"] == true,
        request_output_dir: own("requestOutputDir"),
        workspace_override: own("workspaceOverride"),
        conversation_key: own("conversationKey"),
        group: given.str_prop("bridgeChatType").map(|kind| kind == "group"),
        bridge_chat_id: given.i64_prop("bridgeChatId"),
        bridge_user_id: given.i64_prop("bridgeUserId"),
        lark_thread_id: own("larkThreadId"),
        lark_message_id: own("larkMessageId"),
        instance_name: own("instanceName"),
        send_text: given["sendText"] != false,
        cron_mutations: match (given["allowCronMutations"] == false, given.str_prop("cronMutationContext")) {
            (false, _) => CronMutations::Allowed,
            (true, Some("discussion")) => CronMutations::Discussion,
            (true, _) => CronMutations::Scheduled,
        },
        ..DeliverResponse::new(fake.channel(), service.clone(), "gw_1", text.as_str(), state.as_str())
    };
    let outcome = match deliver_core_response(input).await {
        Ok(done) => json!({ "result": { "ok": done.ok, "textDelivered": done.text_delivered } }),
        Err(error) => json!({ "error": format!("{}: {}", error.name(), error.message()) }),
    };
    let context = CoreDeliveryPreflightInput {
        state_dir: Some(state.clone()),
        request_output_dir: own("requestOutputDir"),
        workspace_override: own("workspaceOverride"),
        ..Default::default()
    };
    let preflight = preflight_core_response_delivery_directives(&text, &context).await;
    let repair = should_repair_core_delivery_followup("好了吗", &format!("已经发送了\n{text}"), &context).await;
    let log = std::fs::read_to_string(format!("{state}/timeline.log.jsonl")).unwrap_or_default();
    let timeline: Vec<Value> = log
        .lines()
        .map(|line| {
            let mut event = parse(line).unwrap();
            event.as_object_mut().unwrap().shift_remove("timestamp").expect("timestamp");
            event
        })
        .collect();
    let records: Vec<CronJobRecord> = if scenario["cron"] == true { store.list().await.unwrap() } else { Vec::new() };
    let jobs: Vec<Value> = records
        .iter()
        .map(|record| {
            let mut record = serde_json::to_value(record).unwrap();
            for key in ["createdAt", "updatedAt"] {
                record.as_object_mut().unwrap().shift_remove(key);
            }
            record
        })
        .collect();
    let choices: Vec<Value> = service
        .choice_cards
        .values()
        .iter()
        .map(|card| {
            // A handle's card id, sequence and kind are the same for every App card.
            let handle =
                card.handle.as_ref().map(|handle| obj! { "messageId": handle.message_id(), "cardId": handle.message_id(), "sequence": 0, "native": true });
            obj! {
                "messageId": card.message_id.as_str(), "handle" ?: handle, "originalCard" ?: card.original_card.clone(),
                "preserveBody" ?: card.preserve_body.then_some(true), "status": if card.resolved.get() { "resolved" } else { "active" },
            }
        })
        .collect();
    let sent = Value::Array(fake.sent.borrow().clone());
    let all = json!({ "outcome": outcome, "sent": sent, "preflight": show_preflight(&preflight), "timeline": timeline, "jobs": jobs, "choices": choices });
    let mut shown = stringify(&all).replace(root, "{ROOT}");
    let mut ids: Vec<&str> = records.iter().map(|record| record.id.as_str()).collect();
    if !job.is_empty() && !ids.contains(&job.as_str()) {
        ids.insert(0, &job);
    }
    for (at, id) in ids.iter().enumerate() {
        shown = shown.replace(id, &format!("{{JOB{at}}}"));
    }
    for record in records.iter().filter(|record| record.run_once) {
        shown = shown.replace(&format!("\"cronExpr\":\"{}\"", record.cron_expr), "\"cronExpr\":\"{ONCE}\"");
    }
    if scenario.str_prop("text").unwrap().contains("\"in\":") {
        shown = re!(r"\d{4}-\d\d-\d\dT[\d:.]+Z", "g").replace_all(&shown, "{TIME}");
        shown = re!(r"\d{4}-\d\d-\d\d \d\d:\d\d", "g").replace_all(&shown, "{WHEN}");
    }
    let mut all = parse(&shown).unwrap();
    all["repair"] = repair.into();
    all
}

#[test]
fn deliveries_match() {
    let scenarios = parse(include_str!("../../../vectors/delivery-scenarios.json")).unwrap();
    local(async {
        let mut wrong = Vec::new();
        let replays = futures_util::stream::iter(scenarios.as_array().unwrap()).map(async |scenario| (scenario, replay(scenario).await));
        let mut replays = std::pin::pin!(replays.buffered(24).enumerate());
        while let Some((index, (scenario, actual))) = replays.next().await {
            for key in ["outcome", "sent", "timeline", "jobs", "choices", "preflight", "repair"] {
                if actual[key] != scenario[key] {
                    wrong.push(format!("#{index} {key} of {}\n  is     {}\n  not    {}", scenario["text"], stringify(&actual[key]), stringify(&scenario[key])));
                }
            }
        }
        assert!(wrong.is_empty(), "{} differences\n{}", wrong.len(), wrong.iter().take(12).cloned().collect::<Vec<_>>().join("\n"));
    });
}
