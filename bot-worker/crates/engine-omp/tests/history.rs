//! `tests/omp-rpc-adapter.test.ts`: history anchors, steering evidence, fork
//! and rewind.
mod common;

use common::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tb_engine_api::*;
use tb_engine_omp::omp_rpc_adapter::OmpRpcAdapterOptions;
use tb_js::json::ValueExt;
use tb_js::{Value, json};

/// The session tree of a fake process.
#[derive(Clone)]
struct Tree {
    entries: Rc<RefCell<Vec<Value>>>,
    leaf: Rc<RefCell<Option<String>>>,
}

impl Tree {
    fn new(entries: Vec<Value>, leaf: Option<&str>) -> Self {
        Self { entries: Rc::new(RefCell::new(entries)), leaf: Rc::new(RefCell::new(leaf.map(str::to_owned))) }
    }
    fn push(&self, id: &str, parent: Option<&str>, message: &Value) {
        self.entries.borrow_mut().push(json!({ "id": id, "parentId": parent, "type": "message", "message": message }));
    }
    /// Adds an entry after the current leaf and makes it the leaf.
    fn append(&self, id: &str, message: &Value) {
        let parent = self.leaf.borrow().clone();
        self.push(id, parent.as_deref(), message);
        self.go(id);
    }
    fn go(&self, leaf: &str) {
        *self.leaf.borrow_mut() = Some(leaf.into());
    }
    fn data(&self) -> Value {
        json!({ "entries": *self.entries.borrow(), "leafId": *self.leaf.borrow() })
    }
}

#[test]
fn keeps_the_same_history_anchor_for_any_length_of_old_history() {
    for (count, mode) in [(100, "delta"), (1000, "delta"), (10_000, "delta"), (100, "legacy"), (100, "stale")] {
        run(async {
            let dir = TempDir::new();
            let mut entries: Vec<Value> = (0..count)
                .map(|index| json!({ "id": format!("h{index}"), "parentId": (index > 0).then(|| format!("h{}", index - 1)), "type": "marker" }))
                .collect();
            let active = format!("h{}", count - 1);
            entries.push(json!({ "id": "inactive-sibling", "parentId": "h0", "type": "marker" }));
            let tree = Tree::new(entries, Some(&active));
            let reads: Rc<RefCell<Vec<(Option<String>, usize)>>> = Rc::default();
            let list = reads.clone();
            let (adapter, _) = scripted(options(&dir), move |cmd, omp| match kind(cmd) {
                "get_entries" => {
                    let since = cmd.str_prop("since").map(str::to_owned);
                    if since.is_some() && mode == "stale" {
                        list.borrow_mut().push((since, 0));
                        omp.fail(cmd, "unknown cursor", Some("unknown_since"));
                        return true;
                    }
                    let entries = tree.entries.borrow();
                    let skip = match &since {
                        Some(since) if mode == "delta" => entries.iter().position(|entry| entry["id"] == since.as_str()).unwrap() + 1,
                        _ => 0,
                    };
                    list.borrow_mut().push((since, entries.len() - skip));
                    omp.reply(cmd, json!({ "entries": entries[skip..], "leafId": *tree.leaf.borrow() }));
                    true
                }
                "prompt" => {
                    omp.reply(cmd, json!({ "agentInvoked": true }));
                    let user = json!({ "role": "user", "content": "Synthetic main", "timestamp": 1000 });
                    let assistant = json!({ "role": "assistant", "content": "Answer" });
                    tree.push("main", Some(&active), &user);
                    tree.push("answer", Some("main"), &assistant);
                    tree.go("answer");
                    omp.send(json!({ "type": "agent_start" }));
                    omp.send(json!({ "type": "message_start", "messageId": "user-event", "message": user }));
                    omp.send(json!({ "type": "message_end", "messageId": "answer-event", "message": assistant }));
                    omp.finish(cmd, true);
                    true
                }
                _ => false,
            });
            let events = Events::default();
            let input = UserMessageInput { on_engine_event: Some(events.sink()), ..message("Synthetic main") };
            assert_eq!(adapter.send_user_message("history-range", input).await.unwrap().text, "Answer");
            let anchors = events.of("history_anchor");
            assert_eq!((&anchors[0]["anchor"]["inputId"], &anchors[0]["anchor"]["data"]), (&json!("main"), &json!({ "forkLeafId": "answer" })));
            let mut expected = vec![(None, count + 1)];
            let rows = match mode {
                "delta" => 2,
                "legacy" => count + 3,
                _ => 0,
            };
            expected.push((Some("inactive-sibling".to_owned()), rows));
            if mode == "stale" {
                expected.push((None, count + 3));
            }
            assert_eq!(*reads.borrow(), expected, "{count} {mode}");
            adapter.destroy().await.unwrap();
        });
    }
}

