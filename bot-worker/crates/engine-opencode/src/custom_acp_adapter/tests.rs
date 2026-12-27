//! The adapter's cases of `tests/custom-acp-agents.test.ts`, against scripted
//! agents in Node.
use tb_engine_api::errors::{START_FAILED, TURN_CANCELLED};
use tb_engine_api::with_delta;
use tb_js::AbortController;

use super::*;
use crate::testing::{Check, Events, TempDir, allow, approver, expect, message, run, sorted, until};

fn agent(id: &str, name: &str, args: &[&str]) -> StoredCustomAgent {
    StoredCustomAgent {
        id: id.to_owned(),
        name: name.to_owned(),
        executable: "node".to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        cwd: None,
        verified_at: None,
        capabilities: None,
    }
}

fn options(dir: &TempDir) -> CustomAcpAdapterOptions {
    CustomAcpAdapterOptions { child_env: Some(dir.env()), ..Default::default() }
}

fn turn(approval_mode: ApprovalMode, on_engine_event: Option<EventSink>, on_approval_request: Option<ApprovalHandler>) -> Rc<ActiveTurn> {
    Rc::new(ActiveTurn {
        text: RefCell::default(),
        on_progress: None,
        on_engine_event,
        on_approval_request,
        approval_mode,
        abort_signal: None,
        locale: None,
        declined: Cell::new(false),
        tools: RefCell::default(),
        finished_tools: RefCell::default(),
        cost_before: Cell::default(),
        latest_cost: Cell::default(),
    })
}

async fn refused(adapter: &CustomAcpAdapter, session_id: &str, input: UserMessageInput, words: &str) {
    let error = adapter.send_user_message(session_id, input).await.unwrap_err();
    assert!(error.message().contains(words), "{}", error.message());
}

#[test]
fn retains_the_cost_of_an_exited_process_without_reopening_prior_spend() {
    let dir = TempDir::new("custom-cost");
    let adapter = CustomAcpAdapter::new(agent("cost", "Cost", &[]), options(&dir));
    let pending = turn(ApprovalMode::Normal, None, None);
    pending.cost_before.set(Some(1.0));
    adapter.0.active_turns.borrow_mut().insert("native".to_owned(), pending.clone());
    for amount in [1.5, 1.25] {
        adapter
            .handle_update(&json!({ "sessionId": "native", "update": { "sessionUpdate": "usage_update", "cost": { "amount": amount, "currency": "USD" } } }));
    }
    adapter.reset_process();
    assert_eq!(CustomAcpAdapter::turn_usage(&pending, None).unwrap().cost_usd, Some(0.5));
}

