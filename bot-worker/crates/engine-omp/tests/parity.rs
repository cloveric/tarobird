//! `tests/omp-rpc-adapter.test.ts`: the two long cases ("aligns with
//! Codex/Claude" and "Bugs #5 … #18"), without the Bridge above the adapter.
mod common;

use common::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tb_engine_api::*;
use tb_engine_omp::omp_form::parse_omp_form_request;
use tb_engine_omp::omp_rpc_adapter::{OmpAsideOptions, OmpRpcAdapterOptions};
use tb_js::json::ValueExt;
use tb_js::{AbortController, Value, json};

const PNG: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

fn tools(names: &[&str]) -> AppPlatformTools {
    let definitions = names
        .iter()
        .map(|name| ToolDefinition {
            name: (*name).into(),
            description: "Deliver a file".into(),
            input_schema: json!({ "type": "object", "properties": { "path": { "type": "string" } } }).as_object().unwrap().clone(),
        })
        .collect();
    AppPlatformTools {
        background_artifact_signal: None,
        codex_background_artifacts: None,
        definitions: Rc::new(definitions),
        instructions: "Use send_file to deliver outputs.".into(),
        turn_instructions: None,
        execution_instructions: None,
        is_registered: Rc::new(|_| Box::pin(async { Ok(false) })),
        for_session: None,
        register: Rc::new(|_| Box::pin(async { Ok(()) })),
        call: Rc::new(|call| {
            Box::pin(
                async move { Ok(ToolCallResult { text: format!("delivered:{}:{}", call.name, tb_js::json::stringify(&call.arguments)), is_error: false }) },
            )
        }),
    }
}

/// An OMP with a session tree, a goal, host tools and questions.
#[derive(Default)]
struct Native {
    session_file: RefCell<String>,
    fork_file: String,
    entries: RefCell<Vec<Value>>,
    leaf: RefCell<Option<String>>,
    goal: RefCell<Value>,
    prompt: RefCell<Option<(Value, String)>>,
    /// Leaves out the event that names the user's entry.
    silent_user: Cell<bool>,
}

impl Native {
    fn add(&self, id: &str, message: &Value) {
        let parent = self.leaf.replace(Some(id.into()));
        self.entries.borrow_mut().push(json!({ "id": id, "parentId": parent, "type": "message", "message": message }));
    }