#[test]
fn attributes_a_history_anchor_only_with_exact_native_evidence() {
    for (scenario, input_id) in [
        ("normal reply", Some("main")),
        ("no optional native message id", Some("main")),
        ("fast reply", Some("main")),
        ("same-text steer", Some("main")),
        ("same-text same-timestamp steer", None),
        ("an identical inactive sibling", Some("main")),
        ("ambiguous native entries", None),
        ("ambiguous user events", None),
        ("only an earlier matching entry", None),
        ("native branch changed onto an old descendant", None),
        ("only a matching sibling entry", None),
        ("broken ancestry", None),
        ("no user event", None),
    ] {
        run(async {
            let dir = TempDir::new();
            let text = "Synthetic input";
            let user = json!({ "role": "user", "timestamp": 1000, "content": text });
            let assistant = json!({ "role": "assistant", "content": "Done" });
            let tree = Tree::new(Vec::new(), None);
            tree.push("earlier", None, &user);
            tree.push("previous", Some("earlier"), &assistant);
            if scenario == "native branch changed onto an old descendant" {
                tree.push("old_descendant", Some("previous"), &assistant);
            }
            tree.go("previous");
            let prompted = Rc::new(Cell::new(false));
            let ready = prompted.clone();
            // The original's process answers in the next event loop turn; here
            // the test says when, so that the steer comes first.
            let finish: Rc<RefCell<Option<Box<dyn FnOnce()>>>> = Rc::default();
            let end = finish.clone();
            let (adapter, _) = scripted(options(&dir), move |cmd, omp| match kind(cmd) {
                "get_entries" => {
                    omp.reply(cmd, tree.data());
                    true
                }
                "steer" => {
                    omp.reply_empty(cmd);
                    let steer = if scenario == "same-text same-timestamp steer" { user.clone() } else { with(user.clone(), json!({ "timestamp": 1001 })) };
                    tree.append("steer", &steer);
                    omp.send(json!({ "type": "message_start", "messageId": "stream_steer", "message": steer }));
                    true
                }
                "prompt" => {
                    omp.reply_empty(cmd);
                    omp.send(json!({ "type": "agent_start" }));
                    let leaf = tree.leaf.borrow().clone();
                    if matches!(scenario, "only a matching sibling entry" | "an identical inactive sibling") {
                        tree.push("sibling", leaf.as_deref(), &user);
                    }
                    if scenario == "native branch changed onto an old descendant" {
                        tree.go("old_descendant");
                    }
                    if scenario == "only an earlier matching entry" {
                        tree.go("earlier");
                    } else if scenario != "only a matching sibling entry" {
                        tree.append("main", &user);
                    }
                    if scenario != "no user event" {
                        let mut event = json!({ "type": "message_start", "messageId": "stream_main", "message": user });
                        if scenario == "no optional native message id" {
                            event.as_object_mut().unwrap().remove("messageId");
                        }
                        omp.send(event);
                    }
                    if scenario == "fast reply" {
                        tree.append("early_assistant", &assistant);
                    }
                    if scenario == "ambiguous native entries" {
                        tree.append("duplicate", &user);
                    }
                    if scenario == "ambiguous user events" {
                        omp.send(json!({ "type": "message_start", "messageId": "stream_duplicate", "message": user }));
                    }
                    if scenario == "broken ancestry" {
                        tree.go("missing");
                    }
                    let (cmd, omp, tree, assistant) = (cmd.clone(), omp.clone(), tree.clone(), assistant.clone());
                    *end.borrow_mut() = Some(Box::new(move || {
                        tree.append("answer", &assistant);
                        omp.send(json!({ "type": "message_end", "messageId": "stream_answer", "message": assistant }));
                        omp.finish(&cmd, true);
                    }));
                    ready.set(true);
                    true
                }
                _ => false,
            });
            let events = Events::default();
            let turn = send(&adapter, "history-fixture", UserMessageInput { on_engine_event: Some(events.sink()), ..message(text) });
            until("the prompt", || prompted.get()).await;
            if scenario.ends_with("steer") {
                until("the started run", || adapter.supports_session_steering("history-fixture") == Some(true)).await;
                assert!(adapter.steer_active_turn("history-fixture", steer(text)).await.unwrap());
            }
            finish.take().unwrap()();
            assert_eq!(turn.await.unwrap().text, "Done");
            let anchors = events.of("history_anchor");
            let expected: Vec<Value> = input_id
                .map(|input_id| {
                    json!({ "type": "history_anchor", "anchor": {
                        "sessionId": "history-fixture", "inputId": input_id, "fork": true, "rewind": true,
                        "forkBoundary": "after-turn", "data": { "forkLeafId": "answer" },
                    } })
                })
                .into_iter()
                .collect();
            assert_eq!(anchors, expected, "{scenario}");
            adapter.destroy().await.unwrap();
        });
    }
}

