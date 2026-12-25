//! `pi-rpc-adapter.test.ts`: approvals and the bridge.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::{AppPlatformTools, ApprovalDecision, ApprovalRequest, ApprovalScopes, ToolCallResult, ToolDefinition};
use tb_engine_pi::pi_bridge_host::{PiAppToolCall, PiAppToolResult, PiApprovalAnswer, PiBridgeEvent};
use tb_js::{AbortController, JsError, Value, json, spawn};

use crate::common::*;

type Outcomes = Rc<RefCell<Vec<PiApprovalAnswer>>>;

#[test]
fn refuses_a_gated_turn_without_the_bridge_and_falls_back_to_in_message_instructions_in_full_access() {
    run(async {
        let gated = Setup { bridge_connects: false, ..Setup::default() }.config(normal()).rig().await;
        let id = gated.session().await;
        contains(gated.fails(&id, &message("hi")).await.message(), "tool approval is unavailable");
        assert!(gated.pi().sent("prompt").is_empty());

        let open = Setup { bridge: false, ..Setup::default() }.rig().await;
        let id = open.session().await;
        let input = message("hi").set(|input| {
            input.instructions = Some("stable rule".into());
            input.turn_instructions = Some("turn rule".into());
        });
        open.send(&id, &input).await.unwrap();
        assert!(!open.pi().has_args(&["-e"]));
        let prompt = open.pi().sent("prompt")[0]["message"].as_str().unwrap().to_owned();
        for part in ["<private_bridge_instructions>", "stable rule", "turn rule"] {
            contains(&prompt, part);
        }
        let tree = open.native().get_tree(&id).await.unwrap();
        assert!(tree.nodes.iter().any(|node| node.preview == "hi"));
        assert_eq!(open.native().get_state(&id).await.unwrap().bridge, "unavailable");
    });
}

#[test]
fn keeps_stable_instructions_out_of_the_transcript_when_the_bridge_carries_them() {
    run(async {
        let seen: Rc<RefCell<Option<String>>> = Rc::default();
        let sink = seen.clone();
        let r = Setup::with_bridge(|bridges| {
            script().on_prompt(move |run| {
                let (bridge, sink) = (bridges.last(), sink.clone());
                spawn(async move {
                    *sink.borrow_mut() = bridge.handler.instructions().await.unwrap();
                    run.reply("ok");
                    run.finish();
                });
            })
        })
        .rig()
        .await;
        let id = r.session().await;
        let input = message("hi").set(|input| {
            input.instructions = Some("stable rule".into());
            input.turn_instructions = Some("turn rule".into());
        });
        r.send(&id, &input).await.unwrap();
        let prompt = r.pi().sent("prompt")[0]["message"].as_str().unwrap().to_owned();
        assert_eq!(seen.borrow().as_deref(), Some("stable rule"));
        lacks(&prompt, "stable rule");
        contains(&prompt, "<private_bridge_turn_instructions>");
        assert_eq!(r.bridge().handler.instructions().await.unwrap(), None);
    });
}

/// A run asks for every call in `calls`, one after another.
struct Approvals {
    r: Rig,
    id: String,
    asked: Asked,
    calls: Rc<RefCell<Vec<(&'static str, &'static str)>>>,
    outcomes: Outcomes,
    decide: Rc<dyn Fn(&ApprovalRequest) -> Result<ApprovalDecision, JsError>>,
}

impl Approvals {
    async fn new(decide: impl Fn(&ApprovalRequest) -> Result<ApprovalDecision, JsError> + 'static) -> Self {
        let (calls, outcomes): (Rc<RefCell<Vec<(&str, &str)>>>, Outcomes) = Default::default();
        let (planned, sink) = (calls.clone(), outcomes.clone());
        let setup = Setup::with_bridge(|bridges| {
            script().on_prompt(move |run| {
                let (bridge, calls, sink) = (bridges.last(), planned.borrow().clone(), sink.clone());
                spawn(async move {
                    for (origin, tool) in calls {
                        let answer = bridge.approve(wants(origin, tool)).await;
                        sink.borrow_mut().push(answer);
                    }
                    run.reply("done");
                    run.finish();
                });
            })
        });
        let r = setup.config(normal()).rig().await;
        let id = r.session().await;
        Self { r, id, asked: Asked::default(), calls, outcomes, decide: Rc::new(decide) }
    }

