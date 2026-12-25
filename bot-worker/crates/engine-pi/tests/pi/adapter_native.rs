//! `pi-rpc-adapter.test.ts`: native commands and controls, visible replies and error identity.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::{EngineAdapter, Locale};
use tb_engine_kit::error_classification::classify_failure;
use tb_engine_pi::pi_native_types::{
    PI_NATIVE_BRIDGE_UNAVAILABLE, PI_NATIVE_BUSY, PI_NATIVE_REJECTED, PiModelCost, PiNativeEvent, PiNativeGlobalSetting, PiQueue, PiTreeNavigation,
};
use tb_engine_pi::pi_rpc_client::{PI_RPC_COMMAND, PI_STARTUP, PiCatalogCurrent, PiCatalogSnapshot};
use tb_js::{Deferred, JsError, Value, json};

use crate::common::*;

fn classified(error: &JsError) -> &'static str {
    classify_failure(error).as_str()
}

#[test]
fn answers_terminal_built_ins_itself_and_forwards_session_commands_to_pi() {
    run(async {
        let r = Setup::pi(script().commands([json!({ "name": "skill:review", "source": "skill" })])).rig().await;
        let id = r.session().await;
        contains(&r.say(&id, "/model fakeprov/plain-model").await.text, "plain-model");
        contains(&r.say(&id, "/login").await.text, "pi auth login");
        let pi = r.pi();
        assert!(pi.sent("prompt").is_empty());
        assert_eq!(pi.sent("set_model").len(), 1);
        r.say(&id, "/skill:review src").await;
        assert_eq!(field(&pi, "prompt", "message"), ["/skill:review src"]);
    });
}

#[test]
fn asks_before_a_user_shell_command_in_normal_mode_and_runs_it_directly_in_full_access() {
    run(async {
        let gated = Setup::default().config(normal()).rig().await;
        let id = gated.session().await;
        let (list, asked) = message("!ls -la").asks(|_| allow());
        let reply = gated.send(&id, &list).await.unwrap();
        assert_eq!(asked.tools(), ["bash"]);
        assert_eq!(field(&gated.pi(), "bash", "command"), ["ls -la"]);
        contains(&reply.text, "out");
        gated.say(&id, "!rm x").await;
        assert_eq!(gated.pi().sent("bash").len(), 1);

        let open = Setup::default().rig().await;
        let id = open.session().await;
        open.say(&id, "!!pwd").await;
        let bash = open.pi().sent("bash")[0].clone();
        assert_eq!((&bash["command"], &bash["excludeFromContext"]), (&json!("pwd"), &json!(true)));
    });
}

#[test]
fn rekeys_the_live_process_when_a_fork_replaces_the_session_and_carries_the_applied_default_along() {
    run(async {
        let r = Setup::default().config(config("fakeprov2/dup-model", "")).rig().await;
        let id = r.session().await;
        r.say(&id, "first").await;
        let pi = r.pi();
        let events = r.watch(&id);
        let native = r.native();
        let entry = native.list_fork_points(&id).await.unwrap()[0].0.clone();
        let forked = native.fork(&id, &entry).await.unwrap();
        assert_eq!((forked.cancelled, forked.text.as_str()), (false, "first"));
        assert_ne!(forked.session_id, id);
        let replaced = PiNativeEvent::SessionReplaced { previous_session_id: id.clone(), session_id: forked.session_id.clone(), reason: "fork" };
        assert!(events.borrow().contains(&replaced));
        assert_eq!(r.say(&forked.session_id, "on the fork").await.session_id.as_ref(), Some(&forked.session_id));
        assert_eq!(r.spawner.count(), 1);
        // The fork inherits the applied Bot default, so the model is not forced again.
        assert_eq!(pi.sent("set_model").len(), 1);
        r.say(&id, "original again").await;
        assert_eq!(r.spawner.count(), 2);

        let cloned = native.clone_session(&forked.session_id).await.unwrap().session_id;
        let fresh = native.new_session(&cloned).await.unwrap().session_id;
        let ids: std::collections::HashSet<_> = [id, forked.session_id, cloned, fresh.clone()].into();
        assert_eq!(ids.len(), 4);
        contains(refused(native.fork(&fresh, "missing").await).message(), "Invalid entry ID");
    });
}

