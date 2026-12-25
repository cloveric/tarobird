//! The App tools on the real channel, with a scripted Hub.
use std::cell::RefCell;
use std::rc::Rc;

use tb_core_api::{CoreChannel, SharedMap};
use tb_engine_api::{AppPlatformTools, ToolCall, ToolCallResult};
use tb_gateway::agent_instructions::{AppInstructionOptions, workbench_instructions};
use tb_gateway::app_tools::{AppToolsInput, create_app_platform_tools};
use tb_gateway::channel::GatewayChannel;
use tb_gateway::receipts::Receipts;
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortController, Res, Snapshot, Value, json, obj};
use tb_protocol::infinite_canvas::CANVAS_AGENT_HOST_CAPABILITY;
use tb_protocol::plugin_agent::PLUGIN_AGENT_HOST_CAPABILITY;
use tb_protocol::workbench::{WORKBENCH_CAPABILITY, WORKBENCH_MARKDOWN_CAPABILITY};
use tb_protocol::workbench_design::{WORKBENCH_DESIGN_OPEN_CAPABILITY, WORKBENCH_SLIDES_CAPABILITY};

mod support;
use support::{Bot, Hub, Link, run, until};

type Answer = Rc<dyn Fn(&str, &Value) -> Result<Value, &'static str>>;

struct Fixture {
    hub: Hub,
    bot: Bot,
    channel: GatewayChannel,
    /// Every request of the Bot: `[method, params]`.
    requests: Rc<RefCell<Vec<(String, Value)>>>,
}

/// What one turn did with its tools.
struct Seen {
    tools: AppPlatformTools,
    context: Snapshot,
}

async fn connect(capabilities: &'static [&'static str], answer: impl Fn(&str, &Value) -> Result<Value, &'static str> + 'static) -> Fixture {
    let requests: Rc<RefCell<Vec<(String, Value)>>> = Rc::default();
    let (asked, answer): (_, Answer) = (requests.clone(), Rc::new(answer));
    let hub = Hub::start(move |link: &Link, frame| match frame.str_prop("type") {
        Some("instance.hello") => link.ready(capabilities),
        Some("instance.request") => {
            let method = frame.str_prop("method").unwrap().to_owned();
            let params = frame["params"].clone();
            asked.borrow_mut().push((method.clone(), params.clone()));
            match answer(&method, &params) {
                Ok(result) => link.answer(&frame, result),
                Err(error) => link.send(obj! { "v": 1, "type": "instance.result", "id": frame["id"], "error": error }),
            }
        }
        _ => {}
    })
    .await;
    let bot = Bot::new(&hub.url);
    let channel = GatewayChannel::new(bot.transport.clone()).unwrap();
    bot.ready().await;
    Fixture { hub, bot, channel, requests }
}

impl Fixture {
    fn tools(&self) -> AppPlatformTools {
        tools(&self.channel, &self.bot.directory)
    }

    fn asked(&self, method: &str) -> Vec<Value> {
        self.requests.borrow().iter().filter(|(name, _)| name.starts_with(method)).map(|(_, params)| params.clone()).collect()
    }

    /// Delivers one message of the owner; `work` is the turn.
    async fn turn<T: 'static>(&self, id: &str, more: Value, work: impl AsyncFn(GatewayChannel, String) -> T + 'static) -> T {
        let results: SharedMap<Rc<T>> = SharedMap::new();
        let (done, channel, directory) = (results.clone(), self.channel.clone(), self.bot.directory.clone());
        let work = Rc::new(work);
        *self.channel.hooks().on_message.borrow_mut() = Some(Rc::new(move |message| {
            let (done, channel, directory, work) = (done.clone(), channel.clone(), directory.clone(), work.clone());
            Box::pin(async move {
                let result = work(channel, directory).await;
                done.set(&message.message_id, Rc::new(result));
                Ok(())
            })
        }));
        let message = obj! {
            "id": id, "conversationId": "conv", "authorId": "owner", "authorType": "user",
            "blocks": json!([{ "type": "text", "text": "Use the workbench" }]), "status": "complete", "version": 1, "createdAt": 1
        };
        let conversation = obj! {
            "id": "conv", "type": "direct", "title": "Chat", "ownerId": "owner", "botIds": ["bot"], "archived": false, "createdAt": 1
        };
        let more = more.as_object().cloned().unwrap_or_default();
        let link = self.hub.link(self.hub.connections());
        link.send(obj! { "v": 1, "type": "instance.message", "message": message, "conversation": conversation, ..more });
        until(id, || results.has(id)).await;
        let result = results.get(id).unwrap();
        results.delete(id);
        Rc::try_unwrap(result).ok().unwrap()
    }
}