type Receipts = Rc<RefCell<Vec<(usize, Value, Option<bool>)>>>;

fn steer_with_receipt(text: &str, index: usize, receipts: &Receipts) -> SteerInput {
    let receipts = receipts.clone();
    SteerInput {
        on_outcome: Some(Rc::new(move |outcome, live| receipts.borrow_mut().push((index, serde_json::to_value(outcome).unwrap(), live)))),
        ..steer(text)
    }
}

fn applied() -> Value {
    json!({ "status": "applied", "via": "fold" })
}

fn not_started() -> Value {
    json!({ "status": "dropped", "reason": "not_started" })
}

#[test]
fn requires_fresh_steering_transcript_evidence() {
    for (scenario, outcomes) in [
        ("matching older history", &[false][..]),
        ("matching main prompt only", &[false]),
        ("one new active-branch entry", &[true]),
        ("one new entry for two steers", &[true, false]),
        ("one live adoption also in history", &[true, false]),
        ("delayed main prompt event", &[false]),
        ("late main event and distinct durable steering", &[true]),
        ("replayed live event", &[true, false]),
        ("distinct live event with the main prompt text", &[true]),
        ("an entry on another branch", &[false]),
        ("no pre-turn boundary", &[false]),
    ] {
        run(async {
            let dir = TempDir::new();
            let steer_text = "Keep the current plan";
            let late_main = matches!(scenario, "delayed main prompt event" | "late main event and distinct durable steering");
            let distinct_live = scenario == "distinct live event with the main prompt text";
            let same_as_prompt = scenario == "matching main prompt only" || late_main || distinct_live;
            let prompt_text = if same_as_prompt { steer_text } else { "Review the record" };
            let tree = Tree::new(Vec::new(), None);
            tree.push("earlier", None, &json!({ "role": "user", "content": steer_text }));
            tree.push("boundary", Some("earlier"), &json!({ "role": "assistant", "content": "Past answer" }));
            tree.go("boundary");
            let prompt: Rc<RefCell<Option<(Value, FakeOmp)>>> = Rc::default();
            let (current, history) = (prompt.clone(), tree.clone());
            let (adapter, _) = scripted(options(&dir), move |cmd, omp| match kind(cmd) {
                "get_entries" => {
                    let unknown = scenario == "no pre-turn boundary" && current.borrow().is_none();
                    omp.reply(cmd, if unknown { json!({}) } else { history.data() });
                    true
                }
                "prompt" => {
                    omp.reply_empty(cmd);
                    omp.send(json!({ "type": "agent_start" }));
                    let main = json!({ "role": "user", "content": prompt_text, "timestamp": 1000 });
                    history.append("main", &main);
                    if distinct_live {
                        omp.send(json!({ "type": "message_start", "messageId": "native-main", "message": main }));
                    }
                    *current.borrow_mut() = Some((cmd.clone(), omp.clone()));
                    true
                }
                "steer" => {
                    if late_main {
                        let last = history.entries.borrow().last().unwrap()["message"].clone();
                        omp.send(json!({ "type": "message_start", "messageId": "native-main", "message": last }));
                    }
                    if distinct_live
                        || matches!(scenario, "one live adoption also in history" | "replayed live event" | "late main event and distinct durable steering")
                    {
                        let message = json!({ "role": "user", "content": steer_text, "timestamp": 2000 });
                        let first = history.leaf.borrow().as_deref() == Some("main");
                        if first {
                            history.append("live-steer", &message);
                        }
                        if first || scenario == "replayed live event" {
                            omp.send(json!({ "type": "message_start", "messageId": "live-steer", "message": message }));
                        }
                    }
                    omp.reply_empty(cmd);
                    true
                }
                _ => false,
            });
            let turn = send(&adapter, "steer-transcript", message(prompt_text));
            until("the prompt", || prompt.borrow().is_some() && adapter.supports_session_steering("steer-transcript") == Some(true)).await;
            let receipts = Receipts::default();
            for index in 0..outcomes.len() {
                assert!(adapter.steer_active_turn("steer-transcript", steer_with_receipt(steer_text, index, &receipts)).await.unwrap());
            }
            if distinct_live {
                assert_eq!(receipts.borrow()[0].1, applied());
            }
            if late_main {
                assert!(receipts.borrow().is_empty(), "{scenario}");
            }
            let user = json!({ "role": "user", "content": steer_text });
            match scenario {
                "one new active-branch entry" | "one new entry for two steers" | "no pre-turn boundary" => tree.append("new-steer", &user),
                "an entry on another branch" => {
                    tree.go("earlier");
                    tree.append("other-branch-steer", &user);
                }
                _ => {}
            }
            let answer = json!({ "role": "assistant", "content": "Done" });
            tree.append("answer", &answer);
            let (cmd, omp) = prompt.borrow().clone().unwrap();
            omp.send(json!({ "type": "message_end", "message": answer }));
            omp.finish(&cmd, true);
            assert_eq!(turn.await.unwrap().text, "Done");
            let got: Vec<(usize, Value)> = receipts.borrow().iter().map(|(index, outcome, _)| (*index, outcome.clone())).collect();
            let expected: Vec<(usize, Value)> = outcomes.iter().map(|fresh| if *fresh { applied() } else { not_started() }).enumerate().collect();
            assert_eq!(got, expected, "{scenario}");
            adapter.destroy().await.unwrap();
        });
    }
}