#[test]
fn reports_the_replaced_session_id_through_a_typed_fork() {
    run(async {
        let r = Setup::default().rig().await;
        let id = r.session().await;
        r.say(&id, "first").await;
        let input = message("/fork 1");
        let next = r.send(&id, &input).await.unwrap().session_id.unwrap();
        assert_ne!(next, id);
        let told: Vec<_> = input.of("session").iter().map(|event| event["sessionId"].clone()).collect();
        assert_eq!(told, [id, next]);
    });
}

#[test]
fn never_shows_what_the_host_put_before_a_message() {
    run(async {
        let r = Setup::default().rig().await;
        let (id, native) = (r.session().await, r.native());
        r.send(&id, &message("first question").set(|input| input.turn_instructions = Some("Synthetic rule for this turn".into()))).await.unwrap();
        let prompt = field(&r.pi(), "prompt", "message").remove(0);
        let prompt = prompt.as_str().unwrap();
        assert!(prompt.starts_with("<private_bridge_turn_instructions>") && prompt.ends_with("\n\nfirst question"), "{prompt}");
        contains(prompt, "Synthetic rule for this turn");
        let tree = native.get_tree(&id).await.unwrap();
        let user = tree.nodes.iter().find(|node| node.role.as_deref() == Some("user")).unwrap();
        assert_eq!(user.preview, "first question");
        assert_eq!(native.list_fork_points(&id).await.unwrap(), [(user.id.clone(), "first question".to_owned())]);
        let there = PiTreeNavigation { target_id: user.id.clone(), ..PiTreeNavigation::default() };
        assert_eq!(native.navigate_tree(&id, there).await.unwrap().editor_text.as_deref(), Some("first question"));

        let output = r.root.dir("out");
        let (jsonl, html) = (format!("{output}/branch.jsonl"), format!("{output}/session.html"));
        native.export_jsonl(&id, &jsonl).await.unwrap();
        native.export_html(&id, Some(&html)).await.unwrap();
        let branch = std::fs::read_to_string(jsonl).unwrap();
        let sent: Value = serde_json::from_str(branch.lines().nth(1).unwrap()).unwrap();
        assert_eq!((&sent["message"]["role"], &sent["message"]["content"]), (&json!("user"), &json!("first question")));
        let page = std::fs::read_to_string(html).unwrap();
        assert!(page.starts_with("<html><script") && page.ends_with("</script></html>"), "{page}");
        let data = page.split_once("json\">").unwrap().1.split_once('<').unwrap().0;
        let session: Value = serde_json::from_slice(&tb_js::hash::from_base64(data)).unwrap();
        assert_eq!((&session["systemPrompt"], &session["entries"][0]["message"]["content"]), (&json!("Synthetic"), &json!("first question")));
        assert_eq!(native.fork(&id, &user.id).await.unwrap().text, "first question");
    });
}

#[test]
fn navigates_the_tree_in_place_through_the_bridge_and_hands_back_the_user_text() {
    run(async {
        let r = Setup::default().rig().await;
        let id = r.session().await;
        r.say(&id, "first question").await;
        let native = r.native();
        let tree = native.get_tree(&id).await.unwrap();
        let user = tree.nodes.iter().find(|node| node.role.as_deref() == Some("user")).unwrap();
        assert_eq!((user.preview.as_str(), user.kind.as_str()), ("first question", "message"));
        let to = |target: &str| PiTreeNavigation { target_id: target.into(), ..PiTreeNavigation::default() };
        let result = native.navigate_tree(&id, PiTreeNavigation { summarize: true, label: Some("here".into()), ..to(&user.id) }).await.unwrap();
        assert_eq!((result.cancelled, result.editor_text.as_deref()), (false, Some("first question")));
        assert_eq!(*r.bridge().controls.borrow(), [json!({ "op": "navigate", "targetId": user.id, "summarize": true, "label": "here" })]);
        assert!(field(&r.pi(), "prompt", "message").last().unwrap().as_str().unwrap().starts_with("/tarobird-bridge "));
        assert!(refused(native.navigate_tree(&id, to("not-an-entry")).await).is(PI_NATIVE_REJECTED));
        native.reload(&id).await.unwrap();
        native.set_label(&id, &user.id, None).await.unwrap();
        assert_eq!(*r.bridge().controls.borrow().last().unwrap(), json!({ "op": "reload" }));
        assert_eq!(*r.bridge().labels.borrow(), [json!({ "entryId": user.id, "label": null })]);
    });
}

