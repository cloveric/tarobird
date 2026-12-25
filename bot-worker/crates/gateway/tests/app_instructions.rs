//! The App instructions against recorded results of the TypeScript
//! (`bot-worker/vectors/app-tools-instructions.ts`).
use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

use tb_engine_api::Engine;
use tb_engine_kit::Env;
use tb_gateway::agent_instructions::*;
use tb_gateway::{design_guidance, widget_guidance};
use tb_js::hash::{sha256_hex, uuid};
use tb_js::json::{ValueExt, stringify};
use tb_js::{Value, json, obj};
use tb_media::agent_instructions_core as core;
use tb_media::shared::tool_tags::{extract_core_tool_tag_matches, parse_core_tool_tag_payload};

static RECORDED: LazyLock<Value> = LazyLock::new(|| json::parse(include_str!("../../../vectors/app-tools-instructions.json")).unwrap());

fn list(name: &str) -> &'static [Value] {
    RECORDED.arr_prop(name).unwrap()
}

/// Compares with a recorded result: an index into `outputs`, or null.
#[track_caller]
fn check(actual: Option<&str>, expected: &Value, what: &str) {
    let expected = expected.as_u64().map(|index| list("outputs")[index as usize].as_str().unwrap());
    let same = match (actual, expected) {
        (Some(actual), Some(expected)) => actual == expected || expected.strip_prefix("sha256:").is_some_and(|hash| hash == sha256_hex(actual)),
        (None, None) => true,
        _ => false,
    };
    assert!(same, "{what}\n--- expected\n{expected:?}\n--- actual\n{actual:?}");
}

fn context(name: &str) -> AppInstructionContext {
    use AppInstructionContext as Context;
    match name {
        "chat" => Context::Chat,
        "card" => Context::Card,
        "comment" => Context::Comment,
        "cron" => Context::Cron,
        "bus" => Context::Bus,
        "meeting" => Context::Meeting,
        "discussion" => Context::Discussion,
        _ => unreachable!("{name}"),
    }
}

fn engine(value: &Value) -> Option<Engine> {
    value.as_str().map(|name| serde_json::from_value(name.into()).unwrap())
}

fn options(value: &Value) -> AppInstructionOptions {
    let flag = |name: &str| value.bool_prop(name).unwrap_or(false);
    AppInstructionOptions {
        engine: engine(&value["engine"]),
        claude_chrome: flag("claudeChrome"),
        timezone: value.str_prop("timezone").map(str::to_owned),
        context: value.str_prop("context").map(context).unwrap_or_default(),
        ticket_worker: flag("ticketWorker"),
        bot_message_task: flag("botMessageTask"),
        widgets_enabled: value.bool_prop("widgetsEnabled"),
        native_widgets: flag("nativeWidgets"),
        native_delivery: flag("nativeDelivery"),
        native_batch_delivery: flag("nativeBatchDelivery"),
    }
}

/// Numbers texts as they first appear.
#[derive(Default)]
struct Numbered(HashMap<String, usize>);

impl Numbered {
    fn number(&mut self, text: &str) -> usize {
        let next = self.0.len();
        self.0.get(text).copied().unwrap_or_else(|| {
            self.0.insert(text.to_owned(), next);
            next
        })
    }

    fn sha256(self) -> String {
        let mut texts: Vec<_> = self.0.into_iter().collect();
        texts.sort_by_key(|(_, number)| *number);
        sha256_hex(stringify(&texts.into_iter().map(|(text, _)| text).collect::<Vec<_>>()))
    }
}

/// All combinations of the flags, in the order of the recording.
fn matrix(group: &Value) -> Vec<AppInstructionOptions> {
    let mut all = Vec::new();
    for bits in 0..16u32 {
        for widgets_enabled in [None, Some(false), Some(true)] {
            for native in 0..8u32 {
                // The first loop of the recording is the highest bit.
                let (flag, native) = (|bit: u32| bits >> bit & 1 == 1, |bit: u32| native >> bit & 1 == 1);
                all.push(AppInstructionOptions {
                    engine: engine(&group["engine"]),
                    context: context(group.str_prop("context").unwrap()),
                    claude_chrome: flag(3),
                    timezone: flag(2).then(|| "Asia/Shanghai".to_owned()),
                    ticket_worker: flag(1),
                    bot_message_task: flag(0),
                    widgets_enabled,
                    native_widgets: native(2),
                    native_delivery: native(1),
                    native_batch_delivery: native(0),
                });
            }
        }
    }
    all
}