#[test]
fn an_anchored_fork_keeps_the_reply_moves_the_file_and_survives_a_restart() {
    run(async {
        let dir = TempDir::new();
        dir.write(
            "native-home/.omp/agent/sessions/proj/2026-01-01_native-1.jsonl",
            format!(
                "{}\n{}\n",
                json!({ "type": "session", "id": "native-1", "cwd": dir.text() }),
                json!({ "type": "session_info", "name": "Native Omp Chat" })
            ),
        );
        let source = dir.write("omp/sessions/conv-src/main.jsonl", format!("{}\n", json!({ "type": "session", "id": "src-1", "cwd": dir.text() })));
        let raw_fork = dir.path("omp/sessions/conv-src/fork-created-in-src.jsonl");
        let entries = json!([
            { "id": "u_1", "parentId": null, "type": "message", "message": { "role": "user", "content": "First" } },
            { "id": "a_1", "parentId": "u_1", "type": "message", "message": { "role": "assistant", "content": [{ "type": "text", "text": "Reply 1" }] } },
            { "id": "u_2", "parentId": "a_1", "type": "message", "message": { "role": "user", "content": "Second" } },
            { "id": "a_2", "parentId": "u_2", "type": "message", "message": { "role": "assistant", "content": [{ "type": "text", "text": "Reply 2" }] } },
        ]);
        let (forked_at, opened): (Rc<RefCell<Option<String>>>, Rc<RefCell<Vec<String>>>) = Default::default();
        let make = || {
            let (forked_at, opened, entries, raw_fork, cwd) = (forked_at.clone(), opened.clone(), entries.clone(), raw_fork.clone(), dir.text());
            let active = RefCell::new(source.clone());
            let mut options = options(&dir);
            options.child_env.set("HOME", dir.path("native-home"));
            scripted(options, move |cmd, omp| {
                let data = match kind(cmd) {
                    "open_session" => {
                        opened.borrow_mut().push(text(cmd, "sessionDir").into());
                        json!({ "cancelled": false, "resumed": true, "sessionId": "s", "sessionFile": *active.borrow() })
                    }
                    "switch_session" => {
                        *active.borrow_mut() = text(cmd, "sessionPath").into();
                        opened.borrow_mut().push(active.borrow().clone());
                        json!({ "cancelled": false })
                    }
                    "get_state" => with(default_state(), json!({ "sessionFile": *active.borrow() })),
                    "get_entries" => json!({ "entries": entries, "leafId": "a_2" }),
                    "get_session_stats" => json!({ "contextUsage": { "tokens": 2400, "contextWindow": 200000, "percent": 1.2 } }),
                    "fork" => {
                        *forked_at.borrow_mut() = cmd.str_prop("entryId").map(str::to_owned);
                        std::fs::write(&raw_fork, format!("{}\n", json!({ "type": "session", "id": "fork-1", "cwd": cwd }))).unwrap();
                        active.borrow_mut().clone_from(&raw_fork);
                        json!({ "cancelled": false })
                    }
                    "prompt" => {
                        omp.reply_empty(cmd);
                        omp.answer("Reply 2");
                        omp.finish(cmd, true);
                        omp.send(json!({ "type": "session_settled" }));
                        return true;
                    }
                    _ => return false,
                };
                omp.reply(cmd, data);
                true
            })
            .0
        };
        let first = make();
        first.send_user_message("conv-src", message("Second")).await.unwrap();
        let anchor = HistoryAnchor {
            session_id: "conv-src".into(),
            input_id: "u_1".into(),
            rewind: true,
            fork: true,
            fork_boundary: Some(HistoryBoundary::AfterTurn),
            data: None,
        };
        let HistoryResult::Applied { session_id: fork, .. } =
            first.fork_history("conv-src", HistoryChange { anchor: Some(anchor), ..Default::default() }).await.unwrap()
        else {
            panic!("the fork was not applied")
        };
        // The assistant's leaf, not the user's entry.
        assert_eq!(forked_at.borrow().as_deref(), Some("a_1"));
        first.destroy().await.unwrap();

        // After a "restart" a passive look starts nothing, everything else finds the saved files.
        let second = make();
        assert_eq!(second.get_context_usage("conv-src", None, true).await.unwrap(), None);
        assert_eq!(second.get_history_state(&fork, HistoryStateInput::default()).await.unwrap().head.as_deref(), Some("a_2"));
        assert!(opened.borrow().iter().any(|path| path.contains(&fork) && !path.contains("conv-src")), "{:?}", opened.borrow());
        assert_eq!(
            second.get_context_usage("conv-src", None, false).await.unwrap(),
            Some(ContextUsage { pressure_tokens: Some(2400), context_window: Some(200_000), ..Default::default() })
        );
        let sessions = second.list_external_sessions(None, None).await.unwrap();
        assert!(sessions.iter().any(|session| session.session_id == "native-1" && session.title.as_deref() == Some("Native Omp Chat")), "{sessions:?}");
        second.destroy().await.unwrap();
    });
}