fn tools(channel: &GatewayChannel, state_dir: &str) -> AppPlatformTools {
    tools_with(channel, state_dir, |_| {})
}

fn tools_with(channel: &GatewayChannel, state_dir: &str, change: impl FnOnce(&mut AppToolsInput)) -> AppPlatformTools {
    let receipts = Rc::new(Receipts::new(state_dir));
    let mut input = AppToolsInput::new(Rc::new(channel.clone()), receipts, state_dir, "conv", AbortController::new().signal());
    change(&mut input);
    create_app_platform_tools(input)
}

async fn call(tools: &AppPlatformTools, name: &str, id: &str, arguments: Value) -> Res<ToolCallResult> {
    (tools.call)(ToolCall {
        name: name.into(),
        arguments,
        call_id: id.into(),
        session_id: "session".into(),
        abort_signal: AbortController::new().signal(),
        on_activity: None,
    })
    .await
}

fn value(result: Res<ToolCallResult>) -> Value {
    let result = result.unwrap();
    let mut value = json::parse(&result.text).unwrap();
    value["isError"] = result.is_error.into();
    value
}

fn names(tools: &AppPlatformTools) -> Vec<&str> {
    tools.definitions.iter().map(|tool| tool.name.as_str()).collect()
}

fn opener() -> Value {
    obj! { "deviceId": "desktop", "windowId": "opener" }
}

fn applied(params: &Value) -> Value {
    let real = obj! { "deviceId": "desktop", "windowId": "controller", "tabId": "design-a" };
    obj! {
        "requestId": params["request"]["requestId"], "target": opener(), "status": "applied", "saved": true, "revision": 1,
        "result": obj! { "target": real, "created": false }
    }
}

fn success(params: &Value) -> Value {
    obj! { "requestId": params["request"]["requestId"], "status": "success", "target": opener() }
}

#[test]
fn only_a_host_that_announces_the_agents_gets_their_tools() {
    run(async {
        let old = connect(&[], |_, _| Ok(Value::Null)).await;
        assert_eq!(names(&old.tools()), ["app_send_file", "app_capability", "app_send_batch", "app_show_widget", "app_workbench"]);
        // Resumed with newer tools: the Host still gets no unknown request.
        let digest = tb_gateway::app_tool_definitions::tool_contract(16, false).unwrap().digest.clone();
        tb_gateway::app_tool_registration::AppToolRegistration::new(&old.bot.directory, "newer").write(&digest).await.unwrap();
        let newer = (old.tools().for_session.unwrap())("newer".into()).await.unwrap().unwrap();
        assert!(names(&newer).contains(&"app_plugin_agent"));
        let refused = value(call(&newer, "app_plugin_agent", "1", obj! { "action": "list_sessions" }).await);
        assert_eq!((&refused["ok"], &refused["error"]), (&false.into(), &"plugin_agent_user_turn_required".into()));
        let refused = old.turn("msg_1", obj! {}, async |channel, directory| {
            let newer = (tools(&channel, &directory).for_session.unwrap())("newer".into()).await.unwrap().unwrap();
            let plugin = value(call(&newer, "app_plugin_agent", "2", obj! { "action": "list_sessions" }).await);
            let canvas = value(call(&newer, "app_canvas_agent", "3", obj! { "tool": "canvas_list_tools" }).await);
            [plugin["error"].clone(), canvas["error"].clone()]
        });
        assert_eq!(refused.await, ["plugin_agent_unsupported", "canvas_agent_unsupported"]);
        assert!(old.asked("plugin.agent").is_empty() && old.asked("canvas.agent").is_empty());

        let canvas = connect(&[CANVAS_AGENT_HOST_CAPABILITY], |_, _| Ok(Value::Null)).await;
        assert!(names(&canvas.tools()).contains(&"app_canvas_agent") && !names(&canvas.tools()).contains(&"app_plugin_agent"));
        let plugins = connect(&[PLUGIN_AGENT_HOST_CAPABILITY], |_, _| Ok(Value::Null)).await;
        assert!(names(&plugins.tools()).contains(&"app_plugin_agent"));
    });
}

