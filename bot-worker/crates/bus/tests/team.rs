//! The team commands while they run: what a stop reaches, what waits for what
//! and which turn holds the conversation. From `shared-delegation-commands`,
//! `shared-crew-workflow`, `shared-mini-bus-commands`, `shared-board-commands`,
//! `agent-bus-audit-boundaries`, `core-goal-control-races`,
//! `core-native-goal` and `engine-audit3-fixes`; `commands.rs` and
//! `core_bus.rs` cover the rest of them.
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use support::{FakeBridge, Folder, reply, run, until};
use tb_board::board_service::BoardService;
use tb_board::board_store::{BoardTaskStatus, RecoverStaleRunsInput};
use tb_bus::board_commands::handle_board_core_command;
use tb_bus::bus::{claim_core_run_slot, is_core_run_active, live_concurrent_turn};
use tb_bus::bus_client::delegate_to_instance;
use tb_bus::bus_config::{BusCrewConfig, BusCrewRoles};
use tb_bus::bus_handler::create_bus_talk_handler;
use tb_bus::bus_protocol::is_retryable;
use tb_bus::bus_registry::{register_instance, resolve_channel_root};
use tb_bus::bus_server::{BusServer, create_bus_server, start_bus_server, stop_bus_server};
use tb_bus::crew_workflow::{CrewWorkflow, handle_crew_core_workflow};
use tb_bus::delegation_commands::handle_delegation_core_command;
use tb_bus::mini_bus_commands::handle_mini_bus_core_command;
use tb_bus::turn_bookkeeping::{CommandContext, CommandMessage};
use tb_core_api::{ActiveRun, BusDelegateInput, BusTalkResponse, DelegateToInstance, RunController, ServiceRuntime, TurnInput, TurnResponse};
use tb_engine_api::Locale;
use tb_js::promise::LocalFuture;
use tb_js::{AbortController, Deferred, JsError, Promise, Res, time};
use tb_media::chat_queue::ChatQueue;

type Sent = Rc<RefCell<Vec<String>>>;