#[test]
fn a_failed_return_from_a_fork_evicts_the_worker_and_never_corrupts_the_source_session() {
    run(async {
        let dir = TempDir::new();
        let source = dir.write("omp/sessions/conv-fork-fail/main.jsonl", format!("{}\n", json!({ "type": "session", "id": "src", "cwd": dir.text() })));
        let fork_file = dir.path("omp/sessions/conv-fork-fail/fork-1.jsonl");
        let (mode, reply_lost) = (Rc::new(Cell::new("ok")), Rc::new(Cell::new(false)));
        let switched: Rc<RefCell<Vec<String>>> = Rc::default();
        let (switch_mode, lost, targets, main, fork, cwd) = (mode.clone(), reply_lost.clone(), switched.clone(), source.clone(), fork_file.clone(), dir.text());
        let (spawn, kill, spawned) = spawner(move |_| {
            let (switch_mode, lost, targets, fork, cwd) = (switch_mode.clone(), lost.clone(), targets.clone(), fork.clone(), cwd.clone());
            let active = RefCell::new(main.clone());
            let fake = FakeOmp::new(move |cmd, omp| match kind(cmd) {
                "open_session" => omp.reply(cmd, json!({ "cancelled": false, "resumed": true, "sessionId": "src", "sessionFile": *active.borrow() })),
                "switch_session" => {
                    targets.borrow_mut().push(text(cmd, "sessionPath").into());
                    match switch_mode.get() {
                        "reject" => return omp.fail(cmd, "source session file locked", Some("io_error")),
                        "cancel" => return omp.reply(cmd, json!({ "cancelled": true })),
                        // Claims success and stays on the fork.
                        "mismatch" => {}
                        _ => *active.borrow_mut() = text(cmd, "sessionPath").into(),
                    }
                    omp.reply(cmd, json!({ "cancelled": false }));
                }
                "get_state" => omp.reply(cmd, with(default_state(), json!({ "sessionFile": *active.borrow() }))),
                "get_entries" => omp.reply(
                    cmd,
                    json!({ "entries": [{ "id": "u1", "parentId": null, "type": "message", "message": { "role": "user", "content": "hi" } }], "leafId": "u1" }),
                ),
                "fork" => {
                    std::fs::write(&fork, format!("{}\n", json!({ "type": "session", "id": "fork", "cwd": cwd }))).unwrap();
                    active.borrow_mut().clone_from(&fork);
                    if lost.get() { omp.fail(cmd, "fork reply lost", Some("timeout")) } else { omp.reply(cmd, json!({ "cancelled": false })) }
                }
                "prompt" => {
                    omp.reply_empty(cmd);
                    omp.answer(&format!("active:{}", active.borrow().rsplit(std::path::MAIN_SEPARATOR).next().unwrap()));
                    omp.finish(cmd, true);
                    omp.send(json!({ "type": "session_settled" }));
                }
                _ => answer_default(cmd, omp),
            });
            fake.ready();
            fake
        });
        let adapter = tb_engine_omp::omp_rpc_adapter::OmpRpcAdapter::new(OmpRpcAdapterOptions {
            spawn_fn: Some(spawn),
            kill_process_tree_fn: Some(kill),
            ..options(&dir)
        });
        let turn = async |text: &str| adapter.send_user_message("conv-fork-fail", message(text)).await.unwrap().text;
        let fork = async |part: &str| match adapter.fork_history("conv-fork-fail", HistoryChange::default()).await.unwrap() {
            HistoryResult::Unknown { detail, candidate_session_id } => {
                assert!(detail.as_deref().unwrap_or_default().contains(part), "{detail:?}");
                candidate_session_id
            }
            other => panic!("{other:?}"),
        };
        assert_eq!((turn("turn 1").await.as_str(), spawned.count()), ("active:main.jsonl", 1));

        // 1. The way back is refused: the outcome is unknown and the worker is gone.
        mode.set("reject");
        assert!(fork("source session file locked").await.unwrap().starts_with("omp_"));
        assert!(spawned.get(0).killed());
        // The next turn starts a new process on main.jsonl.
        mode.set("ok");
        assert_eq!((turn("turn 2").await.as_str(), spawned.count()), ("active:main.jsonl", 2));
        assert_eq!(switched.borrow().last(), Some(&source));

        // 2. The way back is cancelled.
        mode.set("cancel");
        fork("cancelled switching back").await;
        assert!(spawned.get(1).killed());

        // 3. The way back succeeds, but the process still is on the fork.
        mode.set("ok");
        turn("turn 3").await;
        assert_eq!(spawned.count(), 3);
        mode.set("mismatch");
        fork("remained on the forked session").await;
        assert!(spawned.get(2).killed());

        // A lost answer can leave the worker on the fork even without a receipt.
        mode.set("ok");
        turn("turn 4").await;
        reply_lost.set(true);
        fork("").await;
        assert!(spawned.get(3).killed());
        assert_eq!(turn("turn 5").await, "active:main.jsonl");
        adapter.destroy().await.unwrap();
    });
}

