//! `pi-rpc-adapter.test.ts`, "input during a run": input typed while a run
//! streams, against what Pi 1.5.2 does natively (lab probes o01-o03): `!`/`!!`
//! run in Pi's shell at once; steer refuses a registered extension command;
//! steer expands templates and skills; a steer that arrives after the last
//! reply is parked and would otherwise be delivered into the next, unrelated run.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::errors::STEERING_REJECTED;
use tb_engine_api::{AdapterResponse, ApprovalDecision, EngineAdapter, EngineStreamEvent, Locale};
use tb_engine_pi::pi_native_types::{PI_NATIVE_REJECTED, PiNativeEvent, PiQueue};
use tb_js::{AbortController, Deferred, JsError, Promise, json};

use crate::common::*;

/// A turn whose run goes on until `gate` opens.
struct Live {
    r: Rig,
    id: String,
    input: Message,
    turn: Promise<AdapterResponse>,
    gate: Deferred<()>,
    pi: Pi,
}

async fn live_with(setup: impl FnOnce(Script) -> Setup, input: Message, reply: &'static str) -> Live {
    let gate = Deferred::new();
    let r = setup(script().held(&gate, reply)).rig().await;
    let id = r.session().await;
    let turn = r.send(&id, &input);
    r.running().await;
    let pi = r.pi();
    Live { r, id, input, turn, gate, pi }
}

async fn live() -> Live {
    live_with(Setup::pi, message("long"), "done").await
}

impl Live {
    async fn steer(&self, text: &str) -> bool {
        self.r.steer(&self.id, text).await.unwrap()
    }

    async fn rejects(&self, text: &str) -> String {
        reason(&refused(self.r.steer_with(&self.id, text, true).await))
    }

    async fn end(&self) -> AdapterResponse {
        self.gate.resolve(());
        self.turn.clone().await.unwrap()
    }
}

fn reason(error: &JsError) -> String {
    assert!(error.is(STEERING_REJECTED), "{error}");
    error.get_str("reason").unwrap()
}

fn has(texts: &[String], parts: &[&str]) -> bool {
    texts.iter().any(|text| parts.iter().all(|part| text.contains(part)))
}

#[test]
fn runs_a_typed_shell_command_at_once_instead_of_steering_the_model_with_it() {
    for (text, command, excluded) in [("!echo hi", "echo hi", false), ("  !!pwd  ", "pwd", true)] {
        run(async {
            let t = live().await;
            assert!(t.r.steer_with(&t.id, text, true).await.unwrap());
            wait_for(|| !t.pi.sent("bash").is_empty()).await;
            assert!(t.pi.sent("steer").is_empty());
            let bash = t.pi.sent("bash");
            assert_eq!(bash.len(), 1);
            assert_eq!((&bash[0]["command"], bash[0]["excludeFromContext"] == true), (&json!(command), excluded));
            t.end().await;
            let events = t.input.events.borrow();
            let output = events.iter().position(|event| event["type"] == "assistant_text" && event["text"].as_str().unwrap().contains("out")).unwrap();
            assert!(events.iter().position(|event| event["type"] == "result").unwrap() > output);
        });
    }
}

#[test]
fn asks_in_normal_mode_for_every_shell_command_answers_before_the_owner_decides_and_runs_it_once_inside_the_same_turn() {
    run(async {
        let (asked, decision): (Rc<RefCell<Vec<String>>>, _) = (Rc::default(), Deferred::new());
        let (sink, decided) = (asked.clone(), decision.promise());
        let input = message("long").asks_later(move |request| {
            sink.borrow_mut().push(format!("{}:{}", request.tool_name, request.tool_input));
            Box::pin(decided.clone())
        });
        let t = live_with(|script| Setup::pi(script).config(normal()), input, "done").await;
        // Admitted once the card is up: the Hub's steer call must not wait for a person.
        assert!(t.r.steer_with(&t.id, "!rm -rf build", true).await.unwrap());
        wait_for(|| !asked.borrow().is_empty()).await;
        assert_eq!(*asked.borrow(), ["bash:{\"command\":\"rm -rf build\"}"]);
        assert!(t.pi.sent("bash").is_empty());
        // The run finishes while the owner is still deciding; the turn waits for the command it accepted.
        t.gate.resolve(());
        pause(30).await;
        assert!(!t.turn.is_settled());
        decision.resolve(allow_session());
        assert_eq!(t.turn.clone().await.unwrap().text, "done");
        assert_eq!(field(&t.pi, "bash", "command"), ["rm -rf build"]);
        assert!(has(&t.input.texts(), &["out"]));
        // A session-scope answer is not a standing grant for typed shell commands.
        let (again, asked) = message("!rm -rf build").asks(|_| ApprovalDecision::Deny);
        t.r.send(&t.id, &again).await.unwrap();
        assert_eq!(asked.tools(), ["bash"]);
        assert_eq!(t.pi.sent("bash").len(), 1);
    });
}