#[test]
fn constants_are_the_recorded_texts() {
    let expected = obj! {
        "widgetFormatPolicy": widget_guidance::WIDGET_FORMAT_POLICY,
        "widgetCompatibilityFence": widget_guidance::WIDGET_COMPATIBILITY_FENCE,
        "reportCompatibilityGuidance": widget_guidance::REPORT_COMPATIBILITY_GUIDANCE,
        "widgetGuidance": widget_guidance::WIDGET_GUIDANCE,
        "workbenchCanvasRemovedGuidance": design_guidance::WORKBENCH_CANVAS_REMOVED_GUIDANCE,
        "workbenchPptRouting": design_guidance::WORKBENCH_PPT_ROUTING,
        "workbenchDesignGuidance": design_guidance::WORKBENCH_DESIGN_GUIDANCE,
    };
    assert_eq!(RECORDED["constants"], expected);
    assert_eq!(stringify(&RECORDED["topics"]), stringify(&APP_CAPABILITIES));
}

#[test]
fn agent_instructions_for_every_combination_of_options() {
    for sample in list("samples") {
        check(Some(&app_agent_instructions(&options(&sample["options"]))), &sample["agent"], &stringify(&sample["options"]));
    }
    let (mut seen, mut texts) = (0, Numbered::default());
    for group in list("agent") {
        let numbers: Vec<usize> = matrix(group).iter().map(|options| texts.number(&app_agent_instructions(options))).collect();
        seen += numbers.len();
        assert_eq!(sha256_hex(stringify(&numbers)), group["sha256"], "{} {}", group["engine"], group["context"]);
    }
    assert_eq!(texts.sha256(), RECORDED["agentTexts"]);
    assert_eq!(seen, 10 * 7 * 384);
}

#[test]
fn capability_topics_for_every_combination_of_options() {
    for sample in list("samples") {
        let options = options(&sample["options"]);
        for (topic, expected) in AppCapability::ALL.into_iter().zip(sample.arr_prop("topics").unwrap()) {
            for (index, workbench) in [true, false].into_iter().enumerate() {
                let text = app_capability_instructions(topic, &options, workbench);
                check(Some(&text), &expected[index], &format!("{topic:?} {workbench} {}", stringify(&sample["options"])));
            }
        }
    }
    let mut texts = Numbered::default();
    for group in list("capabilities") {
        let mut number = |topic, options: &_, workbench| texts.number(&app_capability_instructions(topic, options, workbench));
        let numbers: Vec<_> =
            matrix(group).iter().map(|options| AppCapability::ALL.map(|topic| [true, false].map(|workbench| number(topic, options, workbench)))).collect();
        assert_eq!(sha256_hex(stringify(&numbers)), group["sha256"], "{} {}", group["engine"], group["context"]);
    }
    assert_eq!(texts.sha256(), RECORDED["capabilityTexts"]);
}

#[test]
fn turn_instructions_for_many_texts() {
    let texts = list("texts");
    assert!(texts.len() >= 3400);
    for turn in list("turns") {
        let options = options(&turn["options"]);
        for (text, expected) in texts.iter().zip(turn.arr_prop("results").unwrap()) {
            let actual = app_turn_instructions(text.as_str().unwrap(), &options);
            check(actual.as_deref(), expected, &format!("{text:?} {}", stringify(&turn["options"])));
        }
    }
}

#[test]
fn dispatcher_and_worker_instructions() {
    for case in list("dispatchers") {
        let given = &case["options"];
        let options = DispatcherInstructionOptions {
            scheduled: given["scheduled"] == true,
            delegated: given["delegated"] == true,
            conversation_id: given.str_prop("conversationId").map(str::to_owned),
        };
        let message = case.str_prop("message");
        check(Some(&dispatcher_execution_instructions(message, &options)), &case["execution"], &stringify(case));
        check(Some(&dispatcher_instructions(message, &options)), &case["complete"], &stringify(case));
    }
    for case in list("workers") {
        check(Some(&worker_execution_instructions(case.str_prop("message"))), &case["result"], &stringify(case));
    }
    let fixed = &RECORDED["fixed"];
    check(Some(bot_message_question_instructions()), &fixed["question"], "question");
    check(Some(teamwork_handoff_authorization_instructions()), &fixed["handoff"], "handoff");
    check(Some(bot_collaboration_instructions()), &fixed["collaboration"], "collaboration");
}