#[test]
fn refuses_bridge_only_and_idle_only_controls_honestly() {
    run(async {
        let bare = Setup { bridge: false, ..Setup::default() }.rig().await;
        let id = bare.session().await;
        bare.say(&id, "x").await;
        assert!(refused(bare.native().reload(&id).await).is(PI_NATIVE_BRIDGE_UNAVAILABLE));
        assert!(refused(bare.native().list_tools(&id).await).is(PI_NATIVE_BRIDGE_UNAVAILABLE));

        let gate = Deferred::new();
        let busy = Setup::pi(script().held(&gate, "ok")).rig().await;
        let id = busy.session().await;
        let turn = busy.send(&id, &message("long"));
        busy.running().await;
        let native = busy.native();
        assert!(refused(native.clone_session(&id).await).is(PI_NATIVE_BUSY));
        assert!(refused(native.compact(&id, None).await).is(PI_NATIVE_BUSY));
        // Switching the model mid-run is native: it applies from the next model call.
        assert_eq!(native.set_model(&id, choice("fakeprov2", "dup-model")).await.unwrap().model.unwrap().provider, "fakeprov2");
        assert_eq!(native.follow_up(&id, "afterwards", vec![]).await.unwrap(), "queued");
        let queued = PiQueue { steering: vec![], follow_up: vec!["afterwards".into()] };
        assert_eq!(native.get_state(&id).await.unwrap().pending, queued);
        assert_eq!(native.clear_queue(&id).await.unwrap(), queued);
        gate.resolve(());
        turn.await.unwrap();
    });
}

#[test]
fn lists_session_commands_without_the_bridges_own_and_passes_global_settings_through() {
    run(async {
        let r = Setup::pi(script().commands([
            json!({ "name": "tarobird-bridge", "source": "extension" }),
            json!({ "name": "mcp", "description": "Manage MCP", "source": "extension" }),
            json!({ "name": "fix", "source": "prompt" }),
            json!({ "name": "skill:x", "source": "skill" }),
        ]))
        .rig()
        .await;
        let id = r.session().await;
        let native = r.native();
        let listed: Vec<String> = native.list_commands(&id).await.unwrap().iter().map(|command| format!("{}:{}", command.source, command.name)).collect();
        assert_eq!(listed, ["extension:mcp", "prompt:fix", "skill:skill:x"]);
        native.set_native_global_setting(&id, PiNativeGlobalSetting::AutoRetry(false)).await.unwrap();
        native.set_native_global_setting(&id, PiNativeGlobalSetting::SteeringMode("all".into())).await.unwrap();
        assert_eq!(field(&r.pi(), "set_auto_retry", "enabled"), [false]);
        assert_eq!(native.get_state(&id).await.unwrap().steering_mode, "all");
        assert!(refused(native.set_session_name(&id, "  ").await).is(PI_NATIVE_REJECTED));
        let stats = native.get_stats(&id).await.unwrap();
        assert_eq!((stats.cost_usd, stats.context.unwrap().context_window), (0.001, 32000.0));
        assert!(std::path::Path::new(&format!("{}/pi/sessions", r.state_dir)).is_dir());
    });
}