#[test]
fn plugin_and_canvas_calls_reach_the_host_bound_to_the_turn() {
    run(async {
        let f = connect(&[CANVAS_AGENT_HOST_CAPABILITY, PLUGIN_AGENT_HOST_CAPABILITY], |method, params| match method {
            "plugin.agent.tools" => Ok(json!([{ "name": "arcade.profile_apply" }])),
            "plugin.agent.call" => Ok(obj! { "hotLoaded": true, "arguments": params["arguments"] }),
            "canvas.agent.call" => Err("canvas_tab_missing"),
            _ => Ok(Value::Null),
        })
        .await;
        let [listed, applied, missing, muted] = f
            .turn("msg_1", obj! {}, async |channel, directory| {
                let own = tools(&channel, &directory);
                let listed = call(&own, "app_plugin_agent", "1", obj! { "action": "list_tools" }).await;
                let arguments = obj! { "profile": obj! { "game_id": "wof" } };
                let apply = obj! { "action": "call_tool", "pluginId": "tarobird.arcade", "tool": "arcade.profile_apply", "arguments": arguments };
                let applied = call(&own, "app_plugin_agent", "2", apply).await;
                let missing = call(&own, "app_canvas_agent", "3", obj! { "tool": "canvas_get_state", "projectId": "p1" }).await;
                let muted = tools_with(&channel, &directory, |input| input.suppress_delivery = true);
                [listed, applied, missing, call(&muted, "app_plugin_agent", "4", obj! { "action": "list_sessions" }).await].map(value)
            })
            .await;
        assert_eq!(listed["result"][0]["name"], "arcade.profile_apply");
        assert_eq!((&applied["result"]["hotLoaded"], &applied["result"]["arguments"]["profile"]["game_id"]), (&true.into(), &"wof".into()));
        assert_eq!((&missing["ok"], &missing["error"]), (&false.into(), &"canvas_tab_missing".into()));
        assert_eq!((&muted["isError"], &muted["error"]), (&true.into(), &"plugin_agent_user_turn_required".into()));
        let asked = f.asked("plugin.agent.call");
        assert_eq!((asked.len(), &asked[0]["conversationId"], &asked[0]["contextMessageId"]), (1, &"conv".into(), &"msg_1".into()));
        assert_eq!(f.asked("canvas.agent.call")[0]["projectId"], "p1");
        assert!(f.asked("plugin.agent.sessions").is_empty());
    });
}

const DESIGN: &[&str] = &[WORKBENCH_CAPABILITY, WORKBENCH_SLIDES_CAPABILITY, WORKBENCH_DESIGN_OPEN_CAPABILITY];

async fn open_design(f: &Fixture, id: &str) -> Value {
    let more = obj! { "workbench": obj! { "target": opener(), "openTarget": opener() } };
    let request = obj! { "requestId": format!("open-{id}"), "operation": "design.open", "payload": obj! { "format": "slides" } };
    f.turn(id, more, async move |channel, directory| value(call(&tools(&channel, &directory), "app_workbench", "open", request.clone()).await)).await
}