fn user_text(text: &str, timestamp: u32) -> Value {
    json!({ "role": "user", "content": [{ "type": "text", "text": text }], "timestamp": timestamp })
}

#[test]
fn ignores_old_entries_that_match_a_dropped_steer_and_scopes_the_last_message_to_its_segment() {
    run(async {
        let dir = TempDir::new();
        let tree = Tree::new(Vec::new(), None);
        tree.append("hist-u1", &user_text("Focus on tests", 1000));
        tree.append("hist-a1", &json!({ "role": "assistant", "content": [{ "type": "text", "text": "Old turn reply" }], "timestamp": 1001 }));
        let session_file = dir.path("sess.jsonl");
        let prompts: Rc<RefCell<Vec<Value>>> = Rc::default();
        let (list, history) = (prompts.clone(), tree.clone());
        let options = OmpRpcAdapterOptions { config_path: Some(dir.config(json!({ "engine": "omp" }))), ..options(&dir) };
        let (adapter, spawned) = scripted(options, move |cmd, omp| match kind(cmd) {
            "get_state" => {
                omp.reply(cmd, with(default_state(), json!({ "sessionFile": session_file })));
                true
            }
            "get_entries" => {
                omp.reply(cmd, history.data());
                true
            }
            "steer" => {
                omp.reply_empty(cmd);
                true
            }
            "prompt" => {
                omp.reply_empty(cmd);
                omp.send(json!({ "type": "agent_start" }));
                let turn = list.borrow().len() + 1;
                let (id, user) = (format!("u-{turn}"), user_text(text(cmd, "message"), 2000 + turn as u32 * 10));
                history.append(&id, &user);
                omp.send(json!({ "type": "message_start", "messageId": id, "message": user }));
                let delta = |text: &str| json!({ "type": "message_update", "assistantMessageEvent": { "type": "text_delta", "delta": text } });
                if turn == 1 {
                    omp.send(delta("Original turn output"));
                } else {
                    omp.send(delta("Status"));
                    omp.answer("Status");
                }
                list.borrow_mut().push(cmd.clone());
                true
            }
            _ => false,
        });
        // The old branch already has "Focus on tests", but this turn does not take the steer.
        let receipts = Receipts::default();
        let turn = send(&adapter, "conv-r3", message("Run check"));
        until("the first prompt", || prompts.borrow().len() == 1).await;
        assert!(adapter.steer_active_turn("conv-r3", steer_with_receipt("Focus on tests", 0, &receipts)).await.unwrap());
        let reply = |text: &str| json!({ "role": "assistant", "content": [{ "type": "text", "text": text }], "stopReason": "stop" });
        let omp = spawned.last();
        tree.append("a-1", &reply("Original turn output"));
        omp.answer("Original turn output");
        omp.finish(&prompts.borrow()[0], true);
        omp.send(json!({ "type": "session_settled" }));
        let result = turn.await.unwrap();
        assert_eq!((&*result.text, result.segment), ("Original turn output", false));
        assert_eq!(*receipts.borrow(), [(0, not_started(), Some(false))]);

        // A steer taken in this turn, then only a message_end that repeats the heading.
        let receipts = Receipts::default();
        let turn = send(&adapter, "conv-r3", message("Check status"));
        until("the second prompt", || prompts.borrow().len() == 2).await;
        assert!(adapter.steer_active_turn("conv-r3", steer_with_receipt("Include details", 0, &receipts)).await.unwrap());
        let taken = user_text("Include details", 2025);
        tree.append("u-steer-2", &taken);
        omp.send(json!({ "type": "message_start", "messageId": "u-steer-2", "message": taken }));
        omp.answer("Status\nEverything is ready.");
        tree.append("a-2", &reply("Status\nEverything is ready."));
        omp.finish(&prompts.borrow()[1], true);
        omp.send(json!({ "type": "session_settled" }));
        let result = turn.await.unwrap();
        assert_eq!(*receipts.borrow(), [(0, applied(), Some(true))]);
        assert_eq!((&*result.text, result.segment), ("Status\nEverything is ready.", true));
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn a_native_question_splits_the_turn_so_that_repeated_headings_survive() {
    run(async {
        let dir = TempDir::new();
        let prompt: Rc<RefCell<Option<Value>>> = Rc::default();
        let (adapter, _) = scripted(options(&dir), move |cmd, omp| match kind(cmd) {
            "prompt" => {
                *prompt.borrow_mut() = Some(cmd.clone());
                omp.reply_empty(cmd);
                omp.send(json!({ "type": "agent_start" }));
                omp.send(json!({ "type": "message_update", "assistantMessageEvent": { "type": "text_delta", "delta": "Status" } }));
                omp.send(json!({ "type": "message_end", "messageId": "a-pre-ask", "message": { "role": "assistant", "content": [{ "type": "text", "text": "Status" }], "stopReason": "toolUse" } }));
                omp.send(json!({ "type": "extension_ui_request", "id": "ui-ask-1", "method": "ask", "questions": [{ "id": "q1", "header": "Confirm", "question": "Proceed?", "options": [{ "label": "Ready" }, { "label": "Wait" }] }] }));
                true
            }
            "extension_ui_response" => {
                omp.answer("Status\nEverything is ready.");
                omp.finish(prompt.borrow().as_ref().unwrap(), true);
                omp.send(json!({ "type": "session_settled" }));
                true
            }
            _ => false,
        });
        let input = UserMessageInput {
            on_approval_request: Some(approvals(|_| allow(Some(json!({ "answers": { "Proceed?": "Ready" } }))))),
            on_engine_event: Some(Events::default().sink()),
            ..message("Check and ask")
        };
        let result = adapter.send_user_message("conv-ask-r4", input).await.unwrap();
        assert_eq!((&*result.text, result.segment), ("Status\nEverything is ready.", true));
        adapter.destroy().await.unwrap();
    });
}
