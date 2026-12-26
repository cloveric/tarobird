//! Turns: configuration, events, commands, questions, steering, history.
use tb_engine_api::errors::{EXTRA_WORKSPACES_UNSUPPORTED, START_FAILED, STEERING_REJECTED, TURN_CANCELLED, failed_turn_usage};
use tb_js::AbortController;

use super::*;
use crate::testing::{allow, approver, expect, run, sleep, until};

#[test]
fn sends_exactly_this_turns_folders_on_new_resume_and_load() {
    run(async {
        for (reopen, switches) in [("session/resume", &[][..]), ("session/load", &[("MOCK_NO_RESUME", "1")])] {
            let bot = Bot::new("folders");
            let log = bot.dir.path("folders.log");
            let child_env = bot.env(&[&[("MOCK_FOLDER_LOG", log.as_str())], switches].concat());
            let adapter = bot.with(OpenCodeAcpAdapterOptions { child_env, ..bot.options() });
            let with = |text: &str, folder: &str| UserMessageInput { extra_workspaces: vec![folder.to_owned()], ..message(text) };
            let first = adapter.send_user_message("tarobot-1-folders", with("one", "/tmp/api")).await.unwrap().session_id.unwrap();
            ask(&adapter, &first, with("two", "/tmp/api")).await;
            say(&adapter, &first, "three").await;
            ask(&adapter, &first, with("four", "/tmp/docs")).await;
            let seen: Vec<Value> = bot.dir.read("folders.log").lines().map(|line| tb_js::json::parse(line).unwrap()).collect();
            let dir = bot.dir.text();
            assert_eq!(seen, [json!(["session/new", dir, ["/tmp/api"]]), json!([reopen, dir, null]), json!([reopen, dir, ["/tmp/docs"]])]);
            adapter.destroy().await.unwrap();
        }
        // Not started when this OpenCode version cannot take extra folders.
        let bot = Bot::new("old");
        let adapter = bot.adapter();
        let input = UserMessageInput { extra_workspaces: vec!["/tmp/api".to_owned()], ..message("x") };
        let error = refusal(&adapter, "tarobot-1-old", input).await;
        assert!(error.is(EXTRA_WORKSPACES_UNSUPPORTED));
        assert_eq!(error.get_str("reason").as_deref(), Some("cli_version"));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn cancels_a_reserved_turn_while_config_is_in_flight() {
    run(async {
        let bot = Bot::new("config-abort");
        let adapter = bot.adapter();
        let id = seed(&adapter, message("seed")).await;
        let (stop, committed) = (AbortController::new(), Rc::new(Cell::new(false)));
        let commit = committed.clone();
        let pending = begin(
            &adapter,
            &id,
            UserMessageInput {
                assert_before_input_commit: Some(Rc::new(move || {
                    commit.set(true);
                    Ok(())
                })),
                abort_signal: Some(stop.signal()),
                engine_override: over("slow/model", None),
                ..message("cancel me")
            },
        );
        until("the slow model change", || std::fs::exists(bot.dir.path("config-start")).unwrap()).await;
        stop.abort();
        let answer = tokio::time::timeout(Duration::from_millis(400), pending).await.expect("cancelled at once");
        assert!(answer.unwrap_err().is(TURN_CANCELLED));
        let next = say(&adapter, &id, "next").await;
        assert!(next.contains("echo:next") && !next.contains("slow/model"), "{next}");
        assert!(!committed.get());
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn sets_and_resets_persistent_only_on_an_advertising_model() {
    run(async {
        let bot = Bot::new("variants");
        let adapter = bot.adapter();
        let with = |text: &str, model: &str, effort| UserMessageInput { engine_override: over(model, effort), ..message(text) };
        let first = adapter.send_user_message("tarobot-1-variants", with("one", "test/long", Some(Effort::Persistent))).await.unwrap();
        assert!(first.text.contains("effort=persistent"));
        let id = first.session_id.unwrap();
        assert!(ask(&adapter, &id, with("two", "test/long", Some(Effort::Max))).await.contains("effort=max"));
        for (text, model) in [("stale", "test/empty"), ("three", "openai/gpt-5.4")] {
            let error = refusal(&adapter, &id, with(text, model, Some(Effort::Persistent))).await;
            assert!(error.message().contains("has no \"persistent\""), "{}", error.message());
        }
        let inherited =
            UserMessageInput { committed_config: Some((Some("test/long".to_owned()), Some("persistent".to_owned()))), ..with("four", "openai/gpt-5.4", None) };
        assert!(ask(&adapter, &id, inherited).await.contains("effort=default"));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn streams_thinking_tools_diffs_plan_usage_attachments_and_commands() {
    run(async {
        let bot = Bot::new("events");
        let image = bot.dir.write("tiny.png", [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
        let note = bot.dir.write("note.txt", "hello attachment");
        let search = json!({ "name": "cctb_search", "command": "node", "args": ["search.js"], "env": [] });
        let adapter = bot.with(OpenCodeAcpAdapterOptions { mcp_servers: Some(vec![search]), ..bot.options() });
        assert_eq!(adapter.has_received_advertised_commands(), Some(false));
        assert!(!adapter.supports_turn_scoped_env());
        let events = Events::default();
        let progress = Rc::new(RefCell::new(Vec::new()));
        let seen = progress.clone();
        let input = UserMessageInput {
            files: vec![image, note],
            engine_override: over("openai/gpt-5.4", Some(Effort::Off)),
            on_progress: Some(Rc::new(move |text| seen.borrow_mut().push(text.to_owned()))),
            ..events.message("[TOOL_AND_DIFF]")
        };
        let answer = adapter.send_user_message("tarobot-1-events", input).await.unwrap();
        assert_eq!(answer.session_id.as_deref(), Some("ses_1"));
        assert_eq!(answer.text, "Done mode=build model=openai/gpt-5.4 effort=none img=1 res=1 mcp=cctb_search");
        assert_eq!(*progress.borrow(), std::slice::from_ref(&answer.text));
        let usage = AdapterUsage { input_tokens: 800, output_tokens: 200, cached_tokens: Some(100), cost_usd: Some(0.0125), ..AdapterUsage::default() };
        assert_eq!(answer.usage, Some(usage));

        let kinds: Vec<_> = events.all().iter().map(|event| event.str_prop("type").unwrap().to_owned()).collect();
        assert_eq!(kinds, ["session", "thinking", "plan_update", "tool_use", "tool_result", "assistant_text", "result"]);
        expect(events.of("thinking"), json!([{ "text": "Planning edit...", "delta": true }]));
        expect(events.of("plan_update"), json!([{ "todos": [{ "content": "Edit file", "status": "in_progress" }] }]));
        expect(events.of("tool_use"), json!([{ "toolName": "edit", "toolInput": { "filePath": "demo.txt" }, "toolUseId": "tc_1" }]));
        let result = &events.of("tool_result")[0];
        expect(result, json!({ "toolName": "edit", "output": "Edited demo.txt", "exitCode": 0, "isError": false }));
        let diff = result.pointer("/changes/0/diff").and_then(Value::as_str).unwrap();
        assert!(diff.contains("-old line") && diff.contains("+new line"), "{diff}");

        assert_eq!(adapter.has_received_advertised_commands(), Some(true));
        let commands = adapter.advertised_commands().unwrap();
        assert_eq!(commands.iter().take(3).map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["review", "init", "goal"]);
        let context = adapter.get_context_usage("ses_1", None, true).await.unwrap();
        assert_eq!(json!(context), json!({ "pressureTokens": 12000, "contextWindow": 200_000 }));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn switches_modes_and_reports_compaction_and_unknown_models() {
    run(async {
        let bot = Bot::new("modes");
        let adapter = bot.adapter();
        let first = adapter.send_user_message("tarobot-1-modes", message("/plan check architecture")).await.unwrap();
        assert!(first.text.contains("mode=plan"));
        let id = first.session_id.unwrap();
        assert!(say(&adapter, &id, "/build apply fix").await.contains("mode=build"));
        let events = Events::default();
        assert!(ask(&adapter, &id, events.message("/compact")).await.contains("Compacted."));
        expect(events.of("context_compaction"), json!([{ "status": "started" }, { "status": "completed" }]));
        let error = refusal(&adapter, &id, UserMessageInput { engine_override: over("bad/unknown", None), ..message("hello") }).await;
        assert_eq!(error.message(), "Invalid model selection: bad/unknown is not available in OpenCode. (Invalid model: bad/unknown not found)");
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn shows_permissions_and_forms_as_questions() {
    run(async {
        let bot = Bot::new("ask");
        let config = bot.dir.write("config.json", r#"{"engine":"opencode","approvalMode":"normal"}"#);
        let adapter = bot.with(OpenCodeAcpAdapterOptions { config_path: Some(config), ..bot.options() });
        let events = Events::default();
        let (handler, requests) = approver(|_| allow(true, None));
        let input = UserMessageInput { on_approval_request: Some(handler), ..events.message("[PERMISSION]") };
        let first = adapter.send_user_message("tarobot-1-ask", input).await.unwrap();
        assert!(first.text.contains("perm=always") && first.text.contains(r#""read":"allow""#), "{}", first.text);
        {
            let requests = requests.borrow();
            assert_eq!((requests[0].engine, requests[0].tool_name.as_str()), (Engine::Opencode, "bash"));
            assert_eq!(requests[0].tool_input, json!({ "command": "echo hi" }));
            assert_eq!(requests[0].approval_scopes, Some(ApprovalScopes { once: Some("once"), session: Some("always") }));
        }
        expect(events.of("permission_request"), json!([{ "toolName": "bash", "toolUseId": "tc_perm" }]));
        let id = first.session_id.unwrap();

        for (reply, content) in [("Blue", r#""q0":"Blue""#), ("Teal", r#""q0_custom":"Teal""#)] {
            let (handler, requests) = approver(move |_| allow(false, Some(json!({ "answers": { "Which color?": reply } }))));
            let answer = ask(&adapter, &id, UserMessageInput { on_approval_request: Some(handler), ..message("[QUESTION]") }).await;
            assert!(answer.contains(r#""action":"accept""#) && answer.contains(content), "{answer}");
            let requests = requests.borrow();
            assert_eq!(requests[0].tool_name, "AskUserQuestion");
            assert_eq!(
                requests[0].tool_input,
                json!({ "questions": [{
                "question": "Which color?", "header": "Color", "multi_select": false, "required": true, "allowFreeText": true,
                "options": [{ "label": "Red" }, { "label": "Blue" }],
            }] })
            );
        }
        let (handler, _) = approver(|_| ApprovalDecision::Deny);
        let events = Events::default();
        let input = UserMessageInput { on_approval_request: Some(handler), locale: Some(Locale::Zh), ..events.message("[PERMISSION] [ENDS]") };
        let declined = ask(&adapter, &id, input).await;
        assert_eq!(declined, "已拒绝执行该操作，OpenCode 已停止本轮。");
        expect(events.all().last(), json!({ "type": "result", "text": declined }));
        // Nobody to ask: refused, and the form declined.
        assert!(say(&adapter, &id, "[PERMISSION]").await.contains("perm=reject"));
        assert_eq!(say(&adapter, &id, "[QUESTION]").await, r#"elicit={"action":"decline"}"#);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn lists_the_files_that_write_made_without_a_diff() {
    run(async {
        let bot = Bot::new("writes");
        let adapter = bot.adapter();
        let events = Events::default();
        seed(&adapter, events.message("[WRITES]")).await;
        // What the overwritten file contained is not known, so it has no lines.
        let changes: Vec<_> = events.of("tool_result").iter().map(|event| event["changes"].clone()).collect();
        let expected = [json!([{ "path": "/w/new.txt", "diff": "@@ -0,0 +1,1 @@\n+a" }]), json!([{ "path": "/w/old.txt", "diff": "" }])];
        assert_eq!(changes, expected);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn says_why_opencode_did_not_start() {
    run(async {
        let bot = Bot::new("start-failure");
        for (switch, limit, reason, detail) in [
            (("MOCK_START_FAILURE", "exit"), 20_000, "failed", "Error: EACCES: permission denied, mkdir '/srv/data/opencode'"),
            (("MOCK_START_FAILURE", "refuse"), 20_000, "failed", "unable to open database file"),
            (("MOCK_HANG_INITIALIZE", "1"), 1_000, "silent", "1"),
        ] {
            let adapter = bot.with(OpenCodeAcpAdapterOptions { child_env: bot.env(&[switch]), initialize_timeout_ms: Some(limit), ..bot.options() });
            let error = refusal(&adapter, "ses_known", message("hi")).await;
            adapter.destroy().await.unwrap();
            let told = |key: &str| error.get_str(key).unwrap();
            assert!(error.is(START_FAILED), "{error}");
            assert_eq!((told("engineName").as_str(), told("reason").as_str(), told("detail").as_str()), ("OpenCode", reason, detail));
        }
    });
}

#[test]
fn steers_cancels_and_keeps_the_usage_of_a_failed_turn() {
    run(async {
        let bot = Bot::new("steer");
        let adapter = bot.adapter();
        let id = seed(&adapter, message("warmup")).await;
        let steer = |text: &str| {
            let outcomes = Rc::new(RefCell::new(Vec::new()));
            let seen = outcomes.clone();
            let on_outcome: Rc<dyn Fn(SteeringApplication, Option<bool>)> = Rc::new(move |outcome, _| seen.borrow_mut().push(json!(outcome)));
            (SteerInput { media: Vec::new(), text: text.to_owned(), throw_on_error: true, on_outcome: Some(on_outcome), native_input: None }, outcomes)
        };
        let error = adapter.steer_active_turn(&id, steer("too late").0).await.unwrap_err();
        assert!(error.is(STEERING_REJECTED));
        assert_eq!(adapter.supports_session_steering(&id), Some(true));
        assert_eq!(adapter.supports_session_steering("other"), Some(false));

        // Active-turn steering injects cleanly.
        let running = begin(&adapter, &id, message("[STEER_WAIT]"));
        sleep(300).await;
        let (input, outcomes) = steer("focus on tests");
        assert!(adapter.steer_active_turn(&id, input).await.unwrap());
        assert_eq!(*outcomes.borrow(), [json!({ "status": "applied", "via": "fold" })]);
        assert_eq!(running.await.unwrap().text, "steered=focus on tests");

        // Cancellation via abortSignal.
        let cancel = AbortController::new();
        let running = begin(&adapter, &id, UserMessageInput { abort_signal: Some(cancel.signal()), ..message("[STEER_WAIT]") });
        sleep(80).await;
        cancel.abort();
        assert!(running.await.unwrap_err().is(TURN_CANCELLED));

        // Failed turn preserves usage.
        let error = refusal(&adapter, &id, message("[FAIL_WITH_USAGE]")).await;
        assert_eq!(error.message(), "Upstream provider failure");
        assert_eq!(failed_turn_usage(&error).unwrap().cost_usd, Some(0.005));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn lists_forks_and_restarts_sessions() {
    run(async {
        let bot = Bot::new("history");
        let adapter = bot.adapter();
        let id = seed(&adapter, message("seed")).await;
        let dir = bot.dir.text();
        let listed = adapter.list_external_sessions(Some(&dir), Some(10)).await.unwrap();
        assert_eq!(
            json!(listed),
            json!([
                { "sessionId": id, "cwd": dir, "title": format!("Session {id}"), "updatedAt": "2026-12-10T10:00:00Z" },
            ])
        );
        assert_eq!(adapter.validate_external_session(&id, Some(&dir)).await.unwrap().unwrap().session_id, id);
        let error = adapter.validate_external_session("other", None).await.unwrap_err();
        assert_eq!(error.message(), "OpenCode session \"other\" was not found");

        let state = adapter.get_history_state(&id, HistoryStateInput::default()).await.unwrap();
        assert_eq!((state.fork, state.rewind, state.blocked), (Some((true, false)), Some(false), None));
        let expected_head = Some(state.head.clone());
        let forked = adapter.fork_history(&id, HistoryChange { expected_head, ..Default::default() }).await.unwrap();
        let HistoryResult::Applied { session_id, head, boundary, .. } = forked else { panic!("{forked:?}") };
        assert!(session_id.starts_with("ses_fork_"));
        assert_eq!((head, boundary), (state.head, HistoryBoundary::Whole));
        let change = HistoryChange { expected_head: Some(Some("another".to_owned())), ..Default::default() };
        assert_eq!(adapter.fork_history(&id, change).await.unwrap(), HistoryResult::rejected(HistoryRejection::SourceChanged));
        let gone = adapter.get_history_state("ses_gone", HistoryStateInput::default()).await.unwrap();
        assert_eq!(gone.blocked, Some(HistoryBlocked::SourceMissing));

        assert_eq!(adapter.restart_session(&id, RestartOptions::default()).await.unwrap(), RestartOutcome::Closed);
        assert!(adapter.session_restart_pending(&id).is_none());
        assert_eq!(adapter.restart_session(&id, RestartOptions::default()).await.unwrap(), RestartOutcome::NotRunning);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn handles_commands_goals_default_models_and_wakes() {
    run(async {
        let bot = Bot::new("commands");
        let adapter = bot.with(OpenCodeAcpAdapterOptions { wake_quiet_ms: Some(60), ..bot.options() });
        // 1. Native /compact works on turn 1 even with instructions + turnInstructions (unwrapped in block 0).
        let events = Events::default();
        let id = seed(
            &adapter,
            UserMessageInput {
                instructions: Some("System instructions".to_owned()),
                turn_instructions: Some("Per-turn instructions".to_owned()),
                ..events.message("/compact")
            },
        )
        .await;
        expect(events.of("context_compaction"), json!([{ "status": "started" }, { "status": "completed" }]));

        // 2. /plan <args> switches to plan mode and strips leading `/plan ` before sending to OpenCode.
        let plan = say(&adapter, &id, "/plan inspect architecture").await;
        assert!(plan.contains("mode=plan") && plan.contains("echo:inspect architecture"), "{plan}");
        let in_locale = |text: &str, locale| UserMessageInput { locale: Some(locale), ..message(text) };
        assert!(ask(&adapter, &id, in_locale("/build", Locale::Ja)).await.contains("Build"));

        // 3. Pending tool_call ({ cwd }) waits until in_progress so real command reaches tool_use.
        let events = Events::default();
        ask(&adapter, &id, events.message("[PENDING_THEN_COMMAND]")).await;
        expect(events.of("tool_use"), json!([{ "toolInput": { "command": "echo hi" } }]));

        // 4. Native /goal lifecycle: set, status, history blocked while active, pause, resume, clear.
        assert!(ask(&adapter, &id, in_locale("/goal Ship it", Locale::Zh)).await.contains("Ship it"));
        let status = ask(&adapter, &id, in_locale("/goal", Locale::Zh)).await;
        assert!(status.contains("Ship it") && status.contains("active"), "{status}");
        let state = adapter.get_history_state(&id, HistoryStateInput::default()).await.unwrap();
        assert_eq!(state.blocked, Some(HistoryBlocked::GoalActive));
        let forked = adapter.fork_history(&id, HistoryChange::default()).await.unwrap();
        assert_eq!(forked, HistoryResult::rejected(HistoryRejection::GoalActive));
        assert!(ask(&adapter, &id, in_locale("/goal pause", Locale::En)).await.contains("Paused"));
        assert!(ask(&adapter, &id, in_locale("/goal resume", Locale::En)).await.contains("Resumed"));
        assert!(ask(&adapter, &id, in_locale("/goal clear", Locale::Zh)).await.contains("已清除"));

        // 5. Clearing model override restores the session's default model on a live worker.
        let committed = |text: &str, model: &str| UserMessageInput { committed_config: Some((Some(model.to_owned()), None)), ..message(text) };
        let custom = ask(&adapter, &id, committed("check1", "anthropic/claude-sonnet-4")).await;
        assert!(custom.contains("model=anthropic/claude-sonnet-4"), "{custom}");
        assert!(ask(&adapter, &id, committed("check2", "")).await.contains("model=openai/gpt-5.4"));

        // 6. Post-turn background subagent wakeups are delivered as task_notification & child updates emit scoped events.
        let events = Events::default();
        ask(&adapter, &id, events.message("[SUBAGENT_BG_WAKE]")).await;
        let child = events
            .of("scoped")
            .into_iter()
            .find(|event| event.pointer("/event/text").and_then(Value::as_str).is_some_and(|text| text.contains("child-progress")));
        let child = child.unwrap();
        expect(&child, json!({ "scope": { "kind": "subagent", "label": "Check status", "parentCallId": "tc_sub" }, "detached": true }));
        until("the wake", || !events.of("task_notification").is_empty()).await;
        let wake = &events.of("task_notification")[0];
        expect(wake, json!({ "status": "completed", "origin": "bound", "text": "Subagent finished with RESULT_42." }));
        // Completing the sole waiting background subagent via autonomous wake seals its scope as done.
        let done = json!({ "type": "scope_status", "status": "done" });
        let own = events.of("scoped").into_iter().filter(|event| event.pointer("/scope/id") == child.pointer("/scope/id"));
        assert_eq!(own.filter(|event| event.get("event") == Some(&done)).count(), 1);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn keeps_private_instructions_out_of_commands_and_answers_every_goal_command() {
    run(async {
        let bot = Bot::new("goal");
        let notes = bot.dir.write("notes.txt", "FILE_TEXT");
        let secret = |text: &str, locale| UserMessageInput {
            locale: Some(locale),
            instructions: Some("SECRET_RULES".to_owned()),
            turn_instructions: Some("SECRET_TURN".to_owned()),
            files: vec![notes.clone()],
            ..message(text)
        };
        let goal = async |adapter: &OpenCodeAcpAdapter, id: &str, text: &str, locale| {
            let events = Events::default();
            let answer = ask(adapter, id, UserMessageInput { on_engine_event: Some(events.sink()), ..secret(text, locale) }).await;
            assert!(!answer.contains("SECRET"), "{answer}");
            let kinds: Vec<String> = events.all().iter().map(|event| event.str_prop("type").unwrap().to_owned()).collect();
            assert_eq!(kinds, ["assistant_text", "result"]);
            answer
        };
        let adapter = bot.adapter();
        let id = seed(&adapter, message("hello")).await;
        assert_eq!(goal(&adapter, &id, "/goal clear", Locale::Zh).await, "当前没有设置 OpenCode 目标，无需清除。");
        assert_eq!(goal(&adapter, &id, "/goal pause", Locale::En).await, "No OpenCode goal is active, so there is nothing to pause.");
        assert_eq!(goal(&adapter, &id, "/goal resume", Locale::Ja).await, "一時停止中の OpenCode 目標がないため、再開できません。");
        let long = "x".repeat(4001);
        let refused = goal(&adapter, &id, &format!("/goal {long}"), Locale::En).await;
        assert_eq!(refused, "An OpenCode goal can have at most 4000 characters and this one has 4001, so it was not set. Shorten it and try again.");
        assert!(goal(&adapter, &id, "/goal", Locale::En).await.contains("No active OpenCode goal"));
        assert_eq!(goal(&adapter, &id, "/goal Ship it", Locale::Zh).await, "已启动 OpenCode 目标：Ship it");
        assert_eq!(goal(&adapter, &id, "/goal Ship that", Locale::En).await, "Started OpenCode goal: Ship that");
        assert_eq!(goal(&adapter, &id, "/goal pause", Locale::En).await, "Paused OpenCode goal: Ship that");

        // A new process does not know the goal; OpenCode tells it for a bare /goal.
        adapter.destroy().await.unwrap();
        let adapter = bot.adapter();
        assert_eq!(goal(&adapter, &id, "/goal status", Locale::En).await, "Goal: Ship that\nStatus: paused (Paused by the user)");
        assert_eq!(goal(&adapter, &id, "/goal resume", Locale::En).await, "Resumed OpenCode goal: Ship that");
        assert_eq!(goal(&adapter, &id, "/goal clear", Locale::En).await, "Cleared the OpenCode goal.");
        assert!(goal(&adapter, &id, "/goal", Locale::En).await.contains("No active OpenCode goal"));
        let told: Vec<Value> = bot.dir.read("goals.log").lines().map(|line| tb_js::json::parse(line).unwrap()).collect();
        assert_eq!(told, ["clear", "pause", "resume", &long, "Ship it", "Ship that", "pause", "", "resume", "clear"]);

        // Other commands take none of it either; the model still gets it.
        let shown = ask(&adapter, &id, secret("/nosuch [SHOW_PROMPT]", Locale::En)).await;
        let blocks = tb_js::json::parse(&shown).unwrap();
        let context = |block: &Value| {
            assert_eq!(block.prop("annotations"), Some(&json!({ "audience": ["assistant"] })));
            block.str_prop("text").unwrap().to_owned()
        };
        assert_eq!(blocks[0], json!({ "type": "text", "text": "/nosuch [SHOW_PROMPT]" }));
        let rules = context(&blocks[1]);
        assert!(rules.starts_with("<system_instructions>\nSECRET_RULES\n</system_instructions>\n\n") && rules.contains("SECRET_TURN"), "{rules}");
        assert!(rules.ends_with(&format!("\n\nAttached files:\n- {notes}")), "{rules}");
        assert_eq!(context(&blocks[2]), format!("[{}]\nFILE_TEXT", tb_engine_kit::paths::path_to_file_url(&notes)));
        assert_eq!(blocks.as_array().unwrap().len(), 3);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn shows_a_commands_answer_in_its_own_turn_and_stops_the_command() {
    run(async {
        let bot = Bot::new("command");
        let child_env = bot.env(&[("MOCK_CHILD_UPDATES", "1")]);
        let adapter = bot.with(OpenCodeAcpAdapterOptions { child_env, wake_quiet_ms: Some(40), ..bot.options() });
        let events = Events::default();
        let session = adapter.create_session(1).await.unwrap();
        let greet = UserMessageInput { instructions: Some("rules".to_owned()), ..events.message("/greet") };
        let greeted = adapter.send_user_message(&session, greet).await.unwrap();
        assert_eq!(greeted.text, "Hello there");
        let id = greeted.session_id.unwrap();
        // The command works in a child session, which wakes the parent when it has ended.
        assert_eq!(ask(&adapter, &id, events.message("/delegate")).await, "the child said KIWI");
        let child = &tasks(&adapter, &id).await[0];
        assert_eq!((child.label.as_str(), child.status), ("a command", TaskStatus::Done));

        let stop = AbortController::new();
        let running = begin(&adapter, &id, UserMessageInput { abort_signal: Some(stop.signal()), ..events.message("/forever") });
        sleep(300).await;
        let stopped_at = tokio::time::Instant::now();
        stop.abort();
        assert!(running.await.unwrap_err().is(TURN_CANCELLED));
        assert!(stopped_at.elapsed() < Duration::from_secs(1));
        until("the closed session", || {
            let sessions = tb_js::json::parse(&bot.dir.read("mock-sessions.json")).unwrap_or_default();
            sessions.arr_prop("closedSessions").is_some_and(|closed| closed.iter().any(|closed| closed == &*id))
        })
        .await;
        // Its child ends in the card of the command, not in one of its own.
        let scoped = events.of("scoped");
        let last = scoped.last().unwrap();
        assert_eq!(last.get("event"), Some(&json!({ "type": "scope_status", "status": "stopped" })));
        assert_eq!(last.get("detached"), None);
        assert!(say(&adapter, &id, "after").await.contains("echo:after"));
        assert!(events.of("task_notification").is_empty());
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn delivers_the_last_cost_on_exit_while_a_progress_observer_is_blocked() {
    run(async {
        let bot = Bot::new("exit-cost");
        let adapter = bot.with(OpenCodeAcpAdapterOptions { usage_state_path: Some(bot.dir.path("baseline.json")), ..bot.options() });
        let id = adapter.create_session(1).await.unwrap();
        let release = tb_js::Deferred::new();
        let gate = release.promise();
        let sink: EventSink = Rc::new(move |event| {
            if matches!(event, EngineStreamEvent::AssistantText(_)) { gate.clone() } else { Promise::resolved(()) }
        });
        let input = UserMessageInput { on_engine_event: Some(sink), ..message("[COST 0.5][EXIT]") };
        let error = refusal(&adapter, &id, input).await;
        release.resolve(());
        assert_eq!(tb_engine_api::errors::failed_turn_usage(&error).unwrap().cost_usd, Some(0.5));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn counts_what_a_session_has_cost_once_whichever_process_reports_it() {
    run(async {
        let bot = Bot::new("cost");
        let costs = async |state: &str, id: Option<&str>, texts: &[&str]| {
            let adapter = bot.with(OpenCodeAcpAdapterOptions { usage_state_path: Some(bot.dir.path(state)), ..bot.options() });
            let mut id = match id {
                Some(id) => id.to_owned(),
                None => adapter.create_session(1).await.unwrap(),
            };
            let mut found = Vec::new();
            for text in texts {
                let slow = text.contains("[SLOW]");
                let sink: EventSink = Rc::new(move |event| {
                    let wait = if slow && matches!(event, EngineStreamEvent::Result(_)) { 150 } else { 0 };
                    Promise::start(async move {
                        sleep(wait).await;
                        Ok(())
                    })
                });
                let answer = adapter.send_user_message(&id, UserMessageInput { on_engine_event: Some(sink), ..message(text) }).await.unwrap();
                id = answer.session_id.unwrap();
                let usage = answer.usage.unwrap();
                assert_eq!((usage.input_tokens, usage.output_tokens), (10, 1));
                found.push(usage.cost_usd);
                if text.contains("[AFTER") {
                    sleep(150).await;
                }
            }
            adapter.destroy().await.unwrap();
            (id, found)
        };
        let (_, found) = costs("currency.json", None, &["[COST 3][EUR]", "[COST 1]"]).await;
        assert_eq!(found, [None, Some(1.0)]);
        let state = "opencode-session-usage.json";
        // Work after a turn is counted with the next one.
        let sum = |found: Vec<Option<f64>>| found.into_iter().flatten().sum::<f64>();
        let (id, found) = costs(state, None, &["[COST 0.25]", "[COST 0.375][AFTER 0.5]", "[COST 0.75]"]).await;
        assert_eq!(sum(found), 0.75);
        // Also what arrives while the answer is delivered.
        let (_, found) = costs("slow.json", None, &["[COST 0.25][AFTER 0.5][SLOW]", "[COST 0.75]"]).await;
        assert_eq!(sum(found), 0.75);
        let (_, found) = costs(state, Some(&id), &["[COST 1]", "[COST 1]", "[COST 1.5]"]).await;
        assert_eq!(found, [Some(0.25), None, Some(0.5)]);
        // Nobody knows how much of a session without a record has been counted already.
        let (_, found) = costs("other.json", Some(&id), &["[COST 1.75]", "[COST 2]"]).await;
        assert_eq!(found, [None, Some(0.25)]);
    });
}

#[test]
fn starts_opencode_again_when_the_project_denies_something_new() {
    run(async {
        let bot = Bot::new("deny");
        let started = Rc::new(RefCell::new(Vec::new()));
        let (log, spawn) = (started.clone(), spawn_engine_fn());
        let spawn_fn: SpawnFn = Rc::new(move |command, args, options| {
            let content = tb_js::json::parse(options.env.as_ref().unwrap().get("OPENCODE_CONFIG_CONTENT").unwrap()).unwrap();
            log.borrow_mut().push(content.get("permissions").cloned());
            spawn(command, args, options)
        });
        let adapter = bot.with(OpenCodeAcpAdapterOptions { spawn_fn: Some(spawn_fn), ..bot.options() });
        let id = seed(&adapter, message("one")).await;
        say(&adapter, &id, "two").await;
        bot.dir.write("opencode.json", r#"{"permission":{"bash":"deny"}}"#);
        assert!(say(&adapter, &id, "three").await.contains("echo:three"));
        say(&adapter, &id, "four").await;
        let denied = json!([{ "action": "shell", "resource": "*", "effect": "deny" }]);
        assert_eq!(*started.borrow(), [None, Some(denied)]);
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn prefers_resume_and_ignores_replayed_history_and_child_state() {
    run(async {
        let bot = Bot::new("replay");
        let options = || OpenCodeAcpAdapterOptions { wake_quiet_ms: Some(40), ..bot.options() };
        // 1. Seed a session and restart it so a fresh worker must re-attach.
        let adapter = bot.with(options());
        let id = seed(&adapter, message("initial")).await;
        adapter.destroy().await.unwrap();

        // 2. When sessionCapabilities.resume is advertised, adapter uses session/resume (not session/load).
        let adapter = bot.with(options());
        let resumed = say(&adapter, &id, "[ECHO_META]").await;
        assert!(resumed.contains("resumed=1") && resumed.contains("loaded=0"), "{resumed}");
        adapter.destroy().await.unwrap();

        // 3. When session/resume is unavailable and session/load replays historical updates, zero bogus
        //    task_notification is emitted and parent goal / contextUsage are not corrupted.
        let child_env = bot.env(&[("MOCK_NO_RESUME", "1"), ("MOCK_REPLAY_ON_LOAD", "1")]);
        let adapter = bot.with(OpenCodeAcpAdapterOptions { child_env, ..options() });
        let events = Events::default();
        assert!(ask(&adapter, &id, events.message("[ECHO_META]")).await.contains("loaded=1"));
        sleep(180).await;
        assert!(events.of("task_notification").is_empty());
        assert_eq!(adapter.get_context_usage(&id, None, true).await.unwrap(), None);
        let english = |text: &str| UserMessageInput { locale: Some(Locale::En), ..message(text) };
        assert!(ask(&adapter, &id, english("/goal")).await.contains("No active OpenCode goal"));

        // 4. Child-session session_info_update (opencode/goal) and idle usage_update never clobber parent goal or /context.
        ask(&adapter, &id, english("/goal Keep parent goal")).await;
        say(&adapter, &id, "[CHILD_STATE_CLOBBER]").await;
        sleep(100).await;
        let context = adapter.get_context_usage(&id, None, true).await.unwrap();
        assert_eq!(json!(context), json!({ "pressureTokens": 5000, "contextWindow": 200_000 }));
        let goal = ask(&adapter, &id, english("/goal")).await;
        assert!(goal.contains("Keep parent goal") && !goal.contains("Child rogue goal"), "{goal}");
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn keeps_options_across_empty_answers_and_commits_instructions_with_the_prompt() {
    run(async {
        let bot = Bot::new("config");
        let child_env = bot.env(&[("MOCK_EMPTY_CONFIG_OPTIONS", "1")]);
        let adapter = bot.with(OpenCodeAcpAdapterOptions { child_env, ..bot.options() });
        let rule = "KEEP_ME_SYSTEM_RULE";
        let ruled = |text: &str| UserMessageInput { instructions: Some(rule.to_owned()), ..message(text) };
        // 1. Pre-commit failure must NOT mark instructions as applied.
        let blocked = UserMessageInput { assert_before_input_commit: Some(Rc::new(|| Err(JsError::new("blocked-before-commit")))), ..ruled("blocked") };
        assert_eq!(refusal(&adapter, "tarobot-7-config", blocked).await.message(), "blocked-before-commit");
        // Next turn must still include <system_instructions>.
        let first = adapter.send_user_message("tarobot-7-config", ruled("hello")).await.unwrap();
        assert!(first.text.contains(rule));
        let id = first.session_id.unwrap();
        // Following turn with same instructions omits them once committed.
        assert!(!ask(&adapter, &id, ruled("hello2")).await.contains(rule));

        // 2. Switching model/mode/effort when server returns empty configOptions[] must NOT wipe cached options.
        assert!(say(&adapter, &id, "/plan check").await.contains("mode=plan"));
        assert!(say(&adapter, &id, "/build apply").await.contains("mode=build"));
        let effort = UserMessageInput { engine_override: over("openai/gpt-5.4", Some(Effort::High)), ..message("think hard") };
        assert!(ask(&adapter, &id, effort).await.contains("effort=high"));
        let model = UserMessageInput { engine_override: over("local/plain", None), ..message("switch") };
        assert!(ask(&adapter, &id, model).await.contains("model=local/plain"));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn sends_instructions_again_after_a_compaction_or_a_native_command() {
    run(async {
        let bot = Bot::new("instructions");
        let adapter = bot.adapter();
        let rule = "KEEP_ME_AFTER_COMPACTION";
        let ruled = |text: &str| UserMessageInput { instructions: Some(rule.to_owned()), ..message(text) };
        let first = adapter.send_user_message("tarobot-17-rules", ruled("hello")).await.unwrap();
        assert!(first.text.contains(rule));
        let id = first.session_id.unwrap();
        for (text, repeated) in [
            ("hello again", false),
            // Automatic compaction during a turn: the next prompt carries the instructions again, once.
            ("[AUTO_COMPACT] long work", false),
            ("after compaction", true),
            ("steady", false),
            // A native command turn resets as well; the command itself goes out as it is.
            ("/review", false),
            ("after review", true),
        ] {
            assert_eq!(ask(&adapter, &id, ruled(text)).await.contains(rule), repeated, "{text}");
        }
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn a_goal_read_failure_is_retried_instead_of_caching_an_empty_goal() {
    run(async {
        let bot = Bot::new("read-goal");
        let adapter = bot.adapter();
        let id = seed(&adapter, message("hello")).await;
        say(&adapter, &id, "/goal Ship it").await;
        adapter.destroy().await.unwrap();
        let adapter = bot.with(OpenCodeAcpAdapterOptions { child_env: bot.env(&[("MOCK_GOAL_READ_FAILURE", "1")]), ..bot.options() });
        let error = refusal(&adapter, &id, message("/goal")).await;
        assert!(error.message().contains("Goal storage unavailable"), "{error:?}");
        assert!(ask(&adapter, &id, message("/goal")).await.contains("Ship it"));
        adapter.destroy().await.unwrap();
    });
}