#[test]
fn a_workbench_command_is_bound_to_its_turn() {
    run(async {
        let f = connect(DESIGN, |method, params| if method == "workbench.command" { Ok(applied(params)) } else { Ok(Value::Null) }).await;
        let outcome = open_design(&f, "msg_ok").await;
        assert_eq!((&outcome["status"], &outcome["saved"], &outcome["isError"]), (&"applied".into(), &true.into(), &false.into()));
        assert_eq!(outcome["result"]["target"]["tabId"], "design-a");
        let expected = obj! {
            "conversationId": "conv", "contextMessageId": "msg_ok",
            "request": obj! {
                "requestId": "open-msg_ok", "operation": "design.open", "payload": obj! { "format": "slides" }, "contextMessageId": "msg_ok"
            }
        };
        assert_eq!(f.asked("workbench.command"), [expected]);
        // Outside of a turn nothing is sent.
        let request = obj! { "requestId": "r", "operation": "design.open", "payload": obj! { "format": "slides" } };
        let outside = value(call(&f.tools(), "app_workbench", "outside", request).await);
        assert_eq!(outside["error"], "workbench_user_turn_required");
        assert_eq!(f.asked("workbench.command").len(), 1);
    });
}

#[test]
fn a_host_that_is_too_old_gets_no_command() {
    let target = || obj! { "deviceId": "d", "windowId": "w", "tabId": "t" };
    let request = |operation: &str, payload: Value, revision: Option<i64>| {
        let id = operation.replace('.', "_");
        obj! { "requestId": id, "operation": operation, "target": target(), "payload": payload, "expectedRevision" ?: revision }
    };
    let suite: &[&str] = &[WORKBENCH_CAPABILITY, "workbench.design.v1", WORKBENCH_DESIGN_OPEN_CAPABILITY];
    let cases: [(&'static [&'static str], Value, &str); 7] = [
        (&[WORKBENCH_CAPABILITY], request("markdown.read", obj! {}, None), "workbench_markdown_host_update_required"),
        (&[WORKBENCH_CAPABILITY], request("design.read", obj! {}, None), "workbench_slides_host_update_required"),
        (
            &[WORKBENCH_CAPABILITY, WORKBENCH_SLIDES_CAPABILITY],
            obj! { "requestId": "open", "operation": "design.open", "payload": obj! { "format": "slides" } },
            "workbench_design_open_host_update_required",
        ),
        (
            &[WORKBENCH_CAPABILITY, WORKBENCH_DESIGN_OPEN_CAPABILITY],
            obj! { "requestId": "open", "operation": "design.open", "payload": obj! { "format": "slides" } },
            "workbench_slides_host_update_required",
        ),
        (suite, request("design.restore", obj! { "version": 3 }, Some(5)), "workbench_design_suite_host_update_required"),
        (suite, request("design.comments.reply", obj! { "threadId": "c_0123456789", "text": "done" }, None), "workbench_design_suite_host_update_required"),
        (suite, request("design.history.list", obj! { "limit": 20 }, None), "workbench_design_suite_host_update_required"),
    ];
    for (capabilities, request, error) in cases {
        run(async move {
            let f = connect(capabilities, |_, params| Ok(success(params))).await;
            let outcome = f
                .turn("msg_1", obj! {}, async move |channel, directory| {
                    let own = tools(&channel, &directory);
                    let refused = value(call(&own, "app_workbench", "1", request.clone()).await);
                    let read = obj! { "requestId": "board", "operation": "whiteboard.read" };
                    [refused, value(call(&own, "app_workbench", "2", read).await)]
                })
                .await;
            assert_eq!((&outcome[0]["status"], &outcome[0]["error"]), (&"not_executed".into(), &error.into()));
            assert!(outcome[0].str_prop("hint").unwrap().contains("Nothing was dispatched"));
            // Other kinds of tabs still work.
            assert_eq!(outcome[1]["status"], "success", "{}", outcome[1]);
            assert_eq!(f.asked("workbench.command").len(), 1);
        });
    }
}