    fn answer(&self, cmd: &Value, omp: &FakeOmp) -> bool {
        let data = match kind(cmd) {
            "get_available_commands" => json!({ "commands": [{ "name": "compact", "source": "builtin", "description": "Compact context" }] }),
            "get_state" => {
                let mut state = default_state();
                state["model"]["input"] = json!(["text", "image"]);
                with(
                    state,
                    json!({
                        "sessionFile": *self.session_file.borrow(),
                        "contextUsage": { "tokens": 1200, "contextWindow": 200000, "percent": 0.6 },
                        "goal": *self.goal.borrow(),
                    }),
                )
            }
            "open_session" => json!({ "cancelled": false, "resumed": false, "sessionId": "omp-main", "sessionFile": *self.session_file.borrow() }),
            "switch_session" => {
                *self.session_file.borrow_mut() = text(cmd, "sessionPath").into();
                json!({ "cancelled": false })
            }
            "set_host_tools" => json!({ "toolNames": cmd.arr_prop("tools").unwrap().iter().map(|tool| &tool["name"]).collect::<Vec<_>>() }),
            "btw" => {
                json!({ "record": { "id": "side-1", "question": cmd["question"], "answer": "Main context.", "status": "complete", "leafId": null, "createdAt": 1, "updatedAt": 2 } })
            }
            "steer" => {
                let user = json!({ "role": "user", "content": cmd["message"], "timestamp": 2000 });
                self.add("u_steer", &user);
                self.add("a_steer", &json!({ "role": "assistant", "content": "Aligned reply." }));
                omp.send(json!({ "type": "message_start", "messageId": "stream_steer", "message": user }));
                omp.reply_empty(cmd);
                return true;
            }
            "get_entries" => json!({ "entries": *self.entries.borrow(), "leafId": *self.leaf.borrow() }),
            "fork" => {
                self.session_file.borrow_mut().clone_from(&self.fork_file);
                json!({ "cancelled": false })
            }
            "navigate_tree" => {
                let entries = self.entries.borrow();
                let index = entries.iter().position(|entry| entry["id"] == cmd["entryId"]).unwrap_or(0);
                *self.leaf.borrow_mut() = (index > 0).then(|| text(&entries[index - 1], "id").into());
                json!({ "cancelled": false })
            }
            "goal" => {
                let mut goal = self.goal.borrow_mut();
                match text(cmd, "op") {
                    "create" => {
                        let budget = cmd.get("token_budget").cloned().unwrap_or(Value::Null);
                        *goal = json!({ "objective": cmd["objective"], "status": "active", "tokenBudget": budget, "tokensUsed": 0, "timeUsedSeconds": 0 });
                    }
                    "pause" if goal.is_object() => goal["status"] = "paused".into(),
                    "drop" => *goal = Value::Null,
                    _ => {}
                }
                json!({ "goal": *goal })
            }
            "prompt" => {
                let id = format!("u_{}", self.entries.borrow().len() + 1);
                let answer = format!("a_{}", self.entries.borrow().len() + 2);
                let user = json!({ "role": "user", "content": cmd["message"], "timestamp": 1000 });
                self.add(&id, &user);
                omp.reply_empty(cmd);
                omp.send(json!({ "type": "agent_start" }));
                if !self.silent_user.get() {
                    omp.send(json!({ "type": "message_start", "messageId": "stream_main", "message": user }));
                }
                omp.send(json!({ "type": "auto_retry_start", "attempt": 1, "delayMs": 250, "errorMessage": "HTTP 429 rate limit" }));
                omp.send(json!({ "type": "auto_retry_end", "success": true, "attempt": 1 }));
                omp.send(json!({ "type": "host_tool_call", "id": "ht_1", "toolCallId": "tc_1", "toolName": "send_file", "arguments": { "path": "out.txt" } }));
                omp.send(json!({ "type": "extension_ui_request", "id": "ui_ask_1", "method": "ask", "questions": [{ "id": "db", "question": "Pick DB", "options": [{ "label": "Postgres" }, { "label": "SQLite" }] }] }));
                *self.prompt.borrow_mut() = Some((cmd.clone(), answer));
                return true;
            }
            _ => return false,
        };
        omp.reply(cmd, data);
        true
    }

    fn finish(&self, omp: &FakeOmp) {
        let (cmd, answer) = self.prompt.take().unwrap();
        self.add(&answer, &json!({ "role": "assistant", "content": [{ "type": "text", "text": "Aligned reply." }] }));
        omp.send(json!({ "type": "message_end", "messageId": "m-p", "message": {
            "role": "assistant", "content": [{ "type": "text", "text": "Aligned reply." }], "stopReason": "stop",
            "usage": { "input": 500, "output": 120, "cacheRead": 80, "cacheWrite": 10, "cost": { "total": 0.0125 } },
        } }));
        omp.finish(&cmd, true);
        omp.send(json!({ "type": "session_settled" }));
    }
}