#[test]
fn never_runs_a_shell_command_that_was_denied_could_not_be_asked_or_whose_turn_was_stopped_while_asking() {
    run(async {
        let gated = |script| Setup::pi(script).config(normal());
        let denied = live_with(gated, message("long").asks(|_| ApprovalDecision::Deny).0, "done").await;
        assert!(denied.steer("!touch x").await);
        denied.end().await;
        assert!(denied.pi.sent("bash").is_empty());
        assert!(denied.input.texts().contains(&"Not approved. Nothing was run.".to_owned()));

        let unasked = live_with(gated, message("long"), "done").await;
        assert!(unasked.steer("!touch x").await);
        unasked.end().await;
        assert!(unasked.pi.sent("bash").is_empty());
        assert!(has(&unasked.input.texts(), &["need your approval"]));

        let stop = AbortController::new();
        let stopped = live_with(gated, message("long").stopped_by(&stop).asks_later(|_| Box::pin(std::future::pending())), "done").await;
        assert!(stopped.steer("!touch x").await);
        stop.abort();
        contains(refused(stopped.turn.clone().await).message(), "aborted");
        assert!(stopped.pi.sent("bash").is_empty());
    });
}

#[test]
fn treats_a_bare_exclamation_mark_as_text_as_pis_editor_does() {
    run(async {
        let t = live().await;
        assert!(t.steer("!!").await);
        assert!(t.pi.sent("bash").is_empty());
        assert_eq!(field(&t.pi, "steer", "message"), ["!!"]);
        t.end().await;
    });
}

fn command(name: &str, source: &str) -> serde_json::Value {
    json!({ "name": name, "source": source })
}

#[test]
fn refuses_a_registered_extension_command_before_anything_reaches_pi_so_it_can_run_as_a_turn_of_its_own() {
    run(async {
        let commands = [command("labcmd", "extension"), command("labtpl", "prompt"), command("skill:labskill", "skill")];
        let t = live_with(|script| Setup::pi(script.commands(commands)), message("long"), "done").await;
        assert_eq!(t.rejects("/labcmd now").await, "unsupported");
        assert!(!t.steer("/labcmd now").await);
        assert!(!t.pi.received().iter().any(|command| command["message"].as_str().is_some_and(|text| text.starts_with("/labcmd"))));
        // Templates and skills are steered as typed; Pi expands them itself (o02-A).
        assert!(t.steer(" /labtpl hi ").await);
        assert!(t.steer("/skill:labskill go").await);
        assert_eq!(field(&t.pi, "steer", "message"), ["/labtpl hi", "/skill:labskill go"]);
        t.end().await;
    });
}

#[test]
fn reports_pis_own_refusal_of_a_steer_as_a_definite_rejection_never_as_an_uncertain_delivery() {
    run(async {
        let refuses = |script: Script| {
            Setup::pi(script.on_command(|command, pi| {
                let late = command["type"] == "steer" && command["message"].as_str().unwrap().starts_with("/late");
                if late {
                    pi.fail(command, "Extension command \"/late\" cannot be queued. Use prompt() or execute the command when not streaming.");
                }
                late
            }))
        };
        // The command registered after the adapter looked: Pi refuses it and nothing is queued.
        let t = live_with(refuses, message("long"), "done").await;
        assert_eq!(t.rejects("/late x").await, "not_ready");
        t.end().await;
    });
}