    async fn run(&self, calls: &[(&'static str, &'static str)], with_approver: bool) -> (Vec<PiApprovalAnswer>, Message) {
        *self.calls.borrow_mut() = calls.to_vec();
        self.outcomes.borrow_mut().clear();
        let mut input = message("go");
        if with_approver {
            let (asked, decide) = (self.asked.clone(), self.decide.clone());
            input = input.asks_later(move |request| {
                let decision = decide(&request);
                asked.0.borrow_mut().push(request);
                Box::pin(async move { decision })
            });
        }
        self.r.send(&self.id, &input).await.unwrap();
        (self.outcomes.take(), input)
    }
}

#[test]
fn asks_per_tool_call_in_normal_mode_and_lets_only_genuine_read_only_built_ins_through_unasked() {
    run(async {
        let t = Approvals::new(|_| Ok(allow())).await;
        // An extension can register its own tool under a read-only name.
        let calls = [("builtin", "read"), ("builtin", "grep"), ("other", "read"), ("", "read"), ("builtin", "bash"), ("other", "mcp__server__tool")];
        let (outcomes, input) = t.run(&calls, true).await;
        assert!(outcomes.iter().all(|outcome| outcome.allow));
        assert_eq!(t.asked.tools(), ["read", "read", "bash", "mcp__server__tool"]);
        let third = t.asked.0.borrow()[2].clone();
        assert_eq!(third.engine.as_str(), "pi");
        assert_eq!(
            (third.session_id.as_deref(), third.approval_scopes),
            (Some(t.id.as_str()), Some(ApprovalScopes { once: Some("once"), session: Some("session") }))
        );
        assert_eq!(third.tool_input, json!({ "command": "ls" }));
        assert_eq!(*t.r.bridge().gates.borrow(), [true]);
        assert_eq!(input.of("permission_request").len(), 4);
    });
}

#[test]
fn denies_when_refused_when_nobody_can_be_asked_and_when_the_approver_throws() {
    run(async {
        let refused = Approvals::new(|_| Ok(ApprovalDecision::Deny)).await;
        assert_eq!(refused.run(&[("builtin", "bash")], true).await.0, [PiApprovalAnswer::deny("Denied by the owner")]);
        assert_eq!(refused.run(&[("builtin", "bash")], false).await.0, [PiApprovalAnswer::deny("No one is available to approve this tool call")]);
        let throwing = Approvals::new(|_| Err(JsError::new("card failed"))).await;
        assert!(!throwing.run(&[("builtin", "edit")], true).await.0[0].allow);
    });
}

#[test]
fn remembers_a_session_grant_for_that_tool_from_that_source_only() {
    run(async {
        let t = Approvals::new(|_| Ok(allow_session())).await;
        t.run(&[("builtin", "bash")], true).await;
        t.run(&[("builtin", "bash"), ("other", "bash"), ("builtin", "write")], true).await;
        assert_eq!(t.asked.tools(), ["bash", "bash", "write"]);
    });
}

#[test]
fn does_not_gate_anything_in_full_access() {
    run(async {
        let r = Setup::default().rig().await;
        let id = r.session().await;
        r.say(&id, "hi").await;
        // The extension starts gated, so full access has to be said out loud once.
        assert_eq!(*r.bridge().gates.borrow(), [false]);
        r.say(&id, "again").await;
        assert_eq!(*r.bridge().gates.borrow(), [false]);
        assert_eq!(r.bridge().approve(wants("builtin", "bash")).await, PiApprovalAnswer::allow());
    });
}