#[test]
fn answers_an_extension_command_that_printed_nothing_with_a_visible_line() {
    run(async {
        let r = Setup::pi(script().commands([json!({ "name": "silent", "source": "extension" })]).on_command(|command, pi| {
            let mine = command["type"] == "prompt" && command["message"] == "/silent";
            if mine {
                pi.respond(command, json!({ "disposition": "handled" }));
            }
            mine
        }))
        .rig()
        .await;
        let id = r.session().await;
        // An empty reply would read as a failed turn.
        assert_eq!(r.say(&id, "/silent").await.text, "The command ran and produced no output.");
        let zh = message("/silent").set(|input| input.locale = Some(Locale::Zh));
        assert_eq!(r.send(&id, &zh).await.unwrap().text, "命令已执行，没有输出。");
        // A model run that ends without text is not papered over with that line.
        let quiet = Setup::pi(script().on_prompt(|run| run.answer(""))).rig().await;
        let id = quiet.session().await;
        assert_eq!(quiet.say(&id, "hi").await.text, "");
    });
}

#[test]
fn reports_cost_per_model_from_the_session_entries() {
    run(async {
        let r = Setup::default().rig().await;
        let id = r.session().await;
        r.say(&id, "one").await;
        r.native().set_model(&id, choice("fakeprov2", "dup-model")).await.unwrap();
        r.say(&id, "two").await;
        let cost = |key: &str| PiModelCost { key: key.into(), cost_usd: 0.001, tokens: 140.0 };
        assert_eq!(r.native().get_stats(&id).await.unwrap().cost_by_model, Some(vec![cost("fakeprov/dup-model"), cost("fakeprov2/dup-model")]));
    });
}

fn failing(text: &'static str) -> Script {
    script().on_prompt(move |run| {
        run.reply_with("", &json!({ "stopReason": "error", "errorMessage": text }));
        run.finish();
    })
}

#[test]
fn keeps_the_pi_rpc_type_on_a_provider_failure_so_a_bare_status_is_still_recognised() {
    run(async {
        let r = Setup::pi(failing("429: {\"message\":\"rate limit\"}\n  /synthetic/accounts/someone/pi/trace.log")).rig().await;
        let id = r.session().await;
        let error = r.fails(&id, &message("x")).await;
        assert!(error.is(PI_RPC_COMMAND));
        assert_eq!(error.message(), "429: {\"message\":\"rate limit\"}");
        assert_eq!(classified(&error), "engine-rate-limit");
    });
}

#[test]
fn carries_the_providers_status_and_explanation_of_a_failed_model_request_sanitized() {
    run(async {
        let raw = "OpenAI API error (400): {\"type\":\"invalid_request_error\",\"code\":\"model_not_found\",\"message\":\"The 'gpt-4' model is not supported when using Codex with a ChatGPT account.\"}";
        let r = Setup::pi(failing(raw)).rig().await;
        let id = r.session().await;
        let error = r.fails(&id, &message("x")).await;
        assert!(error.is(PI_RPC_COMMAND));
        let reason = "The 'gpt-4' model is not supported when using Codex with a ChatGPT account.";
        assert_eq!(error.get("provider"), Some(json!({ "status": 400, "code": "model_not_found", "reason": reason })));
        assert_eq!(classified(&error), "engine-request-rejected");
        // A command Pi refused is not a model request: it carries no provider explanation.
        let none = Setup::pi(script().models([])).rig().await;
        let id = none.session().await;
        let error = none.fails(&id, &message("hi")).await;
        assert_eq!((error.get("provider"), error.get_str("kind").as_deref()), (None, Some("no-model")));
        assert!(error.is(PI_RPC_COMMAND) && error.message().starts_with("Pi has no usable model."));
    });
}

#[test]
fn keeps_the_type_on_a_failed_start_with_owner_facing_wording() {
    run(async {
        let broken = Setup::pi(Script { exit_at_start: Some((1, "Error: bad flag\n")), ..script() }).rig().await;
        let id = broken.session().await;
        let error = broken.fails(&id, &message("hi")).await;
        assert!(error.is(PI_STARTUP));
        assert_eq!(error.get_str("reason").as_deref(), Some("exit"));
        assert_eq!(error.message(), "Pi exited during startup: Error: bad flag");
        assert_eq!(classified(&error), "engine-cli");
    });
}