#[test]
fn does_not_steer_once_the_last_reply_ended_without_tools() {
    run(async {
        let gate = Deferred::new();
        let ended = gate.promise();
        let r = Setup::pi(script().on_prompt(move |run| {
            run.reply("final answer");
            let ended = ended.clone();
            tb_js::spawn(async move {
                let _ = ended.await;
                run.finish();
            });
        }))
        .rig()
        .await;
        let id = r.session().await;
        let turn = r.send(&id, &message("go"));
        r.running().await;
        // Pi would park the text for the next run.
        assert_eq!(reason(&refused(r.steer_with(&id, "one more thing", true).await)), "not_ready");
        assert!(r.pi().sent("steer").is_empty());
        // A live command still runs: it does not depend on the model reading it.
        assert!(r.steer(&id, "/thinking high").await.unwrap());
        gate.resolve(());
        turn.await.unwrap();
    });
}

fn compactions(t: &Live, status: &str) -> usize {
    t.input.of("context_compaction").iter().filter(|event| event["status"] == status).count()
}

#[test]
fn keeps_pis_post_compaction_continuation_and_its_reply_in_the_original_run() {
    run(async {
        let t = live().await;
        let run = t.pi.active();
        run.reply("first response");
        run.emit(json!({ "type": "agent_end", "messages": [], "willRetry": false }));
        run.emit(json!({ "type": "compaction_start", "reason": "threshold" }));
        wait_for(|| compactions(&t, "started") == 1).await;
        assert!(t.steer("follow up").await);
        assert_eq!(*t.pi.steering.borrow(), ["follow up"]);
        run.emit(json!({ "type": "compaction_end", "reason": "threshold", "result": { "summary": "summary" }, "aborted": false, "willRetry": false }));
        t.pi.steering.borrow_mut().clear();
        run.emit(json!({ "type": "queue_update", "steering": [], "followUp": [] }));
        run.emit(json!({ "type": "agent_start" }));
        contains(&t.end().await.text, "done");
        assert_eq!((t.pi.sent("prompt").len(), t.pi.sent("steer").len(), t.pi.sent("clear_queue").len()), (1, 1, 0));
    });
}

#[test]
fn respects_the_live_pi_compaction_window_after_a_final_reply() {
    for reason in ["threshold", "overflow", "manual"] {
        run(async {
            let t = live().await;
            let run = t.pi.active();
            run.reply("finished before compaction");
            run.emit(json!({ "type": "compaction_start", "reason": reason }));
            wait_for(|| compactions(&t, "started") == 1).await;
            let automatic = reason != "manual";
            assert_eq!(t.steer("during").await, automatic);
            run.emit(json!({ "type": "compaction_end", "reason": reason, "aborted": true, "willRetry": false }));
            wait_for(|| compactions(&t, "failed") == 1).await;
            assert!(!t.steer("too late").await);
            assert_eq!(field(&t.pi, "steer", "message"), if automatic { vec!["during"] } else { vec![] });
            t.end().await;
            // A cancelled compaction need not consume the steer. Never leak it into the next prompt.
            assert!(t.pi.steering.borrow().is_empty());
            assert_eq!(has(&t.input.texts(), &["during", "did not reach the model"]), automatic);
        });
    }
}

#[test]
fn hands_back_a_steer_pi_parked_after_the_run_instead_of_letting_it_reach_the_next_turn() {
    run(async {
        let t = live().await;
        let native = t.r.watch(&t.id);
        assert!(t.steer("also update the changelog").await);
        // The fake leaves the steer queued when the run ends: what Pi 1.5.2 does with one that arrives late (o03).
        t.end().await;
        assert_eq!(t.pi.sent("clear_queue").len(), 1);
        assert!(has(&t.input.texts(), &["also update the changelog", "did not reach the model"]));
        assert!(native.borrow().contains(&PiNativeEvent::EditorText("also update the changelog".into())));
        assert_eq!(t.r.native().get_state(&t.id).await.unwrap().pending, PiQueue::default());
        t.r.say(&t.id, "unrelated").await;
        assert!(t.pi.steering.borrow().is_empty() && t.pi.follow_up.borrow().is_empty());
    });
}