fn app_tools(calls: &Rc<RefCell<Vec<Value>>>) -> AppPlatformTools {
    let calls = calls.clone();
    let schema = json!({ "type": "object" }).as_object().unwrap().clone();
    AppPlatformTools {
        background_artifact_signal: None,
        codex_background_artifacts: None,
        definitions: Rc::new(vec![ToolDefinition { name: "app_send_file".into(), description: "Send a file".into(), input_schema: schema }]),
        instructions: "app tool rules".into(),
        turn_instructions: Some("app turn rules".into()),
        execution_instructions: None,
        is_registered: Rc::new(|_| Box::pin(async { Ok(true) })),
        for_session: None,
        register: Rc::new(|_| Box::pin(async { Ok(()) })),
        call: Rc::new(move |call| {
            calls.borrow_mut().push(json!({ "name": call.name, "callId": call.call_id, "sessionId": call.session_id, "arguments": call.arguments }));
            Box::pin(async { Ok(ToolCallResult { text: "delivered".into(), is_error: false }) })
        }),
    }
}

fn app_call(name: &str, arguments: Value) -> PiAppToolCall {
    PiAppToolCall { name: name.into(), call_id: "c1".into(), arguments }
}

async fn call(bridge: &FakeBridge, name: &str, arguments: Value) -> PiAppToolResult {
    bridge.handler.call_tool(app_call(name, arguments), AbortController::new().signal()).await.unwrap()
}

#[test]
fn routes_app_tools_to_the_active_turn_only_and_switches_to_their_instructions() {
    run(async {
        let (calls, seen): (Rc<RefCell<Vec<Value>>>, Rc<RefCell<Vec<PiAppToolResult>>>) = Default::default();
        let instructions: Rc<RefCell<Option<String>>> = Rc::default();
        let (sink, told) = (seen.clone(), instructions.clone());
        let r = Setup::with_bridge(|bridges| {
            script().on_prompt(move |run| {
                let (bridge, sink, told) = (bridges.last(), sink.clone(), told.clone());
                spawn(async move {
                    *told.borrow_mut() = bridge.handler.instructions().await.unwrap();
                    let during = call(&bridge, "app_send_file", json!({ "path": "x" })).await;
                    let unknown = call(&bridge, "app_other", json!({})).await;
                    sink.borrow_mut().extend([during, unknown]);
                    run.reply("ok");
                    run.finish();
                });
            })
        })
        .rig()
        .await;
        let id = r.session().await;
        let input = message("send").set(|input| {
            input.app_platform_tools = Some(app_tools(&calls));
            input.instructions = Some("generic rules".into());
        });
        r.send(&id, &input).await.unwrap();
        assert_eq!(*r.bridge().installed.borrow(), [json!([{ "name": "app_send_file", "description": "Send a file", "inputSchema": { "type": "object" } }])]);
        assert_eq!(instructions.borrow().as_deref(), Some("app tool rules"));
        contains(r.pi().sent("prompt")[0]["message"].as_str().unwrap(), "app turn rules");
        assert_eq!(seen.borrow()[0], PiAppToolResult { text: "delivered".into(), is_error: false });
        assert_eq!(calls.borrow()[0], json!({ "name": "app_send_file", "callId": "c1", "sessionId": id, "arguments": { "path": "x" } }));
        assert!(seen.borrow()[1].is_error);
        assert!(call(&r.bridge(), "app_send_file", json!({})).await.is_error);
    });
}

#[test]
fn says_so_and_keeps_compatible_delivery_when_app_tools_cannot_be_installed() {
    run(async {
        let r = Setup::default().rig().await;
        let id = r.session().await;
        r.say(&id, "warm up").await;
        r.bridge().skip_install.set(true);
        let input = message("send").set(|input| {
            input.app_platform_tools = Some(app_tools(&Rc::default()));
            input.instructions = Some("generic rules".into());
        });
        r.send(&id, &input).await.unwrap();
        contains(&input.text(), "compatible delivery");
        assert_eq!(r.bridge().handler.instructions().await.unwrap(), None);
    });
}