#[test]
fn aligns_with_the_other_engines() {
    run(async {
        let dir = TempDir::new();
        let png = dir.write("sample.png", PNG);
        let main_file = dir.path("sess-main.jsonl");
        let native = Rc::new(Native { session_file: RefCell::new(main_file.clone()), fork_file: dir.path("sess-fork.jsonl"), ..Default::default() });
        let own = native.clone();
        let (adapter, spawned) = scripted(options(&dir), move |cmd, omp| own.answer(cmd, omp));
        let side_input = || OpenSideInput { source_session_id: "main".into(), ..Default::default() };
        let missing = adapter.open_side_session(OpenSideInput { source_session_id: "missing-native-session".into(), ..Default::default() }).await;
        fails_with(missing.map(drop), "no_main_session");

        let events = Events::default();
        let input = || UserMessageInput {
            files: vec![png.clone()],
            app_platform_tools: Some(tools(&["send_file"])),
            on_approval_request: Some(approvals(|request| {
                assert_eq!((request.engine, &*request.tool_name), (Engine::Omp, "AskUserQuestion"));
                allow(Some(json!({ "answers": { "Pick DB": "Postgres" } })))
            })),
            on_engine_event: Some(events.sink()),
            ..message("Check image and call host tool")
        };
        let turn = send(&adapter, "main", input());
        until("the prompt", || native.prompt.borrow().is_some()).await;
        let omp = spawned.last();
        assert_eq!(adapter.supports_session_steering("main"), Some(true));
        assert!(!adapter.steer_active_turn("other", steer("Wrong turn")).await.unwrap());
        let ask = async || {
            let side = adapter.open_side_session(side_input()).await.unwrap();
            let message = SideMessage {
                text: "What is the topic?".into(),
                attachments: Vec::new(),
                app_platform_tools: None,
                turn_instructions: None,
                on_engine_event: event_sink(|_| {}),
                abort_signal: AbortController::new().signal(),
            };
            let text = side.send(message).await.unwrap().text;
            side.dispose().await.unwrap();
            text
        };
        assert_eq!(ask().await, "Main context.");
        assert!(adapter.steer_active_turn("main", steer("Keep it concise")).await.unwrap());
        assert!(omp.received().iter().any(|cmd| cmd["type"] == "steer" && cmd["message"] == "Keep it concise"));
        until("the answers", || ["host_tool_result", "extension_ui_response"].iter().all(|kind| omp.received_types().contains(&(*kind).into()))).await;
        native.finish(&omp);

        let result = turn.await.unwrap();
        assert_eq!(result.text, "Aligned reply.");
        assert_eq!(
            result.usage,
            Some(AdapterUsage { input_tokens: 500, output_tokens: 120, cached_tokens: Some(90), cost_usd: Some(0.0125), ..AdapterUsage::default() })
        );
        let received = omp.received();
        let find = |wanted: &str| received.iter().find(|cmd| kind(cmd) == wanted).unwrap_or_else(|| panic!("no {wanted}")).clone();
        assert_eq!(find("prompt").arr_prop("images").unwrap().len(), 1);
        assert_eq!(find("set_host_tools")["tools"][0]["name"], "send_file");
        assert_eq!(find("host_tool_result")["result"]["content"][0]["text"], "delivered:send_file:{\"path\":\"out.txt\"}");
        assert_eq!(find("extension_ui_response")["answers"], json!([{ "id": "db", "selectedOptions": ["Postgres"] }]));
        assert!(events.of("engine_retry").iter().any(|event| event["status"] == "waiting" && event["reason"] == "rate-limit"));
        let anchors = events.of("history_anchor");
        assert_eq!(anchors.len(), 1);
        let anchor: HistoryAnchor = serde_json::from_value(anchors[0]["anchor"].clone()).unwrap();
        assert_eq!((&*anchor.input_id, anchor.fork, anchor.rewind), ("u_1", true, true));
        assert_eq!(anchor.data.as_ref().unwrap()["forkLeafId"], "a_2");
        assert_eq!(adapter.advertised_commands().unwrap(), [("compact".to_owned(), "Compact context".to_owned())]);
        assert_eq!(ask().await, "Main context.");

        // A passive look uses what is known, without another command.
        let before = omp.received().len();
        let usage = ContextUsage { pressure_tokens: Some(1200), context_window: Some(200_000), ..Default::default() };
        assert_eq!(adapter.get_context_usage("main", None, true).await.unwrap(), Some(usage));
        assert_eq!(omp.received().len(), before);

        // State of the history, a fork that leaves the source alone, a rewind.
        let history = adapter.get_history_state("main", HistoryStateInput::default()).await.unwrap();
        assert_eq!((history.fork, history.rewind), (Some((true, true)), Some(true)));
        let change = || HistoryChange { anchor: Some(anchor.clone()), expected_head: Some(history.head.clone()), ..Default::default() };
        assert!(matches!(adapter.fork_history("main", change()).await.unwrap(), HistoryResult::Applied { .. }));
        assert_eq!(omp.received().iter().find(|cmd| kind(cmd) == "fork").unwrap()["entryId"], "a_2");
        assert_eq!(*native.session_file.borrow(), main_file);
        let rewound = adapter.rewind_history("main", change()).await.unwrap();
        assert!(matches!(rewound, HistoryResult::Applied { .. }), "{rewound:?}");

        native.silent_user.set(true);
        let known = events.of("history_anchor").len();
        let turn = send(&adapter, "main", UserMessageInput { on_engine_event: Some(events.sink()), ..message("An unattributed input") });
        until("the second prompt", || native.prompt.borrow().is_some()).await;
        native.finish(&omp);
        turn.await.unwrap();
        assert_eq!(events.of("history_anchor").len(), known);

        // The native goal from beginning to end.
        let set = adapter
            .set_thread_goal("main", SetGoal { objective: "Ship omp parity".into(), token_budget: Some(Some(50_000)), ..Default::default() })
            .await
            .unwrap();
        let goal = set.goal.unwrap();
        assert_eq!((&*goal.objective, goal.status, goal.token_budget), ("Ship omp parity", GoalStatus::Active, Some(50_000)));
        let paused = adapter.update_thread_goal("main", UpdateGoal { status: Some(GoalStatus::Paused), ..Default::default() }).await.unwrap();
        assert_eq!(paused.goal.unwrap().status, GoalStatus::Paused);
        assert!(adapter.clear_thread_goal("main", ClearGoal::default()).await.unwrap().0);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn hardening_of_commands_settings_forms_and_queues() {
    run(async {
        let dir = TempDir::new();
        let config_path = dir.config(json!({ "engine": "omp", "model": "anthropic/claude-sonnet-4-6", "approvalMode": "bypass" }));
        let png = dir.write("img.png", PNG);

        // Bug #8: the HTML form of OMP's built-in `ask` tool.
        let fields = parse_omp_form_request(&json!({
            "type": "extension_ui_request", "id": "form-1", "method": "form", "title": "Deploy config",
            "html": "<form><label>Target</label><input type=\"radio\" name=\"env\" value=\"staging\">Staging<input type=\"radio\" name=\"env\" value=\"prod\">Prod<label>Notes</label><textarea name=\"notes\"></textarea></form>",
        }));
        assert_eq!((fields.len(), &*fields[0].name), (2, "env"));
        assert_eq!(fields[0].options.iter().map(|option| &*option.value).collect::<Vec<_>>(), ["staging", "prod"]);

        let (queued, goal) = (
            Rc::new(Cell::new(0)),
            Rc::new(RefCell::new(json!({
                "state": { "enabled": true, "mode": "active", "goal": { "objective": "Finish", "status": "budget-limited", "tokenBudget": 5000, "tokensUsed": 5000, "timeUsedSeconds": 10 } },
            }))),
        );
        let thinking = RefCell::new("medium".to_owned());
        let (waiting, goal_state) = (queued.clone(), goal.clone());
        let (adapter, spawned) = scripted(OmpRpcAdapterOptions { config_path: Some(config_path), ..options(&dir) }, move |cmd, omp| {
            let later = |ms: u64, work: Box<dyn FnOnce(&FakeOmp)>| {
                let omp = omp.clone();
                tb_js::spawn(async move {
                    sleep(ms).await;
                    work(&omp);
                });
            };
            let data = match kind(cmd) {
                "get_available_commands" => json!({ "commands": [{ "name": "review", "source": "skill", "description": "Code review" }] }),
                "get_state" => with(default_state(), json!({ "thinkingLevel": *thinking.borrow(), "queuedMessageCount": waiting.get() })),
                "get_entries" => {
                    json!({ "entries": [{ "id": "u1", "parentId": null, "type": "message", "message": { "role": "user", "content": "hi" } }], "leafId": "u1" })
                }
                "set_model" => with(default_state()["model"].clone(), json!({ "provider": cmd["provider"], "id": cmd["modelId"] })),
                "set_thinking_level" => {
                    *thinking.borrow_mut() = text(cmd, "level").into();
                    omp.reply_empty(cmd);
                    return true;
                }
                "compact" => {
                    omp.send(json!({ "type": "manual_compaction_start" }));
                    omp.send(json!({ "type": "manual_compaction_end", "aborted": false }));
                    json!({ "summary": "Compacted summary" })
                }
                "steer" => {
                    omp.reply_empty(cmd);
                    omp.send(json!({ "type": "message_start", "message": { "role": "user", "content": cmd["message"] } }));
                    return true;
                }
                "goal" => goal_state.borrow().clone(),
                "btw" => {
                    // A delta before the answer to the question itself.
                    let record = |status: &str| json!({ "id": "btw-early", "question": cmd["question"], "answer": "", "status": status, "leafId": null, "createdAt": 1, "updatedAt": 1 });
                    let delta = |text: &str| json!({ "type": "btw_delta", "recordId": "btw-early", "delta": text });
                    omp.send(delta("Early "));
                    omp.reply(cmd, json!({ "record": record("running") }));
                    omp.send(delta("chunk!"));
                    omp.send(json!({ "type": "btw_record", "record": record("complete") }));
                    return true;
                }
                "prompt" => {
                    let prompt = text(cmd, "message");
                    omp.reply_empty(cmd);
                    omp.send(json!({ "type": "agent_start" }));
                    if prompt.contains("CMD_OUT_ONLY") {
                        omp.send(json!({ "type": "command_output", "text": "Native command output" }));
                        omp.finish(cmd, true);
                        return true;
                    }
                    let asks = prompt.contains("ASK_COMMA");
                    if asks {
                        omp.send(json!({ "type": "extension_ui_request", "id": "ui_comma", "method": "ask", "questions": [{ "id": "q1", "question": "Choose", "options": [{ "label": "Alpha, Beta" }, { "label": "Gamma" }] }] }));
                        omp.send(json!({ "type": "extension_ui_request", "id": "ui_cancel_me", "method": "input", "title": "Will cancel" }));
                        later(
                            10,
                            Box::new(|omp| {
                                omp.send(json!({ "type": "extension_ui_request", "id": "cancel_1", "method": "cancel", "targetId": "ui_cancel_me" }))
                            }),
                        );
                    }
                    let cmd = cmd.clone();
                    later(
                        if asks { 35 } else { 25 },
                        Box::new(move |omp| {
                            omp.answer("OK");
                            omp.finish(&cmd, true);
                            omp.send(json!({ "type": "session_settled" }));
                        }),
                    );
                    return true;
                }
                _ => return false,
            };
            omp.reply(cmd, data);
            true
        });
        let session = "conv-hard";
        let turn = async |input: UserMessageInput| adapter.send_user_message(session, input).await.unwrap().text;
        let last = |wanted: &str| spawned.last().received().into_iter().rfind(|cmd| kind(cmd) == wanted).unwrap();
        let calls = |wanted: &str| spawned.last().received().into_iter().filter(|cmd| kind(cmd) == wanted).collect::<Vec<_>>();

        // Bug #5: nothing to steer.
        let stale = error(adapter.steer_active_turn(session, SteerInput { throw_on_error: true, ..steer("steer") }).await);
        assert!(stale.is(errors::STEERING_REJECTED), "{stale:?}");

        // Bugs #10 and #16: /compact is a native command with one id for start and end.
        let events = Events::default();
        assert_eq!(turn(UserMessageInput { on_engine_event: Some(events.sink()), ..typed("/compact focus on APIs") }).await, "Compacted summary");
        assert_eq!(calls("compact").len(), 1);
        assert_eq!(events.statuses("context_compaction"), ["started", "completed"]);
        assert_eq!(events.of("context_compaction")[0]["id"], events.of("context_compaction")[1]["id"]);

        // Bug #10: a known command goes out bare, a path in prose does not become one.
        turn(UserMessageInput { authored_text: Some("/review pr".into()), ..message("[private]\n/review pr") }).await;
        assert_eq!(last("prompt")["message"], "/review pr");
        turn(typed("/etc/hosts is missing")).await;
        assert!(text(&last("prompt"), "message").starts_with("\n/etc/hosts"));

        // Bug #18: a model without images gets the path instead.
        turn(UserMessageInput { files: vec![png], ..message("describe image") }).await;
        assert!(last("prompt").get("images").is_none() && text(&last("prompt"), "message").contains("img.png"));

        // Bug #16: command output stands in for a missing answer.
        assert_eq!(turn(message("CMD_OUT_ONLY")).await, "Native command output");

        // Bug #12: an effort of one message, and the way back.
        let effort = EngineOverride { effort: Some(Effort::High), ..Default::default() };
        turn(UserMessageInput { engine_override: Some(effort), ..message("override effort") }).await;
        assert_eq!(last("set_thinking_level")["level"], "high");
        turn(message("clear override")).await;
        assert_eq!(last("set_thinking_level")["level"], "medium");

        // Bug #13: host tools of an earlier message are taken back.
        turn(UserMessageInput { app_platform_tools: Some(tools(&["t1"])), ..message("with tool") }).await;
        turn(message("without tool")).await;
        assert_eq!(calls("set_host_tools").iter().map(|cmd| cmd.arr_prop("tools").unwrap().len()).collect::<Vec<_>>(), [1, 0]);

        // Bugs #5 and #13: one turn at a time, and a steer that is taken.
        let running = send(&adapter, session, message("work"));
        until("the turn", || text(&last("prompt"), "message").contains("work")).await;
        sleep(5).await;
        fails_with(adapter.send_user_message(session, message("concurrent")).await, "in-flight turn");
        let outcomes: Rc<RefCell<Vec<Value>>> = Rc::default();
        let list = outcomes.clone();
        let input =
            SteerInput { on_outcome: Some(Rc::new(move |outcome, _| list.borrow_mut().push(serde_json::to_value(outcome).unwrap()))), ..steer("add detail") };
        assert!(adapter.steer_active_turn(session, input).await.unwrap());
        running.await.unwrap();
        assert_eq!(*outcomes.borrow(), [json!({ "status": "applied", "via": "fold" })]);

        // Bug #8: a label with a comma is chosen by position, and OMP's cancel ends a question.
        let cancelled = Rc::new(Cell::new(false));
        let seen = cancelled.clone();
        let on_approval_request: ApprovalHandler = Rc::new(move |request| {
            let seen = seen.clone();
            Box::pin(async move {
                if tb_js::json::stringify(&request.tool_input).contains("Will cancel") {
                    request.abort_signal.unwrap().cancelled().await;
                    seen.set(true);
                    return Ok(ApprovalDecision::Deny);
                }
                Ok(allow(Some(json!({ "answers": { "Choose": "Alpha, Beta" }, "selections": [{ "options": [0] }] }))))
            })
        });
        turn(UserMessageInput { on_approval_request: Some(on_approval_request), ..message("ASK_COMMA") }).await;
        assert!(cancelled.get());
        assert_eq!(
            calls("extension_ui_response").iter().find(|cmd| cmd["id"] == "ui_comma").unwrap()["answers"],
            json!([{ "id": "q1", "selectedOptions": ["Alpha, Beta"] }])
        );

        // Bug #13: a delta before the answer of `btw` is kept.
        let deltas = Rc::new(RefCell::new(String::new()));
        let all = deltas.clone();
        let options = OmpAsideOptions { on_delta: Some(Rc::new(move |delta| all.borrow_mut().push_str(delta))), ..Default::default() };
        let aside = adapter.ask_aside(session, "quick q", options).await.unwrap();
        assert_eq!((&**deltas.borrow(), &aside["answer"]), ("Early chunk!", &json!("Early chunk!")));

        // Bug #7: the wrapper around a goal, a dropped one, and one that cannot go on.
        assert_eq!(adapter.get_thread_goal(session, None).await.unwrap().goal.unwrap().status, GoalStatus::BudgetLimited);
        let plain =
            |objective: &str, status: &str| json!({ "objective": objective, "status": status, "tokenBudget": null, "tokensUsed": 0, "timeUsedSeconds": 0 });
        *goal.borrow_mut() = json!({ "state": { "enabled": true, "mode": "dropped", "goal": plain("X", "dropped") } });
        assert_eq!(adapter.get_thread_goal(session, None).await.unwrap().goal, None);
        *goal.borrow_mut() =
            json!({ "state": { "enabled": false, "mode": "disabled", "reason": "rpc not in continuationModes", "goal": plain("Run", "active") } });
        let watch = WatchGoal {
            source_message_id: None,
            is_current_session: None,
            mode: None,
            objective: "Run".into(),
            token_budget: None,
            workspace_override: None,
            on_engine_event: None,
            on_approval_request: None,
            abort_signal: None,
        };
        assert!(error(adapter.watch_thread_goal(session, watch).await).has_code("goal_continuation_disabled"));

        // Bug #15: messages in OMP's own queue keep the history busy.
        queued.set(2);
        assert_eq!(adapter.get_history_state(session, HistoryStateInput::default()).await.unwrap().blocked, Some(HistoryBlocked::Busy));
        let refused = adapter.fork_history(session, HistoryChange::default()).await.unwrap();
        assert!(matches!(refused, HistoryResult::Rejected { reason: HistoryRejection::Busy, .. }), "{refused:?}");
        queued.set(0);
        adapter.destroy().await.unwrap();
    });
}