#[test]
fn canvas_plugin_and_workbench_instructions() {
    for case in list("canvas") {
        let status = case.prop("status").filter(|status| !status.is_null()).map(|status| InfiniteCanvasStatus {
            connected: status["connected"] == true,
            project_id: status.str_prop("projectId"),
            title: status.str_prop("title"),
        });
        let text = infinite_canvas_instructions(status, case.str_prop("conversation"), case.str_prop("message"));
        check(Some(&text), &case["result"], &stringify(case));
    }
    for case in list("plugins") {
        let text = plugin_agent_instructions(case.arr_prop("list").unwrap(), case.str_prop("conversation"), case.str_prop("message"));
        check(Some(&text), &case["result"], &stringify(case));
    }
    for case in list("workbench") {
        let text = workbench_instructions("conv_1", "msg_1", case.prop("context"), None, &options(&case["options"]));
        check(Some(&text), &case["result"], &stringify(case));
    }
    let target = obj! { "target": obj! { "deviceId": "device", "windowId": "window", "tabId": "tab" } };
    let text = workbench_instructions("conv_1", "msg_1", Some(&target), Some("history_limit"), &AppInstructionOptions::default());
    check(Some(&text), &RECORDED["omitted"], "omitted");
}

#[test]
fn core_instructions_follow_the_environment() {
    let home = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("tb-core-instructions-{}", uuid()));
    let home_text = home.to_str().unwrap();
    let write = |path: &Path, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    for file in list("files") {
        write(&home.join(file.as_str().unwrap()), "");
    }
    for (name, text) in RECORDED.obj_prop("hosts").unwrap() {
        let file = home.join("hosts").join(name).join("voice-settings.json");
        write(&file, &text.as_str().unwrap().replace("$H", home_text));
        #[cfg(unix)]
        std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(if name == "public" { 0o644 } else { 0o600 })).unwrap();
    }
    for case in list("speech") {
        let mut env = Env::default();
        for (name, value) in case.obj_prop("env").unwrap() {
            env.set(name, value.as_str().unwrap().replace("$H", home_text));
        }
        let same = |actual: Option<String>, expected: &Value| {
            check(actual.map(|text| text.replace(home_text, "$H")).as_deref(), expected, &stringify(&case["env"]));
        };
        same(core::local_asr_agent_instruction(&env), &case["local"]);
        same(core::cloud_asr_agent_instruction(&env), &case["cloud"]);
        for (text, expected) in list("mediaTexts").iter().zip(case.arr_prop("media").unwrap()) {
            same(core::lark_media_task_instruction(text.as_str().unwrap(), &env), expected);
        }
    }
    std::fs::remove_dir_all(home).unwrap();
    for case in list("merges") {
        let merged = core::merge_turn_instructions(case.arr_prop("list").unwrap().iter().map(Value::as_str));
        assert_eq!(merged.as_deref(), case["result"].as_str(), "{case}");
    }
}

/// A model copies these examples: the real parser has to accept them.
#[test]
fn examples_of_directives_are_real_directives() {
    let names = |text: &str| -> Vec<Value> {
        extract_core_tool_tag_matches(text)
            .iter()
            .map(|found| parse_core_tool_tag_payload(&found.payload).unwrap())
            .map(|call| obj! { "name": call.name, "payload": call.payload })
            .collect()
    };
    let options = AppInstructionOptions { timezone: Some("Asia/Shanghai".into()), ..Default::default() };
    let schedules = app_capability_instructions(AppCapability::Schedules, &options, true);
    let expected = [
        obj! { "name": "cron.add", "payload": obj! { "at": "2026-11-24T11:31:00+08:00", "prompt": "Check status and continue", "deliveryMode": "agent" } },
        obj! { "name": "cron.add", "payload": obj! { "in": "10m", "prompt": "Drink water", "deliveryMode": "notify" } },
    ];
    assert_eq!(names(&schedules), expected);
    assert!(names(&schedules.replace("```tool-call", "```json")).is_empty());
    for engine in [Engine::Claude, Engine::Kimi, Engine::Deepseek, Engine::Antigravity, Engine::Pi] {
        let options = AppInstructionOptions { engine: Some(engine), ..Default::default() };
        let guide = app_turn_instructions("发送带说明的文件", &options).unwrap();
        let found = names(&guide);
        assert_eq!((found.len(), &found[0]["name"]), (1, &"send.batch".into()));
        assert_eq!(found[0]["payload"]["files"][0], obj! { "path": "/workspace/report.pdf", "caption": "Report" });
    }
}

/// A long pasted text must not hold up the program.
#[test]
fn long_texts_are_read_in_a_moment() {
    for part in ["做一个 design 的分析 ", "canvas ", "发给他们，另外 send ", "生成 show me a ", "a", "画 "] {
        let text = part.repeat(20_000 / part.len());
        let started = std::time::Instant::now();
        app_turn_instructions(&text, &AppInstructionOptions::default());
        let took = started.elapsed();
        assert!(took.as_secs() < 10, "{part:?}: {took:?}");
    }
}