#[test]
fn leaves_no_whitespace_in_the_model_identity_a_settings_error_names() {
    run(async {
        let r = Setup::pi(script().models([model("fakeprov", "dup-model"), text_model("corp gateway", "My Model")])).rig().await;
        let id = r.session().await;
        r.say(&id, "hi").await;
        r.native().set_model(&id, choice("corp gateway", "My Model")).await.unwrap();
        let unsupported = refused(r.native().set_thinking_level(&id, Some("high")).await);
        assert_eq!(unsupported.message(), "Invalid model selection: corp%20gateway/My%20Model has no \"high\" effort (available: off)");
        let unavailable = refused(r.native().set_model(&id, choice("corp gateway", "Other Model")).await);
        assert!(unavailable.message().starts_with("Invalid model selection: corp%20gateway/Other%20Model is not available in Pi."));
        assert_eq!((classified(&unsupported), classified(&unavailable)), ("engine-settings", "engine-settings"));
    });
}

#[test]
fn defers_the_built_ins_that_need_an_idle_session_instead_of_treating_them_as_terminal_only() {
    run(async {
        let gate = Deferred::new();
        let r = Setup::pi(script().held(&gate, "done")).rig().await;
        let id = r.session().await;
        let input = message("long");
        let turn = r.send(&id, &input);
        r.running().await;
        for text in ["/trust yes", "/import /synthetic/x.jsonl", "/scoped-models clear"] {
            assert!(r.steer(&id, text).await.unwrap());
        }
        gate.resolve(());
        turn.await.unwrap();
        for name in ["trust", "import", "scoped-models"] {
            assert!(input.texts().contains(&format!("/{name} can run once the current reply has finished.")));
        }
        assert!(r.pi().sent("steer").is_empty());
        assert_eq!(r.spawner.count(), 1);
    });
}

#[test]
fn reads_pis_default_without_starting_the_owners_mcp_servers() {
    run(async {
        let seen: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
        let sink = seen.clone();
        let r = Setup::default()
            .config(config("fakeprov2/dup-model", ""))
            .options(move |options| {
                options.query_catalog_fn = Some(Rc::new(move |query| {
                    sink.borrow_mut().push(query.extra_args);
                    let current = PiCatalogCurrent { provider: "fakeprov".into(), model_id: "dup-model".into(), thinking_level: "medium".into() };
                    Box::pin(async { Ok(PiCatalogSnapshot { models: vec![], current: Some(current) }) })
                }));
            })
            .rig()
            .await;
        let id = r.session().await;
        r.say(&id, "a").await;
        r.write_config(config("", ""));
        r.say(&id, "b").await;
        assert_eq!(*seen.borrow(), [["--no-mcp"]]);
    });
}

#[test]
fn cancels_an_editor_dialog_too_large_for_the_card_and_says_so() {
    run(async {
        let r = Setup::pi(script().on_prompt(|run| {
            let pi = run.pi.clone();
            pi.on_ui_response(move || {
                if run.pi.ui_responses.borrow().len() == 2 {
                    run.answer("ok");
                }
            });
            pi.ui(json!({ "id": "big", "method": "editor", "title": "Edit", "prefill": "x".repeat(16_001) }));
            pi.ui(json!({ "id": "fits", "method": "editor", "title": "Edit small", "prefill": "x".repeat(16_000) }));
        }))
        .rig()
        .await;
        let id = r.session().await;
        let (input, asked) = message("go").asks(|request| answer_label(request, "edited"));
        r.send(&id, &input).await.unwrap();
        let responses = r.pi().ui_responses.borrow().clone();
        assert!(responses.contains(&json!({ "type": "extension_ui_response", "id": "big", "cancelled": true })));
        assert!(responses.contains(&json!({ "type": "extension_ui_response", "id": "fits", "value": "edited" })));
        assert_eq!(asked.count(), 1);
        let notice = input.texts().into_iter().find(|text| text.contains("16,001 characters")).unwrap();
        assert!(notice.starts_with("[Pi] An extension asked to edit 16,001 characters"), "{notice}");
        contains(&notice, "cancelled and the original text is unchanged");
        assert_eq!(r.adapter.supports_session_steering(&id), Some(true));
    });
}