#[test]
fn rejections_of_the_host_say_whether_anything_happened() {
    let cases = [
        ("workbench_input_pending", "not_executed", "same requestId"),
        ("workbench_open_target_unavailable", "not_executed", "Never open another device or window"),
        ("workbench_open_target_mismatch", "not_executed", "Never open another device or window"),
        ("workbench_open_target_required", "not_executed", "Never open another device or window"),
        ("workbench_busy", "not_executed", "Retry later"),
        ("bot_offline", "unknown", "Reconcile"),
    ];
    for (error, status, hint) in cases {
        run(async move {
            let f = connect(DESIGN, move |method, _| if method == "workbench.command" { Err(error) } else { Ok(Value::Null) }).await;
            let outcome = open_design(&f, "msg_1").await;
            assert_eq!((&outcome["status"], &outcome["error"], &outcome["isError"]), (&status.into(), &error.into(), &true.into()));
            assert!(outcome.str_prop("hint").unwrap().contains(hint), "{outcome}");
            assert_eq!(f.asked("workbench.command").len(), 1);
        });
    }
}

/// A persistent engine reads its output in the context of its first turn.
#[test]
fn a_restored_session_acts_in_the_turn_that_restored_it() {
    run(async {
        let capabilities: &[&str] = &[WORKBENCH_CAPABILITY, WORKBENCH_MARKDOWN_CAPABILITY];
        let f = connect(capabilities, |_, params| Ok(success(params))).await;
        let see = async |channel: GatewayChannel, directory: String| Seen { tools: tools(&channel, &directory), context: Snapshot::current() };
        let first = f.turn("msg_first", obj! {}, see).await;
        (first.tools.register)("persistent".into()).await.unwrap();
        let second = f.turn("msg_second", obj! {}, see).await;
        let request = |id: &str| obj! { "requestId": id, "operation": "whiteboard.read" };
        let restored = first.context.bind((second.tools.for_session.clone().unwrap())("persistent".into())).await.unwrap().unwrap();
        let result = value(first.context.bind(call(&restored, "app_workbench", "1", request("late"))).await);
        assert_eq!(result["status"], "success", "{result}");
        value(call(&first.tools, "app_workbench", "2", request("early")).await);
        let turns: Vec<Value> = f.asked("workbench.command").iter().map(|params| params["contextMessageId"].clone()).collect();
        assert_eq!(turns, ["msg_second", "msg_first"]);
    });
}