fn starts_with_trust_question(text: &str) {
    assert!(text.starts_with("Load this project's own Pi files?\n\n") && text.ends_with("run code on your computer."), "{text}");
}

/// The label of the option that begins with `start`.
pub fn option(request: &ApprovalRequest, start: &str) -> ApprovalDecision {
    let question = question(request);
    let labels = question["options"].as_array().unwrap().iter().map(|option| option["label"].as_str().unwrap());
    let label = labels.clone().find(|label| label.starts_with(start)).unwrap().to_owned();
    answer_label(request, &label)
}

fn untrusted() -> PiBridgeEvent {
    PiBridgeEvent::SessionStart { reason: "startup".into(), trusted: Some(false) }
}

#[test]
fn asks_once_about_project_local_pi_files_remembers_the_answer_and_restarts_only_for_yes() {
    run(async {
        let r = Setup::default().config(normal()).rig().await;
        r.root.dir("ws/.pi/extensions");
        let id = r.session().await;
        let (warm, asked) = message("warm").asks(|request| option(request, "Do not"));
        assert_eq!(r.send(&id, &warm).await.unwrap().text, "ok");
        assert_eq!(asked.count(), 0);
        // The first turn could not know yet: the bridge reports trust after startup.
        r.bridge().handler.on_event(untrusted());
        let (ask, asked) = message("ask").asks(|request| option(request, "Trust"));
        r.send(&id, &ask).await.unwrap();
        // Asked once, and the card text itself carries the warning about what loading means.
        assert_eq!(asked.count(), 1);
        starts_with_trust_question(asked.question()["question"].as_str().unwrap());
        assert_eq!(r.spawner.count(), 2);
        assert_eq!(r.bridge().handler.trust(r.workspace.clone()).await.unwrap(), "yes");
        r.bridge().handler.on_event(untrusted());
        let (again, asked) = message("again").asks(|request| option(request, "Trust"));
        r.send(&id, &again).await.unwrap();
        assert_eq!((asked.count(), r.spawner.count()), (0, 2));
    });
}

#[test]
fn keeps_the_trust_report_pi_sends_while_starting_and_approves_nothing_before_the_session_exists() {
    run(async {
        let r = Setup { startup_events: vec![untrusted()], ..Setup::default() }.config(normal()).rig().await;
        r.root.dir("ws/.pi/prompts");
        let id = r.session().await;
        let (first, asked) = message("first").asks(|request| option(request, "Do not"));
        r.send(&id, &first).await.unwrap();
        // Pi reports session_start before it reads its first command; losing it would skip the question forever.
        assert_eq!(asked.count(), 1);
        starts_with_trust_question(asked.question()["question"].as_str().unwrap());
        assert_eq!(r.startup_approvals.borrow().len(), 1);
        assert!(!r.startup_approvals.borrow()[0].allow);
        contains(r.startup_approvals.borrow()[0].reason.as_deref().unwrap(), "still starting");
        assert_eq!(r.spawner.count(), 1);
    });
}

#[test]
fn stops_the_process_that_replaced_the_first_one_after_a_trust_restart() {
    run(async {
        let r = Setup { startup_events: vec![untrusted()], ..Setup::pi(script().on_prompt(|_| {})) }.config(normal()).rig().await;
        r.root.dir("ws/.pi/extensions");
        let id = r.session().await;
        let stop = AbortController::new();
        let (go, _) = message("go").stopped_by(&stop).asks(|request| option(request, "Trust"));
        let turn = r.send(&id, &go);
        wait_for(|| r.spawner.count() == 2 && r.spawner.at(1).running()).await;
        stop.abort();
        assert_eq!(turn.await.unwrap_err().name(), "AbortError");
        assert_eq!(stops(&r.spawner.at(1)), ["clear_queue", "abort", "clear_queue"]);
        assert!(!r.spawner.at(1).running());
        assert!(r.spawner.at(0).sent("abort").is_empty());
    });
}