#[test]
fn leaves_a_delivered_steer_alone_and_hands_back_exactly_what_pi_still_holds_expanded_templates_included() {
    run(async {
        let gate = Deferred::new();
        let open = gate.promise();
        let r = Setup::pi(script().on_prompt(move |run| {
            let open = open.clone();
            tb_js::spawn(async move {
                let _ = open.await;
                // Pi took the first steer into the run; the second arrived late and stayed queued, expanded.
                *run.pi.steering.borrow_mut() = vec!["TEMPLATE-EXPANDED hi".into()];
                run.emit(json!({ "type": "queue_update", "steering": ["TEMPLATE-EXPANDED hi"], "followUp": [] }));
                run.answer("done");
            });
        }))
        .rig()
        .await;
        let id = r.session().await;
        let input = message("long");
        let turn = r.send(&id, &input);
        r.running().await;
        assert!(r.steer(&id, "first").await.unwrap());
        assert!(r.steer(&id, "/labtpl hi").await.unwrap());
        gate.resolve(());
        turn.await.unwrap();
        let handed = input.texts().into_iter().find(|text| text.contains("did not reach the model")).unwrap();
        // clear_queue is the authority: the template as Pi expanded it, never a guess from the order of sends.
        contains(&handed, "TEMPLATE-EXPANDED hi");
        lacks(&handed, "first");
    });
}

#[test]
fn trims_typed_input_before_looking_for_a_command_as_pis_editor_does_also_between_runs() {
    run(async {
        let r = Setup::default().rig().await;
        let id = r.session().await;
        r.say(&id, "  !echo hi  ").await;
        assert_eq!(field(&r.pi(), "bash", "command"), ["echo hi"]);
        r.send(&id, &message("  /labtpl hi  ").set(|input| input.turn_instructions = Some("PRIVATE-TURN".into()))).await.unwrap();
        assert_eq!(field(&r.pi(), "prompt", "message"), ["/labtpl hi"]);
    });
}

#[test]
fn lists_the_live_processs_native_commands_through_the_live_handle_and_starts_nothing() {
    run(async {
        let lab = json!({ "name": "labcmd", "description": "lab", "source": "extension" });
        let r = Setup::pi(script().commands([lab, command("tarobird-bridge", "extension"), command("skill:labskill", "skill")])).rig().await;
        let id = r.session().await;
        assert!(r.native().get_live_session(&id).is_none());
        r.say(&id, "hi").await;
        let live = r.native().get_live_session(&id).unwrap();
        let listed = live.list_commands().await.unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!((&listed[0]["name"], &listed[0]["source"], &listed[0]["description"]), (&json!("labcmd"), &json!("extension"), &json!("lab")));
        assert_eq!((&listed[1]["name"], &listed[1]["source"]), (&json!("skill:labskill"), &json!("skill")));
        // The handle belongs to that process: once it is gone, asking fails and nothing is started in its place.
        r.pi().exit(Some(1), None);
        wait_for(|| !live.is_current()).await;
        assert!(refused(live.list_commands().await).is(PI_NATIVE_REJECTED));
        assert_eq!((r.pi().sent("get_commands").len(), r.spawner.count()), (1, 1));
    });
}

#[test]
fn does_not_let_a_command_list_handle_outlive_a_session_replacement() {
    run(async {
        let r = Setup::pi(script().commands([command("labcmd", "extension")])).rig().await;
        let id = r.session().await;
        r.say(&id, "hi").await;
        let live = r.native().get_live_session(&id).unwrap();
        r.say(&id, "/new").await;
        assert!(!live.is_current());
        assert!(refused(live.list_commands().await).is(PI_NATIVE_REJECTED));
        assert_eq!(r.spawner.count(), 1);
    });
}

#[test]
fn hands_back_only_what_pi_still_holds_when_an_input_hook_handled_a_later_steer() {
    run(async {
        let hook = |script: Script| {
            Setup::pi(script.on_command(|command, pi| {
                let handled = command["type"] == "steer" && command["message"] == "B handled";
                if handled {
                    pi.respond(command, json!({ "disposition": "handled" }));
                }
                handled
            }))
        };
        let t = live_with(hook, message("start"), "done").await;
        t.steer("A queued").await;
        t.steer("B handled").await;
        t.end().await;
        contains(&t.input.text(), "A queued");
        lacks(&t.input.text(), "B handled");
    });
}