#[test]
fn keeps_the_state_of_a_live_process_and_cancels() {
    run(async {
        let dir = TempDir::new("ga");
        let config = dir.write("bot-config.json", r#"{"approvalMode":"normal"}"#);
        let script = dir.program("acp-agent.cjs");
        let adapter = CustomAcpAdapter::new(
            agent("genericagent", "GenericAgent", &[&script, "--profile", "genericagent"]),
            CustomAcpAdapterOptions { workspace_path: Some(dir.text()), config_path: Some(config), ..options(&dir) },
        );
        assert!(adapter.supports_turn_scoped_env());
        let session = adapter.create_session(101).await.unwrap();
        assert_eq!(session, "tarobot-101");
        let events = Events::default();
        let first = adapter.send_user_message(&session, events.message("Remember CODE:ORBIT-42")).await.unwrap();
        assert_eq!(first.text, "turn=1;model=default;remembered=ORBIT-42");
        let native = first.session_id.unwrap();
        assert_eq!(
            events.all(),
            [
                json!({ "type": "session", "sessionId": native }),
                json!({ "type": "thinking", "text": "planning", "delta": true, "sessionId": native }),
                json!({ "type": "assistant_text", "text": first.text, "delta": true, "sessionId": native }),
            ]
        );
        let second = adapter.send_user_message(&native, message("Repeat code")).await.unwrap();
        assert_eq!(second.text, "turn=2;model=default;remembered=ORBIT-42");
        assert_eq!(second.session_id, None);

        // Cancellation via AbortSignal triggers session/cancel and EngineTurnCancelledError
        let stop = AbortController::new();
        let input = UserMessageInput { abort_signal: Some(stop.signal()), ..message("SLOW_CANCEL") };
        let running = Promise::start(adapter.clone().run_user_message(native.clone(), input));
        until("active prompt", || adapter.0.active_turns.borrow().contains_key(&native)).await;
        let owner = adapter.0.active_turns.borrow()[&native].clone();
        let cancelled = AbortController::new();
        cancelled.abort();
        let late = UserMessageInput { abort_signal: Some(cancelled.signal()), ..message("late") };
        assert!(adapter.send_user_message(&native, late).await.unwrap_err().is(TURN_CANCELLED));
        assert!(Rc::ptr_eq(&owner, &adapter.0.active_turns.borrow()[&native]));
        assert!(!running.is_settled());
        stop.abort();
        assert!(running.await.unwrap_err().is(TURN_CANCELLED));
        assert!(adapter.0.active_turns.borrow().is_empty());
        adapter.destroy().await.unwrap();
        refused(&adapter, &native, message("late"), "Custom ACP adapter has been closed.").await;
    });
}

#[test]
fn loads_a_session_after_a_restart_and_follows_model_and_permission_mode() {
    run(async {
        let dir = TempDir::new("full");
        let config = dir.write("bot-config.json", r#"{"approvalMode":"normal"}"#);
        let (script, store) = (dir.program("acp-agent.cjs"), dir.path("sessions.json"));
        let adapter = || {
            CustomAcpAdapter::new(
                agent("full-acp", "Full ACP", &[&script, "--profile", "full", "--store", &store]),
                CustomAcpAdapterOptions { workspace_path: Some(dir.text()), config_path: Some(config.clone()), ..options(&dir) },
            )
        };
        // The Bot's current model counts, not the one of the adapter's start.
        let alpha = adapter();
        dir.write("bot-config.json", r#"{"approvalMode":"normal","model":"model-alpha"}"#);
        let first = alpha.send_user_message("tarobot-202", message("Save CODE:NOVA-99")).await.unwrap();
        assert_eq!(first.text, "turn=1;model=model-alpha;remembered=NOVA-99");
        let session = first.session_id.unwrap();
        // Normal mode with approval callback allowing
        let (ask, requests) = approver(|_| allow(false, None));
        let input = UserMessageInput { on_approval_request: Some(ask), ..message("REQUIRE_TOOL") };
        let second = alpha.send_user_message(&session, input).await.unwrap();
        assert_eq!(second.text, "approved:allow_once;turn=2;model=model-alpha;remembered=NOVA-99");
        {
            let requests = requests.borrow();
            assert_eq!((requests[0].engine, requests[0].tool_name.as_str()), (Engine::CustomAcp, "shell_exec"));
            assert_eq!(requests[0].tool_input, json!({ "cmd": "echo ok" }));
            assert_eq!(requests[0].permission_suggestions.as_ref().map(Vec::len), Some(2));
        }
        // Normal mode without approval handler fails closed (denied)
        let third = alpha.send_user_message(&session, message("REQUIRE_TOOL")).await.unwrap();
        assert_eq!(third.text, "denied;turn=3;model=model-alpha;remembered=NOVA-99");
        alpha.destroy().await.unwrap();

        // Restart process and resume via session/load + bypass approval mode + model-beta
        dir.write("bot-config.json", r#"{"approvalMode":"bypass","model":"model-beta"}"#);
        let beta = adapter();
        let fourth = beta.send_user_message(&session, message("REQUIRE_TOOL")).await.unwrap();
        assert_eq!(fourth.text, "approved:allow_once;turn=4;model=model-beta;remembered=NOVA-99");
        beta.destroy().await.unwrap();
    });
}

#[test]
fn rejects_another_protocol_version_and_joins_split_characters() {
    run(async {
        let dir = TempDir::new("edge");
        let adapter = |script: &str| CustomAcpAdapter::new(agent("a", "An Agent", &[&dir.program(script)]), options(&dir));
        let newer = adapter("acp-v2.cjs");
        let words = "Custom ACP agent \"An Agent\" returned an unsupported ACP protocolVersion (only ACP v1 is supported).";
        refused(&newer, "tarobot-1", message("hi"), words).await;
        assert!(newer.0.child.borrow().is_none() && newer.0.initialized.borrow().is_none());
        newer.destroy().await.unwrap();

        let split = adapter("acp-utf8-split.cjs");
        let answer = split.send_user_message("tarobot-utf8", message("ping")).await.unwrap();
        assert_eq!(answer.text, "前缀你好🚀🎉");
        split.destroy().await.unwrap();
    });
}

#[test]
fn keeps_the_bound_session_unless_the_agent_says_it_is_gone() {
    run(async {
        let dir = TempDir::new("load");
        let mode = dir.write("load-mode.txt", "transient");
        let script = dir.program("acp-load.cjs");
        let adapter = CustomAcpAdapter::new(agent("load-agent", "Load Agent", &[&script, &mode]), options(&dir));
        let events = Events::default();
        for (mode, words) in [
            // -32603 transient storage error preserves bound session
            ("transient", "temporary storage unavailable"),
            // -32601 Method not found preserves bound session (no silent session/new!)
            ("method-not-found", "Method not found"),
            // -32002 pointing at a missing filesystem path preserves bound session
            ("missing-path", "Resource not found"),
            // -32800 Request cancelled with matching sessionId MUST preserve bound session (never rebind!)
            ("cancelled-same-session", "Request cancelled"),
            // -32002 with resourceType="session" but mismatched sessionId="separate" MUST preserve bound session!
            ("missing-other-session", "Resource not found"),
            // Incomplete JSON-RPC response envelope on session/load rejects and preserves bound session!
            ("empty-envelope-load", "invalid JSON-RPC 2.0 response envelope"),
        ] {
            dir.write("load-mode.txt", mode);
            refused(&adapter, "bound_history", events.message("hello"), words).await;
        }
        // MUST NOT have created or emitted a fresh session across any of the above!
        assert!(events.all().is_empty());

        // Once storage recovers, same bound_history resumes cleanly with zero session/new calls!
        dir.write("load-mode.txt", "ok");
        let resumed = adapter.send_user_message("bound_history", events.message("after recovery")).await.unwrap();
        assert_eq!((resumed.text.as_str(), resumed.session_id), ("sid=bound_history;newCalls=0", None));
        assert_eq!(events.of("session"), [json!({ "type": "session", "sessionId": "bound_history" })]);

        // Incomplete JSON-RPC response envelope on session/prompt MUST reject instead of synthesizing "Session ... completed."!
        dir.write("load-mode.txt", "empty-envelope-prompt");
        refused(&adapter, "bound_history", message("bad-prompt-resp"), "invalid JSON-RPC 2.0 response envelope").await;

        // Explicit session-not-found identifying the missing sessionId falls back to session/new.
        dir.write("load-mode.txt", "missing");
        let recreated = adapter.send_user_message("gone_history", message("recreate")).await.unwrap();
        assert_eq!((recreated.text.as_str(), recreated.session_id.as_deref()), ("sid=fresh_1;newCalls=1", Some("fresh_1")));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn maps_permission_scopes_strictly() {
    run(async {
        let dir = TempDir::new("perm");
        let adapter = CustomAcpAdapter::new(agent("perm-agent", "Perm Agent", &[&dir.program("acp-perm.cjs")]), options(&dir));
        for (text, session, once_scope, session_scope, chosen) in [
            // allow_always listed BEFORE allow_once -> an owner's once approval picks opt_once!
            ("ALWAYS_FIRST", false, Some("once"), Some("always"), "selected:opt_once"),
            // Owner session approval picks opt_always (labeled as persistent "always" scope, never turn-only!)
            ("ALWAYS_FIRST", true, Some("once"), Some("always"), "selected:opt_always"),
            // ONLY allow_always -> a stray once approval refuses to escalate!
            ("ONLY_ALWAYS", false, None, Some("always"), "selected:opt_reject"),
            // MULTIPLE allow_always options -> omits the ambiguous persistent scope and keeps only `once`!
            ("MULTI_ALWAYS", true, Some("once"), None, "selected:opt_once"),
            // ONLY allow_once -> session narrows safely to opt_once!
            ("ONLY_ONCE", true, Some("once"), None, "selected:opt_once"),
        ] {
            let (ask, requests) = approver(move |_| allow(session, None));
            let input = UserMessageInput { on_approval_request: Some(ask), ..message(text) };
            let answer = adapter.send_user_message("tarobot-p", input).await.unwrap();
            assert_eq!(answer.text, chosen, "{text}");
            let requests = requests.borrow();
            assert_eq!(requests[0].approval_scopes, Some(ApprovalScopes { once: once_scope, session: session_scope }), "{text}");
            let persistent = json!({ "optionId": "opt_always", "name": "Always", "kind": "allow_always" });
            let shown = requests[0].tool_input.get("acpPersistentPermission");
            assert_eq!(shown, session_scope.map(|_| &persistent), "{text}");
        }
        // Only an unknown option kind -> fails closed immediately without even showing a misleading approval card!
        let (ask, requests) = approver(|_| allow(false, None));
        let input = UserMessageInput { on_approval_request: Some(ask), ..message("UNKNOWN_ONLY") };
        assert_eq!(adapter.send_user_message("tarobot-p", input).await.unwrap().text, "cancelled:none");
        assert!(requests.borrow().is_empty());
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn reports_an_agent_that_is_missing_or_ends() {
    run(async {
        let dir = TempDir::new("lost");
        let missing = CustomAcpAdapter::new(StoredCustomAgent { executable: dir.path("nothing-here"), ..agent("m", "Missing", &[]) }, options(&dir));
        let words = format!("Custom ACP agent \"Missing\" executable not found: {}", dir.path("nothing-here"));
        refused(&missing, "tarobot-1", message("hi"), &words).await;
        let script = dir.program("acp-agent.cjs");
        let crash = CustomAcpAdapter::new(agent("c", "Crash", &[&script, "--profile", "crash"]), options(&dir));
        let words = "Custom ACP agent \"Crash\" exited (code=2, signal=null) (fatal: missing --llm-no dependency)";
        refused(&crash, "tarobot-1", message("hi"), words).await;

        // A process lost during a turn ends it; the next message starts another one.
        let adapter = CustomAcpAdapter::new(agent("g", "Generic", &[&script]), options(&dir));
        let running = Promise::start(adapter.clone().run_user_message("tarobot-1".to_owned(), message("SLOW_CANCEL")));
        until("the turn", || !adapter.0.active_turns.borrow().is_empty()).await;
        let child = adapter.0.child.borrow().clone().unwrap();
        kill_process_tree(child.pid(), KillOptions { grace_ms: Some(150), ..KillOptions::default() }).await.unwrap();
        assert_eq!(running.await.unwrap_err().message(), "Custom ACP agent \"Generic\" exited (code=null, signal=SIGTERM)");
        let next = adapter.send_user_message("tarobot-1", message("CODE:AGAIN")).await.unwrap();
        assert_eq!(next.text, "turn=1;model=default;remembered=AGAIN");
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn limits_a_turn_and_shows_tool_calls() {
    run(async {
        let dir = TempDir::new("limit");
        let script = dir.program("acp-agent.cjs");
        let adapter = CustomAcpAdapter::new(agent("g", "Generic", &[&script]), CustomAcpAdapterOptions { turn_timeout_ms: Some(80), ..options(&dir) });
        refused(&adapter, "tarobot-1", message("SLOW_CANCEL"), "Custom ACP turn timed out after 1 minute").await;

        let events = Events::default();
        let turn = turn(ApprovalMode::Normal, Some(events.sink()), None);
        adapter.0.active_turns.borrow_mut().insert("s1".to_owned(), turn);
        for update in [
            json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "title": " Read ", "rawInput": { "path": "a" } }),
            json!({ "sessionUpdate": "tool_call", "toolCallId": "t2", "locations": [{ "path": "b" }] }),
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "in_progress" }),
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed", "rawOutput": { "n": 1.0 } }),
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t2", "rawInput": { "path": "b" } }),
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t2", "status": "in_progress", "rawInput": { "path": "b" } }),
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t2", "status": "in_progress", "rawInput": { "path": "b" } }),
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t2", "status": "completed", "rawOutput": { "output": "text", "metadata": {} } }),
            json!({ "sessionUpdate": "tool_call_update", "status": "failed", "title": "Read", "content": [{ "text": "a" }, { "text": "b" }] }),
            json!({ "sessionUpdate": "tool_call_update", "status": "failed" }),
        ] {
            let line = json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "s1", "update": update } });
            adapter.handle_stdout_lines(vec![stringify(&line)]);
        }
        expect(
            events.all(),
            json!([
                { "type": "tool_use", "toolName": "Read", "toolInput": { "path": "a" }, "toolUseId": "t1", "sessionId": "s1" },
                { "type": "tool_use", "toolName": "tool", "toolInput": [{ "path": "b" }], "toolUseId": "t2" },
                { "type": "tool_result", "toolName": "Read", "toolUseId": "t1", "output": "{\"n\":1}", "isError": false },
                { "type": "tool_use", "toolName": "tool", "toolInput": { "path": "b" }, "toolUseId": "t2" },
                { "type": "tool_result", "toolName": "tool", "toolUseId": "t2", "output": "text", "isError": false },
                { "type": "tool_result", "toolName": "Read", "output": "ab", "isError": true },
                { "type": "tool_result", "toolName": "tool", "output": "failed", "isError": true },
            ]),
        );
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn streams_text_without_breaks_lists_changed_files_and_tells_a_declined_action() {
    run(async {
        let dir = TempDir::new("editor");
        let adapter = CustomAcpAdapter::new(agent("editor", "Editor", &[&dir.program("acp-editor.cjs")]), options(&dir));
        let events = Events::default();
        let answer = adapter.send_user_message("tarobot-1", events.message("EDIT")).await.unwrap();
        assert_eq!(answer.text, "4418");
        let streamed: Vec<_> = events.all().into_iter().filter(|event| matches!(event.str_prop("type"), Some("assistant_text" | "thinking"))).collect();
        assert_eq!(
            streamed,
            [
                json!({ "type": "thinking", "text": "think", "delta": true, "sessionId": "ses" }),
                json!({ "type": "assistant_text", "text": "44", "delta": true, "sessionId": "ses" }),
                json!({ "type": "assistant_text", "text": "18", "delta": true, "sessionId": "ses" }),
            ]
        );
        // An overwritten file is listed without lines: the agent does not tell what it contained.
        let changes: Vec<_> = events.of("tool_result").iter().map(|event| event.get("changes").cloned()).collect();
        assert_eq!(
            changes,
            [
                Some(json!([{ "path": "/w/new.txt", "diff": "@@ -0,0 +1,2 @@\n+a\n+b\n\\ No newline at end of file" }])),
                Some(json!([{ "path": "/w/old.txt", "diff": "" }])),
                Some(json!([{ "path": "/w/more.txt", "diff": "@@ -1,1 +1,1 @@\n-one\n+two" }])),
                None,
            ]
        );
        // The call is shown at once, and again when its input is known. Its result is what the agent shows of it.
        let read: Vec<_> = events.all().into_iter().filter(|event| event.str_prop("toolUseId") == Some("t4")).collect();
        expect(
            read,
            json!([
                { "type": "tool_use", "toolName": "read", "toolInput": {}, "toolUseId": "t4", "sessionId": "ses" },
                { "type": "tool_use", "toolName": "read", "toolInput": { "path": "/w/more.txt" }, "toolUseId": "t4", "sessionId": "ses" },
                { "type": "tool_result", "toolName": "read", "toolUseId": "t4", "output": "1: two", "isError": false, "sessionId": "ses" },
            ]),
        );
        let (ask, _) = approver(|_| ApprovalDecision::Deny);
        let input = UserMessageInput { on_approval_request: Some(ask), locale: Some(Locale::Zh), ..message("DELETE") };
        let declined = adapter.send_user_message("ses", input).await.unwrap();
        assert_eq!(declined.text, "I will delete it.\n\n已拒绝执行该操作，Editor 已停止本轮。");
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn tells_the_agent_to_stop_at_the_limit_and_says_when_an_answer_has_no_text() {
    run(async {
        let dir = TempDir::new("limit-cancel");
        let limited = CustomAcpAdapterOptions { turn_timeout_ms: Some(400), ..options(&dir) };
        let adapter = CustomAcpAdapter::new(agent("editor", "Editor", &[&dir.program("acp-editor.cjs")]), limited);
        let ask = async |text: &str| adapter.send_user_message("tarobot-1", UserMessageInput { locale: Some(Locale::Zh), ..message(text) }).await;
        assert_eq!(ask("CANCELLED?").await.unwrap().text, "false");
        assert_eq!(ask("WAIT").await.unwrap_err().message(), "Custom ACP turn timed out after 1 minute");
        assert_eq!(ask("CANCELLED?").await.unwrap().text, "true");
        assert_eq!(ask("NOTHING").await.unwrap().text, "Editor 已完成这次请求，没有文字回复。");
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn ends_a_running_command_when_the_agent_dies_and_not_before() {
    run(async {
        let dir = TempDir::new("dies");
        let alive = |pid: &str| std::process::Command::new("kill").args(["-0", pid]).stderr(std::process::Stdio::null()).status().unwrap().success();
        let adapter = CustomAcpAdapter::new(agent("editor", "Editor", &[&dir.program("acp-editor.cjs")]), options(&dir));
        let told = Rc::new(RefCell::new(String::new()));
        let heard = told.clone();
        let input = UserMessageInput { on_progress: Some(Rc::new(move |text: &str| *heard.borrow_mut() = text.to_owned())), ..message("SLEEP") };
        let turn = Promise::start({
            let adapter = adapter.clone();
            async move { adapter.send_user_message("tarobot-1", input).await }
        });
        until("the command runs", || !told.borrow().is_empty()).await;
        let (engine, shell) = told.borrow().split_once(' ').map(|(engine, shell)| (engine.to_owned(), shell.to_owned())).unwrap();
        crate::testing::sleep(1_500).await;
        assert!(alive(&shell));
        assert!(std::process::Command::new("kill").args(["-9", &engine]).status().unwrap().success());
        assert!(turn.await.unwrap_err().message().contains("signal=SIGKILL"));
        until("the command has ended", || !alive(&shell)).await;
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn says_why_an_agent_did_not_start() {
    run(async {
        let dir = TempDir::new("start");
        let script = dir.program("acp-editor.cjs");
        let failure = async |agent: StoredCustomAgent| {
            let adapter = CustomAcpAdapter::new(agent, options(&dir));
            let error = adapter.send_user_message("tarobot-1", message("hi")).await.unwrap_err();
            adapter.destroy().await.unwrap();
            assert!(error.is(START_FAILED), "{error}");
            (error.get_str("reason").unwrap(), error.get_str("detail").unwrap())
        };
        let told = |reason: &str, detail: &str| (reason.to_owned(), detail.to_owned());
        let gone = StoredCustomAgent { executable: "/srv/tools/gone-agent".to_owned(), ..agent("editor", "Editor", &[]) };
        assert_eq!(failure(gone).await, told("missing", "/srv/tools/gone-agent"));
        let crash = agent("editor", "Editor", &[&script, "crash"]);
        assert_eq!(failure(crash).await, told("failed", "Error: ENOTDIR: not a directory, mkdir '/srv/agent/data/log'"));
        let refuse = agent("editor", "Editor", &[&script, "refuse"]);
        assert_eq!(failure(refuse).await, told("failed", "unable to open database file"));
    });
}

/// The recorded results of `bot-worker/vectors/opencode.ts`.
#[test]
fn vectors() {
    run(async {
        let recorded = crate::testing::vectors("opencode");
        let rows = |name: &str| recorded.arr_prop(name).unwrap().iter().map(|row| row.as_array().unwrap().as_slice());
        let mut check = Check::default();
        for row in rows("errors") {
            let error = acp_rpc_error(row[1].as_str().unwrap());
            let data = |error: JsError| if row[3].is_null() { error } else { error.with("data", row[3].clone()) };
            let error = match row[0].as_str().unwrap() {
                "request" => data(error.with("code", row[2].as_i64().unwrap())),
                "history" => error.with("isTimeout", true),
                _ => data(error),
            };
            let expected = &row[4].as_array().unwrap()[3];
            check.same(&format!("missing {row:?}"), is_unrecoverable_missing_session_error(&error, "ses_1"), expected);
        }
        let adapter = CustomAcpAdapter::new(agent("a1", "My agent", &[]), CustomAcpAdapterOptions::default());
        let begin = |approval_mode, on_engine_event, on_approval_request| {
            let turn = turn(approval_mode, on_engine_event, on_approval_request);
            adapter.0.active_turns.borrow_mut().insert("ses".to_owned(), turn.clone());
            turn
        };
        for row in rows("customUpdates") {
            let events = Events::default();
            let turn = begin(ApprovalMode::Normal, Some(events.sink()), None);
            adapter.handle_update(&json!({ "sessionId": "ses", "update": row[0] }));
            check.same(&format!("text of {}", row[0]), &*turn.text.borrow(), &row[1]);
            let mut actual = events.all();
            if row[0]["sessionUpdate"] == "tool_call" && matches!(row[0].str_prop("status"), Some("completed" | "failed")) {
                // The recording has only the announcement. The additional result must
                // be exactly the one produced by a separate terminal update.
                let result = actual.pop().unwrap();
                let separate = Events::default();
                begin(ApprovalMode::Normal, Some(separate.sink()), None);
                let mut update = row[0].clone();
                update["sessionUpdate"] = "tool_call_update".into();
                adapter.handle_update(&json!({ "sessionId": "ses", "update": update }));
                assert_eq!(result["type"], "tool_result");
                assert_eq!(separate.of("tool_result"), [result]);
            }
            check.same(
                &format!("events of {}", row[0]),
                actual.iter().map(|event| sorted(&with_delta(event, false))).collect::<Vec<_>>(),
                &json!(sorted_all(&with_delta(&row[2], true))),
            );
        }
        for row in rows("customPermissions") {
            let decision = row[2].as_str().unwrap().to_owned();
            let asked = Rc::new(RefCell::new(Vec::new()));
            let (seen, answer) = (asked.clone(), decision.clone());
            let ask: ApprovalHandler = Rc::new(move |request| {
                let scopes = request.approval_scopes.unwrap();
                seen.borrow_mut().push(tb_js::obj! {
                    "engine": request.engine, "toolName": request.tool_name, "toolInput": request.tool_input, "sessionId": request.session_id,
                    "permissionSuggestions": request.permission_suggestions,
                    "approvalScopes": tb_js::obj! { "once" ?: scopes.once, "session" ?: scopes.session },
                });
                let decision = match answer.as_str() {
                    "throws" => Err(JsError::new("no")),
                    "deny" => Ok(ApprovalDecision::Deny),
                    scope => Ok(allow(scope == "session", None)),
                };
                Box::pin(async move { decision })
            });
            let mode = if row[1] == "bypass" { ApprovalMode::Bypass } else { ApprovalMode::Normal };
            begin(mode, None, (decision != "nobody").then_some(ask));
            let outcome = adapter.decide_permission(&row[0]).await;
            let label = format!("permission {} {} {decision}", row[0], row[1]);
            check.same(&label, outcome, &row[4]);
            check.same(&label, asked.borrow().iter().map(sorted).collect::<Vec<_>>(), &json!(sorted_all(&row[3])));
        }
        check.finish(2_000);
    });
}

fn sorted_all(list: &Value) -> Vec<Value> {
    list.as_array().unwrap().iter().map(sorted).collect()
}

#[test]
fn single_frame_results_are_final_per_tool_id() {
    run(async {
        let dir = TempDir::new("single-frame");
        let adapter = CustomAcpAdapter::new(agent("g", "Generic", &[]), options(&dir));
        let events = Events::default();
        let active = turn(ApprovalMode::Normal, Some(events.sink()), None);
        adapter.0.active_turns.borrow_mut().insert("s".to_owned(), active.clone());
        for status in ["completed", "failed"] {
            for kind in ["tool_call", "tool_call_update", "tool_call"] {
                adapter.handle_update(&json!({"sessionId":"s","update":{
                    "sessionUpdate":kind, "toolCallId":status, "status":status, "title":"Read", "rawOutput":"done"
                }}));
            }
            assert!(active.tools.borrow().is_empty());
        }
        expect(
            events.all(),
            json!([
                {"type":"tool_use","toolUseId":"completed"},
                {"type":"tool_result","toolUseId":"completed","output":"done","isError":false},
                {"type":"tool_use","toolUseId":"failed"},
                {"type":"tool_result","toolUseId":"failed","output":"done","isError":true}
            ]),
        );
    });
}