/// A command of a Bot, and what it answered.
fn command<F>(state_dir: &str, instance: &str, text: &str, turn: impl Fn(TurnInput) -> F + 'static) -> (CommandContext, Sent)
where
    F: Future<Output = Res<TurnResponse>> + 'static,
{
    let sent = Sent::default();
    let said = sent.clone();
    let context = CommandContext {
        state_dir: state_dir.to_owned(),
        instance_name: instance.to_owned(),
        started_at: time::now_ms(),
        locale: Locale::En,
        budget_usd: None,
        disable_runtime_timeout: false,
        resume_workspace_path: None,
        message: CommandMessage {
            chat_id: 5,
            user_id: 6,
            chat_type: "supergroup".into(),
            message_thread_id: None,
            conversation_key: "conversation".into(),
            text: text.into(),
        },
        send_message: Rc::new(move |text| {
            said.borrow_mut().push(text);
            Box::pin(async { Ok(()) })
        }),
        handle_authorized_message: Rc::new(move |input| Box::pin(turn(input))),
        ask_aside: None,
        chat_queue: ChatQueue::default(),
        abort_signal: None,
        on_approval_request: None,
        on_engine_event: None,
        on_handle_outcome: None,
        delegate_to_instance: None,
    };
    (context, sent)
}

fn peers<F>(answer: impl Fn(BusDelegateInput) -> F + 'static) -> Option<DelegateToInstance>
where
    F: Future<Output = Res<String>> + 'static,
{
    Some(Rc::new(move |input| {
        let answer = answer(input);
        let work: LocalFuture<'static, Res<BusTalkResponse>> =
            Box::pin(async move { Ok(BusTalkResponse { success: true, text: answer.await?, ..Default::default() }) });
        work
    }))
}

async fn settled() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

/// "renders truthful stopped fan results"
#[test]
fn a_stopped_fan_says_what_it_has() {
    let scenarios = ["none", "local", "peer", "prior-failure", "mixed", "all", "not-stopped"];
    for (locale, scenario) in [Locale::Zh, Locale::En].into_iter().flat_map(|locale| scenarios.map(|scenario| (locale, scenario))) {
        run(async {
            let targets = if scenario == "mixed" { r#""beta","gamma""# } else { r#""beta""# };
            let folder = Folder::new();
            let dir = folder.bot("alpha", &format!(r#"{{"bus":{{"peers":"*","secret":"s","parallel":[{targets}]}}}}"#));
            let answers: [Deferred<String>; 3] = std::array::from_fn(|_| Deferred::new());
            let [local, peer, extra] = &answers;
            let mine = local.clone();
            let (mut context, sent) = command(&dir, "alpha", "/fan task", move |_| {
                let mine = mine.clone();
                async move { mine.promise().await.map(|text| reply(&text)) }
            });
            let (stop, asked) = (AbortController::new(), Rc::new(Cell::new(0)));
            let (theirs, others, count) = (peer.clone(), extra.clone(), asked.clone());
            context.locale = locale;
            context.abort_signal = Some(stop.signal());
            context.delegate_to_instance = peers(move |input| {
                count.set(count.get() + 1);
                if input.target_instance == "gamma" { others.promise() } else { theirs.promise() }
            });
            let running = Promise::start(async move { handle_delegation_core_command(&context, None).await });
            let expected = if scenario == "mixed" { 2 } else { 1 };
            until("the peers are asked", || asked.get() == expected).await;

            let failed = |text: &str| Err(JsError::new(text));
            match scenario {
                "local" | "mixed" | "all" => local.settle(Ok("LOCAL_COMPLETED".into())),
                "prior-failure" => local.settle(failed("REAL_FAILURE_BEFORE_STOP")),
                "not-stopped" => local.settle(failed("Delegation was cancelled but this is an ordinary failure")),
                _ => false,
            };
            match scenario {
                "peer" | "all" | "not-stopped" => peer.settle(Ok("PEER_COMPLETED".into())),
                "mixed" => peer.settle(failed("REAL_FAILURE_BEFORE_STOP")),
                _ => false,
            };
            // Successful results and genuine earlier failures settle before the
            // stop; with "all", both only have an answer by then.
            if scenario != "all" {
                settled().await;
            }
            if scenario != "not-stopped" {
                stop.abort_with(JsError::new("explicit_user_stop"));
            }
            match scenario {
                "none" | "peer" => local.settle(failed("lab_engine_aborted")),
                "mixed" => extra.settle(failed("RAW_DELEGATION_CANCELLED")),
                _ => false,
            };
            if matches!(scenario, "none" | "local" | "prior-failure") {
                peer.settle(failed("RAW_DELEGATION_CANCELLED"));
            }
            assert!(running.await.unwrap());

            let zh = locale == Locale::Zh;
            let text = sent.borrow().last().unwrap().clone();
            let has = |part: &str| assert!(text.contains(part), "{scenario}: {part}\n{text}");
            let lacks = |part: &str| assert!(!text.contains(part), "{scenario}: {part}\n{text}");
            let stopped = if zh { "已停止，未返回完成结果。" } else { "Stopped before returning a completed result." };
            match scenario {
                "none" | "prior-failure" => {
                    has(if zh { "协作已停止，尚未取得完成结果。" } else { "Collaboration stopped. No completed results were received." });
                    lacks(if zh { "以下为已取得的结果" } else { "Available results follow" });
                    has(&format!("[beta] {stopped}"));
                    has(&if scenario == "none" { format!("[alpha] {stopped}") } else { "[alpha] Error: REAL_FAILURE_BEFORE_STOP".into() });
                }
                "local" | "peer" | "mixed" => {
                    let total = expected + 1;
                    has(&if zh {
                        format!("协作已停止，已保留 1/{total} 个 Bot 返回的结果。")
                    } else {
                        format!("Collaboration stopped. Results from 1/{total} Bots were preserved.")
                    });
                    has(if scenario == "peer" { "[beta]\nPEER_COMPLETED" } else { "[alpha]\nLOCAL_COMPLETED" });
                    let missing = match scenario {
                        "mixed" => "gamma",
                        "peer" => "alpha",
                        _ => "beta",
                    };
                    has(&format!("[{missing}] {stopped}"));
                    if scenario == "mixed" {
                        has("[beta] Error: REAL_FAILURE_BEFORE_STOP");
                    }
                }
                "all" => {
                    has(if zh { "已收到停止请求；所有 2 个 Bot 均已返回结果。" } else { "Stop requested. All 2 Bots returned results." });
                    has("[alpha]\nLOCAL_COMPLETED");
                    has("[beta]\nPEER_COMPLETED");
                    lacks(stopped);
                }
                _ => {
                    has("[alpha] Error: Delegation was cancelled but this is an ordinary failure");
                    has(if zh { "部分完成：1/2 个 Bot 返回结果。" } else { "Partially completed: 1/2 Bots returned results." });
                    lacks(stopped);
                    lacks(if zh { "协作已停止" } else { "Collaboration stopped" });
                }
            }
            lacks("lab_engine_aborted");
            lacks("RAW_DELEGATION_CANCELLED");
            assert_eq!(asked.get(), expected);
        });
    }
}

const CREW: &str = r#"{"bus":{"peers":"*","secret":"s","crew":{"enabled":true,"workflow":"research-report","coordinator":"lead","roles":{"researcher":"r","analyst":"a","writer":"w","reviewer":"v"}}}}"#;

/// One role of a crew that does its work at once.
fn specialist(input: &BusDelegateInput) -> Res<String> {
    Ok(match &*input.target_instance {
        "a" => "Analysis",
        "w" => "Draft report",
        "v" => "VERDICT: PASS\nISSUES:\n- none",
        _ => "Finding",
    }
    .into())
}

async fn questions(_: TurnInput) -> Res<TurnResponse> {
    Ok(reply("1. What changed first?\n2. What is measurable now?"))
}

fn keyed(key: &str) -> CrewWorkflow {
    CrewWorkflow { active_run_key: Some(key.into()), ..CrewWorkflow::default() }
}

/// "rejects a second crew run for the same chat while one is already active"
#[test]
fn one_crew_at_a_time() {
    run(async {
        let folder = Folder::new();
        let dir = folder.bot("lead", CREW);
        let gate = Deferred::<()>::new();
        let opened = gate.clone();
        let (mut first, first_sent) = command(&dir, "lead", "Analyze adoption trends.", move |input| {
            let opened = opened.clone();
            async move {
                opened.promise().await?;
                questions(input).await
            }
        });
        first.delegate_to_instance = peers(|input| async move { specialist(&input) });
        let mut second = first.clone();
        let sent = Sent::default();
        let said = sent.clone();
        second.send_message = Rc::new(move |text| {
            said.borrow_mut().push(text);
            Box::pin(async { Ok(()) })
        });
        let running = Promise::start(async move { handle_crew_core_workflow(&first, CrewWorkflow::default()).await });
        until("the first crew starts", || !first_sent.borrow().is_empty()).await;
        assert!(handle_crew_core_workflow(&second, CrewWorkflow::default()).await.unwrap());
        assert_eq!(*sent.borrow(), ["A crew run is already active for this chat."]);
        gate.resolve(());
        assert!(running.await.unwrap());
        assert_eq!(first_sent.borrow().last().unwrap(), "Draft report");
        assert!(handle_crew_core_workflow(&second, CrewWorkflow::default()).await.unwrap());
        assert_eq!(sent.borrow().last().unwrap(), "Draft report");
    });
}

/// "runs research sub-questions in parallel and continues when one specialist fails"
#[test]
fn sub_questions_are_researched_together() {
    run(async {
        let folder = Folder::new();
        let dir = folder.bot("lead", CREW);
        let (mut context, sent) = command(&dir, "lead", "Explain it.", questions);
        let answers: Rc<[Deferred<String>; 2]> = Rc::new([Deferred::new(), Deferred::new()]);
        let (asked, analysis) = (Rc::new(Cell::new(0)), Rc::new(RefCell::new(String::new())));
        let (waiting, count, prompt) = (answers.clone(), asked.clone(), analysis.clone());
        context.delegate_to_instance = peers(move |input| {
            let answer = (input.target_instance == "r").then(|| {
                count.set(count.get() + 1);
                waiting[count.get() - 1].promise()
            });
            if input.target_instance == "a" {
                prompt.replace(input.prompt.clone());
            }
            async move {
                match answer {
                    Some(answer) => answer.await,
                    None => specialist(&input),
                }
            }
        });
        let running = Promise::start(async move { handle_crew_core_workflow(&context, CrewWorkflow::default()).await });
        until("both questions are asked", || asked.get() == 2).await;
        answers[0].settle(Ok("Research findings A".into()));
        answers[1].settle(Err(JsError::new("research timeout")));
        assert!(running.await.unwrap());
        assert!(sent.borrow().iter().any(|text| text == "Research stage completed with 1 failed sub-question."));
        assert!(analysis.borrow().contains("Research findings A") && analysis.borrow().contains("RESEARCH FAILED: research timeout"));
    });
}

/// "releases the active crew lock when setup fails before the workflow try/finally starts"
#[test]
fn a_crew_that_cannot_start_leaves_no_lock() {
    run(async {
        let folder = Folder::new();
        let dir = folder.bot("lead", CREW);
        let runs = format!("{dir}/crew-runs");
        std::fs::write(&runs, "in the way").unwrap();
        let (mut context, sent) = command(&dir, "lead", "Explain it.", questions);
        context.delegate_to_instance = peers(|input| async move { specialist(&input) });
        assert!(handle_crew_core_workflow(&context, keyed("setup")).await.is_err());
        std::fs::remove_file(&runs).unwrap();
        assert!(handle_crew_core_workflow(&context, keyed("setup")).await.unwrap());
        assert!(!sent.borrow().iter().any(|text| text.contains("already active")));
        assert_eq!(sent.borrow().last().unwrap(), "Draft report");
    });
}

/// "serializes mini crew calls to the same role topic instead of tripping the busy guard"
#[test]
fn a_mini_conversation_runs_one_turn_at_a_time() {
    run(async {
        let folder = Folder::new();
        let dir = folder.bot("bot", "{}");
        let (busy, researched) = (Rc::new(RefCell::new(Vec::new())), Rc::new(Cell::new(0)));
        let (running, count) = (busy.clone(), researched.clone());
        let (mut context, sent) = command(&dir, "bot", "", move |input| {
            let (running, count) = (running.clone(), count.clone());
            async move {
                let topic = input.message_thread_id;
                assert!(!running.borrow().contains(&topic), "two turns at once");
                running.borrow_mut().push(topic);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                running.borrow_mut().retain(|other| *other != topic);
                Ok(reply(match topic {
                    Some(21) => {
                        count.set(count.get() + 1);
                        "Research"
                    }
                    Some(22) => "Analysis",
                    Some(23) => "Draft report",
                    Some(24) => "VERDICT: PASS\nISSUES:\n- none",
                    _ => "1. Market size?\n2. Adoption barriers?",
                }))
            }
        });
        for (topic, name) in [(21, "researcher"), (22, "analyst"), (23, "writer"), (24, "reviewer")] {
            context.message.message_thread_id = Some(topic);
            context.message.conversation_key = format!("conversation:{topic}");
            for text in [format!("/mini here {name}"), format!("/mini role {name} {name}")] {
                context.message.text = text;
                assert!(handle_mini_bus_core_command(&context).await.unwrap());
            }
        }
        context.message = CommandMessage {
            message_thread_id: None,
            conversation_key: "conversation".into(),
            text: "/mini crew research-report Analyze the market.".into(),
            ..context.message
        };
        assert!(handle_mini_bus_core_command(&context).await.unwrap());
        assert_eq!(researched.get(), 2);
        assert_eq!(sent.borrow().last().unwrap(), "Draft report");
    });
}

/// "does not complete or promote a board run that was recovered while delegation was in flight"
#[test]
fn a_recovered_board_run_ignores_its_late_answer() {
    run(async {
        let folder = Folder::new();
        let dir = folder.bot("bot", "{}");
        let board = dir.clone();
        let (mut context, sent) = command(&dir, "bot", "", move |_| {
            let board = board.clone();
            async move {
                let recover = RecoverStaleRunsInput {
                    older_than_ms: 0.0,
                    now: Some(time::now_ms() + 1000),
                    reason: Some("manual board recovery".into()),
                    ..Default::default()
                };
                BoardService::new(&board).recover_stale_runs(recover).await?;
                Ok(reply("Late success should be ignored."))
            }
        });
        context.message.message_thread_id = Some(22);
        context.message.conversation_key = "conversation:22".into();
        context.message.text = "/mini here writer".into();
        assert!(handle_mini_bus_core_command(&context).await.unwrap());
        context.message.message_thread_id = None;
        context.message.conversation_key = "conversation".into();
        for text in [
            "/board add Draft launch copy",
            "/board assign B1 writer",
            "/board add Publish launch copy",
            "/board dep B2 B1",
            "/board ready B1",
            "/board run B1",
        ] {
            context.message.text = text.into();
            assert!(handle_board_core_command(&context).await.unwrap());
        }
        assert!(sent.borrow().last().unwrap().contains("Run failed B1"), "{sent:?}");
        let board = BoardService::new(&dir);
        let first = board.get_task("B1").await.unwrap().unwrap();
        assert_eq!((first.status, first.blocked_reason.as_deref()), (BoardTaskStatus::Blocked, Some("manual board recovery")));
        assert_eq!(board.get_task("B2").await.unwrap().unwrap().status, BoardTaskStatus::Todo);
    });
}

// --- with real peers --------------------------------------------------------

/// Bot `name` behind its real listener, registered for its neighbours.
async fn listen(folder: &Folder, name: &str, config: &str, bridge: Rc<FakeBridge>) -> (String, BusServer) {
    let dir = folder.bot(name, config);
    let handler = create_bus_talk_handler(bridge, &dir, name);
    let server = create_bus_server(name, &dir, handler, Some("secret".into()));
    let port = start_bus_server(&server, 0).await.unwrap();
    register_instance(&resolve_channel_root(&dir), name, port, "secret").await.unwrap();
    (dir, server)
}

/// "keeps repeated-Bot and coordinator-local roles, delegating remote roles through the real Bus"
#[test]
fn a_crew_works_through_real_peers() {
    run(async {
        let folder = Folder::new();
        let beta = FakeBridge::new(|input| {
            let text = if input.text.contains("VERDICT") { "VERDICT: PASS\nISSUES:\n- none" } else { "beta result" };
            std::future::ready(Ok(reply(text)))
        });
        // alpha may delegate only to beta; it is deliberately not its own peer.
        let alpha = folder.bot("alpha", r#"{"bus":{"peers":["beta"],"secret":"alpha-secret"}}"#);
        let (_, server) = listen(&folder, "beta", r#"{"bus":{"peers":["alpha"],"secret":"secret"}}"#, beta.clone()).await;
        let (mut context, sent) = command(&alpha, "alpha", "Research this", questions);
        let local = Rc::new(Cell::new(0));
        let count = local.clone();
        // The Gateway runs the coordinator's own roles locally (no self grant).
        context.delegate_to_instance = Some(Rc::new(move |input| {
            if input.target_instance != "alpha" {
                return Box::pin(delegate_to_instance(input));
            }
            count.set(count.get() + 1);
            Box::pin(async { Ok(BusTalkResponse { success: true, text: "alpha analysis".into(), ..Default::default() }) })
        }));
        let roles = BusCrewRoles { researcher: "beta".into(), analyst: "alpha".into(), writer: "beta".into(), reviewer: "beta".into() };
        let crew = BusCrewConfig { coordinator: "alpha".into(), roles, max_research_questions: 2, max_revision_rounds: 0 };
        let options = CrewWorkflow { crew_config: Some(crew), agent_bus: true, ..CrewWorkflow::default() };
        assert!(handle_crew_core_workflow(&context, options).await.unwrap());
        assert_eq!((beta.turns.borrow().len(), local.get()), (4, 1));
        assert_eq!(sent.borrow().last().unwrap(), "beta result");
        stop_bus_server(&server, 1000).await;
    });
}

/// "checks a revoked permission on the next step without cancelling an admitted step"
#[test]
fn a_revoked_peer_finishes_its_step_and_gets_no_other() {
    for revoked in ["alpha", "beta"] {
        run(async {
            let folder = Folder::new();
            let (entered, held) = (Rc::new(Cell::new(false)), Deferred::<()>::new());
            let (seen, wait) = (entered.clone(), held.clone());
            let beta = FakeBridge::new(move |input| {
                seen.set(true);
                let wait = wait.clone();
                async move {
                    wait.promise().await?;
                    assert!(!input.abort_signal.unwrap().is_aborted());
                    Ok(reply("confirmed output"))
                }
            });
            let alpha = folder.bot("alpha", r#"{"bus":{"peers":["beta"],"secret":"alpha-secret"}}"#);
            let (_, server) = listen(&folder, "beta", r#"{"bus":{"peers":["alpha"],"secret":"secret"}}"#, beta.clone()).await;
            let step = |prompt: &str| BusDelegateInput {
                from_instance: "alpha".into(),
                target_instance: "beta".into(),
                prompt: prompt.into(),
                state_dir: alpha.clone(),
                ..Default::default()
            };
            let first = Promise::start(delegate_to_instance(step("first step")));
            until("the step is admitted", || entered.get()).await;
            folder.bot(revoked, r#"{"bus":{"peers":["unselected_peer"],"secret":"secret"}}"#);
            held.resolve(());
            assert_eq!(first.await.unwrap().text, "confirmed output");
            let refused = delegate_to_instance(step("next step")).await.unwrap_err();
            assert_eq!((refused.code(), is_retryable(&refused)), (Some("peer_not_allowed"), false));
            assert_eq!(beta.turns.borrow().len(), 1);
            stop_bus_server(&server, 1000).await;
        });
    }
}

// --- the slot of a conversation ---------------------------------------------

fn turn() -> Rc<ActiveRun> {
    Rc::default()
}

/// A `/goal` pursuit in the slot of the conversation `c`.
fn pursue(runtime: &ServiceRuntime) -> Rc<ActiveRun> {
    let goal = Rc::new(ActiveRun { abort_controller: RunController::goal(), ..ActiveRun::default() });
    goal.goal_watch.set(true);
    runtime.active_runs.set("c", goal.clone());
    goal
}

fn holder(runtime: &ServiceRuntime) -> Option<Rc<ActiveRun>> {
    runtime.active_runs.get("c")
}

#[test]
fn a_turn_replaces_or_leaves_another() {
    let runtime = ServiceRuntime::new(None);
    let (old, command, new) = (turn(), turn(), turn());
    let old_slot = claim_core_run_slot(&runtime, "c", old.clone(), true);
    let command_slot = claim_core_run_slot(&runtime, "c", command.clone(), true);
    assert!(Rc::ptr_eq(&holder(&runtime).unwrap(), &old));
    assert!(is_core_run_active(&runtime, "c", &old.abort_controller) && is_core_run_active(&runtime, "c", &command.abort_controller));
    let new_slot = claim_core_run_slot(&runtime, "c", new.clone(), false);
    assert!(!is_core_run_active(&runtime, "c", &old.abort_controller));
    // A newer handle is never clobbered.
    drop(old_slot);
    assert!(Rc::ptr_eq(&holder(&runtime).unwrap(), &new));
    // What still runs moves up.
    drop(new_slot);
    assert!(Rc::ptr_eq(&holder(&runtime).unwrap(), &command));
    drop(command_slot);
    assert!(holder(&runtime).is_none() && runtime.concurrent_runs.get("c").is_none());
}

#[test]
fn a_cancelled_turn_does_not_move_up() {
    let runtime = ServiceRuntime::new(None);
    let (first, second) = (turn(), turn());
    let slot = claim_core_run_slot(&runtime, "c", first, true);
    let _second = claim_core_run_slot(&runtime, "c", second.clone(), true);
    second.abort_controller.abort();
    assert!(!is_core_run_active(&runtime, "c", &second.abort_controller));
    drop(slot);
    assert!(holder(&runtime).is_none());
}

/// A stop reaches the attached turn first and the pursuit only without one.
#[test]
fn a_pursuit_keeps_the_slot() {
    for leave in [false, true] {
        let runtime = ServiceRuntime::new(None);
        let (goal, ordinary) = (pursue(&runtime), turn());
        let slot = claim_core_run_slot(&runtime, "c", ordinary.clone(), leave);
        assert!(Rc::ptr_eq(&holder(&runtime).unwrap(), &goal));
        assert!(Rc::ptr_eq(&live_concurrent_turn(&goal).unwrap(), &ordinary));
        assert!(is_core_run_active(&runtime, "c", &ordinary.abort_controller) && !is_core_run_active(&runtime, "c", &goal.abort_controller));
        goal.abort_controller.abort();
        assert!(ordinary.abort_controller.signal().is_aborted() && !goal.abort_controller.signal().is_aborted());
        drop(slot);
        assert!(live_concurrent_turn(&goal).is_none() && Rc::ptr_eq(&holder(&runtime).unwrap(), &goal));
        goal.abort_controller.abort();
        assert!(goal.abort_controller.signal().is_aborted());
    }
}

#[test]
fn a_foreign_watcher_is_left_alone() {
    let runtime = ServiceRuntime::new(None);
    let (watch, ordinary) = (turn(), turn());
    watch.goal_watch.set(true);
    runtime.active_runs.set("c", watch.clone());
    let slot = claim_core_run_slot(&runtime, "c", ordinary.clone(), false);
    assert!(Rc::ptr_eq(&holder(&runtime).unwrap(), &watch) && is_core_run_active(&runtime, "c", &ordinary.abort_controller));
    drop(slot);
    assert!(Rc::ptr_eq(&holder(&runtime).unwrap(), &watch) && runtime.concurrent_runs.get("c").is_none());
}

/// "a turn adopted by a resumed goal detaches when its original claim ends",
/// and the pursuit that ends first leaves the slot to the turn.
#[test]
fn a_resumed_goal_adopts_a_running_turn() {
    let runtime = ServiceRuntime::new(None);
    let ordinary = turn();
    let slot = claim_core_run_slot(&runtime, "c", ordinary.clone(), false);
    let goal = pursue(&runtime);
    goal.abort_controller.attach_concurrent_turn(&ordinary);
    drop(slot);
    assert!(live_concurrent_turn(&goal).is_none() && Rc::ptr_eq(&holder(&runtime).unwrap(), &goal));

    let slot = claim_core_run_slot(&runtime, "c", ordinary.clone(), false);
    runtime.active_runs.set("c", ordinary.clone());
    assert!(is_core_run_active(&runtime, "c", &ordinary.abort_controller));
    drop(slot);
    assert!(holder(&runtime).is_none() && live_concurrent_turn(&goal).is_none());
}