#[test]
fn says_in_the_final_answer_how_many_additions_were_taken_back_and_never_replays_their_text_there() {
    run(async {
        let t = live_with(Setup::pi, message("start"), "A substantive final answer without a warning.").await;
        t.steer("PENDING ADDITION [send-file:/synthetic/private.txt]\n```file:/synthetic/other.txt\nx\n```").await;
        t.steer("second pending").await;
        let result = t.end().await.text;
        assert!(result.starts_with("A substantive final answer without a warning."));
        contains(&result, "[Pi] 2 additions did not reach the model and were taken back.");
        // The final answer is what the Host renders and acts on: no taken-back text, so no delivery marker, is in it.
        for fragment in ["PENDING ADDITION", "[send-file:", "```file:", "second pending"] {
            lacks(&result, fragment);
        }
        let results: Vec<_> = t.input.of("result").iter().map(|event| event["text"].clone()).collect();
        assert_eq!(results, [result]);
        // The full text stays in the turn's own stream.
        assert!(has(&t.input.texts(), &["PENDING ADDITION [send-file:/synthetic/private.txt]"]));
    });
}

#[test]
fn puts_the_count_note_in_chinese_for_a_chinese_turn_and_alone_when_the_model_wrote_nothing() {
    run(async {
        let gate = Deferred::new();
        let open = gate.promise();
        let r = Setup::pi(script().on_prompt(move |run| {
            let open = open.clone();
            tb_js::spawn(async move {
                let _ = open.await;
                run.finish();
            });
        }))
        .rig()
        .await;
        let id = r.session().await;
        let turn = r.send(&id, &message("start").set(|input| input.locale = Some(Locale::Zh)));
        r.running().await;
        r.steer(&id, "补充一").await.unwrap();
        gate.resolve(());
        assert_eq!(turn.await.unwrap().text, "[Pi] 有 1 条补充没有送达模型，已收回，全文见本轮运行过程，未自动重发。");
    });
}

fn refuses_to_clear(script: Script) -> Setup {
    Setup::pi(script.on_command(|command, pi| {
        let clears = command["type"] == "clear_queue";
        if clears {
            pi.fail(command, "synthetic clear failure");
        }
        clears
    }))
}

#[test]
fn says_in_the_final_answer_when_pi_could_not_confirm_its_queue_at_the_end_of_a_turn() {
    run(async {
        let t = live_with(refuses_to_clear, message("start"), "answer").await;
        t.steer("UNCONFIRMED [send-image:/synthetic/x.png]").await;
        let result = t.end().await.text;
        assert!(result.starts_with("answer\n\n[Pi] Pi did not confirm whether additions from this turn were still pending"), "{result}");
        lacks(&result, "UNCONFIRMED");
        lacks(&result, "[send-image:");
        assert!(t.pi.exited());
    });
}

#[test]
fn hands_back_long_text_in_full_in_the_turns_own_stream() {
    run(async {
        let t = live().await;
        let text = format!("{}RECOVERY-TAIL", "X".repeat(2_200));
        t.steer(&text).await;
        t.end().await;
        contains(&t.input.text(), &text);
    });
}

#[test]
fn clears_a_steer_that_pi_queued_only_after_the_first_clear_of_a_stop() {
    run(async {
        let accept: Rc<RefCell<Option<Box<dyn Fn()>>>> = Rc::default();
        let keep = accept.clone();
        let r = Setup::pi(script().on_prompt(|_| {}).on_command(move |command, pi| {
            if command["type"] != "steer" {
                return false;
            }
            let (pi, command) = (pi.clone(), command.clone());
            *keep.borrow_mut() = Some(Box::new(move || {
                pi.steering.borrow_mut().push(command["message"].as_str().unwrap().into());
                pi.respond(&command, json!({ "disposition": "queued" }));
            }));
            true
        }))
        .rig()
        .await;
        let id = r.session().await;
        let stop = AbortController::new();
        let input = message("start").stopped_by(&stop);
        let turn = r.send(&id, &input);
        r.running().await;
        let steer = r.steer(&id, "LATE STOP INPUT");
        wait_for(|| accept.borrow().is_some()).await;
        stop.abort();
        wait_for(|| !r.pi().sent("clear_queue").is_empty()).await;
        accept.borrow().as_ref().unwrap()();
        let _ = steer.await;
        is_abort(turn.await);
        assert!(r.pi().steering.borrow().is_empty());
        assert!(!r.pi().exited());
        assert!(has(&input.texts(), &["LATE STOP INPUT", "stopped"]));
    });
}