#[test]
fn a_turn_without_saved_context_never_uses_the_one_before() {
    run(async {
        let f = connect(&[WORKBENCH_CAPABILITY], |_, _| Ok(Value::Null)).await;
        let prior = obj! { "target": obj! { "deviceId": "d", "windowId": "w", "tabId": "old-board" }, "revision": 3 };
        let see = async |channel: GatewayChannel, directory: String| {
            let context = channel.workbench_context().await.unwrap();
            let omitted = channel.current_turn().and_then(|turn| turn.workbench_context_omitted.clone());
            let omitted = omitted.as_ref().and_then(Value::as_str);
            let guide = workbench_instructions("conv", "msg", context.as_ref(), omitted, &AppInstructionOptions::default());
            (Seen { tools: tools(&channel, &directory), context: Snapshot::current() }, context, guide)
        };
        let (first, context, _) = f.turn("msg_prior", obj! { "workbench": prior.clone() }, see).await;
        assert_eq!(context.as_ref(), Some(&prior));
        let (second, context, guide) = f.turn("msg_omitted", obj! { "workbenchContextOmitted": "history_limit" }, see).await;
        assert_eq!(context, None);
        assert!(guide.contains("workbenchContextOmitted") && guide.contains("Do not reuse a previous turn") && !guide.contains("old-board"));
        (first.tools.register)("persistent".into()).await.unwrap();
        let restored = first.context.bind((second.tools.for_session.clone().unwrap())("persistent".into())).await.unwrap().unwrap();
        let patch = obj! {
            "requestId": "old-target", "operation": "whiteboard.patch", "target": prior["target"], "expectedRevision": 3,
            "payload": obj! { "ops": json!([]) }
        };
        let refused = value(first.context.bind(call(&restored, "app_workbench", "1", patch)).await);
        assert_eq!((&refused["status"], &refused["error"]), (&"not_executed".into(), &"workbench_context_unavailable".into()));
        let help = first.context.bind(call(&restored, "app_capability", "2", obj! { "topic": "widgets" })).await.unwrap();
        assert!(help.text.contains(r#""operationsAllowed":false"#) && !help.text.contains("old-board"));
        assert!(f.asked("workbench").is_empty());
    });
}

#[test]
fn a_widget_names_the_block_and_version_it_was_saved_as() {
    run(async {
        let saved: Rc<RefCell<Option<Value>>> = Rc::default();
        let stored = saved.clone();
        let f = connect(&[], move |method, params| {
            if method == "publish" {
                let mut message = params.clone();
                let blocks = message["blocks"].as_array_mut().unwrap();
                blocks.insert(0, obj! { "type": "text", "text": "Earlier block" });
                message["version"] = 7.into();
                message["authorId"] = "bot".into();
                message["authorType"] = "bot".into();
                message["createdAt"] = 1.into();
                *stored.borrow_mut() = Some(message.clone());
                return Ok(message);
            }
            Ok(Value::Null)
        })
        .await;
        let widget = obj! { "title": "Existing report", "summary": "Values", "html": "<p>Actual saved report</p>" };
        let own = f.tools();
        let first = value(call(&own, "app_show_widget", "published", widget.clone()).await);
        let id = saved.borrow().as_ref().unwrap()["id"].clone();
        assert_eq!((&first["delivered"], &first["messageId"], &first["title"]), (&true.into(), &id, &"Existing report".into()));
        assert_eq!(first["source"], obj! { "messageId": id, "blockIndex": 1, "version": 7 });
        assert_eq!(value(call(&own, "app_show_widget", "published", widget).await), first);
        assert_eq!(f.asked("publish").len(), 1);
    });
}

#[test]
fn a_file_that_cannot_be_uploaded_is_reported_as_not_sent() {
    run(async {
        // This Hub has no attachments: every upload fails before anything is published.
        let f = connect(&[], |_, _| Ok(Value::Null)).await;
        let file = format!("{}/workspace/a.txt", f.bot.directory);
        std::fs::create_dir_all(format!("{}/workspace", f.bot.directory)).unwrap();
        std::fs::write(&file, "text").unwrap();
        let own = f.tools();
        let single = value(call(&own, "app_send_file", "1", obj! { "path": file.as_str(), "kind": "file" }).await);
        assert_eq!((&single["error"], &single["published"], &single["retryable"]), (&"upload_failed".into(), &false.into(), &true.into()));
        let batch = obj! { "artifacts": json!([{ "path": file, "kind": "file" }]) };
        let batch = value(call(&own, "app_send_batch", "2", batch).await);
        assert_eq!((&batch["error"], &batch["index"], &batch["published"]), (&"upload_failed".into(), &0.into(), &false.into()));
        assert!(f.asked("publish").is_empty());
        assert!(!stringify(&batch).contains(&f.bot.directory));
    });
}

#[test]
fn a_goal_that_outlives_its_turn_is_acknowledged_without_an_outcome() {
    run(async {
        let f = connect(&[], |_, _| Ok(Value::Null)).await;
        f.turn("msg_goal", Value::Null, async |channel: GatewayChannel, _| {
            channel.record_turn_outcome(Value::Null);
            channel.record_turn_outcome(obj! { "outcome": "completed" });
            assert!(channel.has_recorded_turn_outcome());
        })
        .await;
        f.turn("msg_turn", Value::Null, async |channel: GatewayChannel, _| channel.record_turn_outcome(obj! { "outcome": "completed" })).await;
        until("both acknowledged", || f.asked("ack").len() == 2).await;
        let outcomes: Vec<Value> = f.asked("ack").iter().map(|params| params["turnOutcome"].clone()).collect();
        assert_eq!(outcomes, [Value::Null, obj! { "outcome": "completed" }]);
    });
}