#[test]
fn does_not_reuse_a_process_whose_stop_clear_queue_was_refused() {
    run(async {
        let stop = AbortController::new();
        let t = live_with(refuses_to_clear, message("start").stopped_by(&stop), "never").await;
        t.steer("NOT CLEARED").await;
        stop.abort();
        assert!(t.turn.clone().await.is_err());
        assert!(t.pi.exited());
        // Unconfirmed is never reported as "not delivered", and nothing is sent again.
        assert!(has(&t.input.texts(), &["did not confirm"]));
        assert_eq!(t.pi.sent("steer").len(), 1);
    });
}

#[test]
fn ends_the_process_when_a_stopped_turns_in_flight_steer_never_answers() {
    run(async {
        let stop = AbortController::new();
        let swallows = |script: Script| Setup::pi(script.on_command(|command, _| command["type"] == "steer"));
        let t = live_with(swallows, message("start").stopped_by(&stop), "never").await;
        drop(t.r.steer(&t.id, "NEVER ANSWERED"));
        wait_for(|| !t.pi.sent("steer").is_empty()).await;
        stop.abort();
        assert!(t.turn.clone().await.is_err());
        assert!(t.pi.exited());
    });
}

#[test]
fn does_not_swallow_a_built_in_with_arguments_when_an_extension_of_that_name_exists() {
    run(async {
        let commands = [command("session", "extension"), command("copy", "prompt")];
        let t = live_with(|script| Setup::pi(script.commands(commands)), message("long"), "done").await;
        assert_eq!(t.rejects("/session custom-args").await, "unsupported");
        // A template of a built-in's name with arguments is that template: Pi expands it as a steer.
        assert!(t.steer("/copy notes").await);
        assert_eq!(field(&t.pi, "steer", "message"), ["/copy notes"]);
        // Without arguments it is still the built-in.
        assert!(t.steer("/session").await);
        t.end().await;
        assert!(t.input.texts().iter().any(|text| text.to_lowercase().contains("session") && text != "done"));
    });
}

#[test]
fn clears_and_aborts_the_native_turn_while_a_stopped_queue_notice_is_blocked() {
    run(async {
        let stop = AbortController::new();
        let observed = Rc::new(Cell::new(false));
        let seen = observed.clone();
        let input = message("long").stopped_by(&stop).set(|input| {
            input.on_engine_event = Some(Rc::new(move |event| match event {
                EngineStreamEvent::AssistantText(said) if said.text.contains("queued fixture note") => {
                    seen.set(true);
                    Deferred::new().promise()
                }
                _ => Promise::resolved(()),
            }));
        });
        let t = live_with(Setup::pi, input, "never").await;
        assert!(t.steer("queued fixture note").await);
        stop.abort();
        is_abort(t.turn.clone().await);
        wait_for(|| observed.get()).await;
        assert_eq!(stops(&t.pi), ["clear_queue", "abort", "clear_queue"]);
        assert!(!t.r.adapter.has_pending_native_work());
    });
}

#[test]
fn hands_back_what_was_still_queued_when_the_turn_is_stopped_like_pis_esc() {
    run(async {
        let stop = AbortController::new();
        let t = live_with(Setup::pi, message("long").stopped_by(&stop), "never").await;
        assert!(t.steer("please also update the changelog").await);
        stop.abort();
        is_abort(t.turn.clone().await);
        assert!(has(&t.input.texts(), &["please also update the changelog", "stopped"]));
    });
}
