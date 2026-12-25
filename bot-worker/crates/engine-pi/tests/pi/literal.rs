//! `pi-command-reply-literal`, `pi-extension-notice-literal`,
//! `pi-question-card-detail`, `pi-question-identity`: what the owner is shown,
//! what is never executed, and which option an answer means. The tests that
//! went through the shared card or the Host's delivery use small stand-ins
//! here; those parts are ported with their own crates.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::{ApprovalDecision, ApprovalRequest, EngineAdapter, Locale, QuotaOptions};
use tb_js::json::ValueExt;
use tb_js::{Deferred, Value, json, re};

use crate::common::*;

const SEND: &str = "[send-file:/synthetic/out/report.pdf]";
const CRON: &str = r#"[cron-add:{"name":"daily","schedule":"0 9 * * *","prompt":"summarize"}]"#;
const TOOL: &str = r#"[tool:{"name":"send.file","arguments":{"path":"/synthetic/out/a.txt"}}]"#;
const TOOL_BLOCK: &str = "```tool-call\n{\"name\":\"send.file\",\"arguments\":{\"path\":\"/synthetic/out/b.txt\"}}\n```";
const FILE_BLOCK: &str = "```file:notes.txt\nline one\n```";

/// Stands in for the Host's own test: a tag or a tool/file block outside every code block.
fn carries(text: &str) -> bool {
    let mut open = 0;
    for line in text.split('\n') {
        let ticks = line.len() - line.trim_start_matches('`').len();
        let rest = &line[ticks..];
        if open > 0 {
            if ticks >= open && rest.trim().is_empty() {
                open = 0;
            }
        } else if ticks >= 3 && !rest.contains('`') {
            if rest.starts_with("tool-call") || rest.starts_with("file:") {
                return true;
            }
            open = ticks;
        } else if re!(r"\[(?:send-file|cron-add|tool):").test(line) {
            return true;
        }
    }
    false
}

async fn rig_with(script: Script) -> (Rig, String) {
    let r = Setup { bridge: false, ..Setup::pi(script) }
        .native_default(None)
        .options(|options| options.carries_host_directives = Some(Rc::new(carries)))
        .rig()
        .await;
    let id = r.session().await;
    (r, id)
}

/// The owner's own output directory of a message.
fn into_dir(input: Message, directory: &str) -> Message {
    let directory = directory.to_owned();
    input.set(|input| input.request_output_dir = Some(directory))
}

#[test]
fn shows_the_last_reply_for_copy_without_sending_its_files_or_adding_its_schedules_again() {
    run(async {
        let earlier = [
            format!("Here is the report.\n{SEND}\n{CRON}"),
            format!("Done. {TOOL}"),
            format!("Saved:\n{TOOL_BLOCK}"),
            FILE_BLOCK.to_owned(),
            format!("A fence of our own:\n````\n{SEND}\n````\nand after it {SEND}"),
        ];
        for earlier in earlier {
            let text = earlier.clone();
            let (r, id) = rig_with(script().on_prompt(move |run| run.answer(&text))).await;
            // The model's own answer is the protocol working as designed.
            assert!(carries(&r.say(&id, "make the report").await.text));
            let copied = r.say(&id, "/copy").await.text;
            assert!(!carries(&copied), "{copied}");
            // Nothing is hidden or rewritten: the text is all there to copy.
            contains(&copied, &earlier);
        }
    });
}

#[test]
fn copes_with_a_last_reply_that_holds_very_many_backtick_runs() {
    run(async {
        let earlier = format!("{}{SEND}\n```````\nseven", "`\n".repeat(200_000));
        let (r, id) = rig_with(script().on_prompt(move |run| run.answer(&earlier))).await;
        r.say(&id, "make the report").await;
        let copied = r.say(&id, "/copy").await.text;
        assert!(!carries(&copied));
        assert!(copied.starts_with("````````\n"));
        contains(&copied, SEND);
    });
}

#[test]
fn neutralises_every_reply_that_repeats_a_typed_or_stored_value() {
    run(async {
        let (r, id) = rig_with(script()).await;
        r.say(&id, "hello").await;
        let commands = [
            format!("/name {SEND}"),
            "/name".into(),
            "/session".into(),
            format!("/model {SEND}"),
            format!("/thinking {SEND}"),
            format!("/import \"{SEND}\""),
            format!("/name {TOOL}"),
            format!("/name {CRON}"),
            format!("/settings {SEND}"),
            format!("/scoped-models {SEND}"),
            format!("/tree {SEND}"),
            format!("/fork {SEND}"),
            format!("/trust {SEND}"),
            format!("/compact {SEND}"),
        ];
        for command in commands {
            let input = into_dir(message(&command), &r.root.dir("out"));
            let reply = r.send(&id, &input).await.unwrap().text;
            assert!(!reply.is_empty() && !carries(&reply), "{command} -> {reply}");
        }
    });
}

#[test]
fn leaves_ordinary_command_replies_as_they_were_and_an_export_lands_in_the_conversations_output() {
    run(async {
        let (r, id) = rig_with(script()).await;
        r.say(&id, "hello").await;
        assert_eq!(r.say(&id, "/name sprint notes").await.text, "Session name set: sprint notes");
        let output = r.root.dir("out");
        let exported = r.send(&id, &into_dir(message("/export notes.jsonl"), &output)).await.unwrap().text;
        assert!(exported.starts_with("Session exported to notes.jsonl"), "{exported}");
        let files: Vec<_> = std::fs::read_dir(&output).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(files, ["notes.jsonl"]);
        // The only instruction in the reply is the adapter's own: deliver this file.
        let reply = exported.strip_suffix(&format!("\n\n[send-file:{output}/notes.jsonl]")).unwrap();
        assert!(!carries(reply), "{reply}");
        let named = r.send(&id, &into_dir(message(&format!("/export {SEND}.jsonl")), &output)).await.unwrap().text;
        assert_eq!(named.matches("[send-file:").count(), 1, "{named}");
        contains(&named, &format!("[send-file:{output}/"));
    });
}

#[test]
fn does_the_same_for_a_command_answered_while_a_reply_is_running_and_for_pis_own_error_text() {
    run(async {
        for refuses in [false, true] {
            let gate = Deferred::new();
            // Pi refuses the name and says why, repeating it.
            let script = script().held(&gate, "done").on_command(move |command, pi| {
                let refused = refuses && command["type"] == "set_session_name";
                if refused {
                    pi.fail(command, &format!("Cannot use the name {}", command["name"].as_str().unwrap()));
                }
                refused
            });
            let (r, id) = rig_with(script).await;
            let input = message("long task");
            let turn = r.send(&id, &input);
            r.running().await;
            let steered = r.steer(&id, &format!("/name {SEND}")).await;
            assert!(refuses || steered.unwrap());
            gate.resolve(());
            turn.await.unwrap();
            let said: Vec<_> = input.texts().into_iter().filter(|text| text.contains("report.pdf")).collect();
            assert_eq!(said.len(), 1, "{said:?}");
            assert!(!carries(&said[0]), "{said:?}");
        }
    });
}

/// Lines written for an extension travel as assistant text, and the Host's
/// final answer can be taken from an earlier text block.
#[test]
fn never_shows_an_extensions_text_as_something_the_host_would_act_on() {
    run(async {
        let error = json!({ "type": "extension_error", "extensionPath": "/synthetic/ext/a.ts", "event": "tool_call", "error": format!("could not write {SEND} to the output folder") });
        let cases: [(&'static str, Value); 3] = [
            ("ui", json!({ "id": "u1", "method": "set_editor_text", "text": format!("Try next: {SEND}") })),
            ("ui", json!({ "id": "u2", "method": "notify", "message": format!("The export finished, see {SEND}") })),
            ("event", error),
        ];
        for (kind, record) in cases {
            for (reply, extra) in [("", json!({})), ("Working on it.", json!({})), ("", json!({ "stopReason": "error", "errorMessage": "provider failed" }))] {
                let (sent, extra) = (record.clone(), extra);
                let (r, id) = rig_with(script().on_prompt(move |run| {
                    if kind == "ui" {
                        run.pi.ui(sent.clone())
                    } else {
                        run.emit(sent.clone())
                    }
                    run.reply_with(reply, &extra);
                    run.finish();
                }))
                .await;
                let input = message("go");
                // A failed turn is recovered from its stream.
                let _ = r.send(&id, &input).await;
                let shown: Vec<_> = input.texts().into_iter().filter(|text| text.contains("report.pdf")).collect();
                assert_eq!(shown.len(), 1, "{record}");
                assert!(!carries(&shown[0]), "{shown:?}");
            }
        }
        // What the model itself wrote is still delivered.
        let (r, id) = rig_with(script().on_prompt(|run| {
            run.pi.ui(json!({ "id": "u3", "method": "notify", "message": "Indexing finished for this workspace." }));
            run.answer(&format!("Here it is.\n{SEND}"));
        }))
        .await;
        assert!(carries(&r.say(&id, "go").await.text));
    });
}

/// What the shared question card returns for a form: the labels trimmed, and
/// for Pi the picked options by position and the free text as typed.
fn card(form: Value) -> impl Fn(&ApprovalRequest) -> ApprovalDecision {
    move |request| {
        let question = question(request);
        let picked: Vec<usize> = form["q0"].as_str().and_then(|at| at.parse().ok()).into_iter().collect();
        let labels: Vec<_> = picked.iter().map(|at| question["options"][*at]["label"].as_str().unwrap().trim().to_owned()).collect();
        let text = form.str_prop("q0_other");
        let answer = text.map_or_else(|| labels.join(", "), str::to_owned);
        let mut selection = json!({ "options": picked });
        if let Some(text) = text {
            selection["text"] = text.into();
        }
        let title = question["question"].as_str().unwrap().trim();
        let mut input = request.tool_input.clone();
        input["answers"] = json!({ title: answer });
        input["selections"] = json!([selection]);
        crate::common::answer(input)
    }
}

/// One extension dialog answered through the card: what the extension received, and what was asked.
async fn answer_dialog(dialog: Value, form: Value, locale: Locale) -> (Value, Asked) {
    let (r, id) = rig_with(script().on_prompt(move |run| run.ask(dialog.clone(), "done"))).await;
    let (input, asked) = message("go").set(|input| input.locale = Some(locale)).asks(card(form));
    r.send(&id, &input).await.unwrap();
    let received = r.pi().ui_responses.borrow()[0].clone();
    (received, asked)
}

#[test]
fn returns_the_owners_answer_whatever_the_card_trims() {
    run(async {
        let cases = [
            (json!({ "method": "input", "title": "Commit message: " }), json!({ "q0_other": "fix the bug" }), json!({ "value": "fix the bug" })),
            (
                json!({ "method": "confirm", "title": "Delete the build folder?\n", "message": "irreversible" }),
                json!({ "q0": "0" }),
                json!({ "confirmed": true }),
            ),
            (json!({ "method": "confirm", "title": "Proceed?" }), json!({ "q0": "1" }), json!({ "confirmed": false })),
            (json!({ "method": "select", "title": "Pick", "options": ["Keep ", "Drop"] }), json!({ "q0": "0" }), json!({ "value": "Keep " })),
            (json!({ "method": "select", "title": "Pick", "options": ["A", "A "] }), json!({ "q0": "1" }), json!({ "value": "A " })),
            (json!({ "method": "select", "title": "Pick", "options": ["red, green", "blue"] }), json!({ "q0": "0" }), json!({ "value": "red, green" })),
            (json!({ "method": "select", "title": "  ", "options": ["  ", "B"] }), json!({ "q0": "0" }), json!({ "value": "  " })),
            (json!({ "method": "editor", "title": "Edit: ", "prefill": "old" }), json!({ "q0_other": "" }), json!({ "value": "" })),
        ];
        for (dialog, form, expected) in cases {
            let (received, _) = answer_dialog(with(dialog.clone(), json!({ "id": "d" })), form, Locale::En).await;
            assert_eq!(received, with(json!({ "type": "extension_ui_response", "id": "d" }), expected), "{dialog}");
        }
    });
}

#[test]
fn gives_blank_text_a_placeholder_so_no_option_is_dropped() {
    run(async {
        let dialog = json!({ "id": "d", "method": "select", "title": "", "options": ["", "B "] });
        let (_, asked) = answer_dialog(dialog, json!({ "q0": "1" }), Locale::Zh).await;
        let question = asked.question();
        assert_eq!(question["question"], "Pi 扩展问题");
        let labels: Vec<_> = question["options"].as_array().unwrap().iter().map(|option| option["label"].clone()).collect();
        assert_eq!(labels, ["（空）", "B "]);
    });
}

/// `/fork` over these messages; every fork moves the process to `forked-session`.
fn fork_points(points: Value) -> Script {
    script().on_command(move |command, pi| match command["type"].as_str() {
        Some("get_fork_messages") => {
            pi.respond(command, json!({ "messages": points }));
            true
        }
        Some("fork") => {
            pi.set("sessionId", "forked-session");
            pi.respond(command, json!({ "text": "continue", "cancelled": false }));
            true
        }
        _ => false,
    })
}

#[test]
fn forks_at_the_entry_the_owner_picked_when_two_user_messages_have_the_same_text() {
    run(async {
        let points = json!([{ "entryId": "u1", "text": "continue" }, { "entryId": "u2", "text": "something else" }, { "entryId": "u3", "text": "continue" }]);
        let (r, first) = rig_with(fork_points(points)).await;
        let forked = Rc::new(RefCell::new(first));
        for (row, entry) in [("2", "u1"), ("0", "u3")] {
            let (input, asked) = message("/fork").asks(card(json!({ "q0": row })));
            let id = forked.replace("forked-session".into());
            // Newest first: [u3 "continue", u2, u1 "continue"]. The labels shown are unchanged.
            assert_eq!(r.send(&id, &input).await.unwrap().session_id.as_deref(), Some("forked-session"));
            assert_eq!(field(&r.pi(), "fork", "entryId").last().unwrap(), entry);
            let labels: Vec<_> = asked.question()["options"].as_array().unwrap().iter().map(|option| option["label"].clone()).collect();
            assert_eq!(labels, ["continue", "something else", "continue"]);
        }
    });
}

#[test]
fn never_guesses_between_equal_labels_when_an_answer_carries_labels_only() {
    run(async {
        let points = json!([{ "entryId": "u1", "text": "continue" }, { "entryId": "u2", "text": "continue" }]);
        let (r, id) = rig_with(fork_points(points)).await;
        let (input, _) = message("/fork").asks(|request| answer_label(request, "continue"));
        assert_eq!(r.send(&id, &input).await.unwrap().text, "Cancelled. Nothing was changed.");
        assert!(r.pi().sent("fork").is_empty());

        // A trimmed label that matches more than one option.
        let (r, id) = rig_with(script().models([model("fakeprov", "m"), model("fakeprov", "m ")])).await;
        let (input, _) = message("/model").asks(|request| answer_label(request, "fakeprov/m"));
        assert_eq!(r.send(&id, &input).await.unwrap().text, "Cancelled. Nothing was changed.");
        assert!(r.pi().sent("set_model").is_empty());
    });
}

fn asks_for(asked: &Asked, parts: &[&str]) {
    let question = asked.question();
    for part in parts {
        contains(question["question"].as_str().unwrap(), part);
    }
}

#[test]
fn says_which_global_setting_changes_to_what_and_for_whom_and_changes_it_only_when_affirmed() {
    run(async {
        for (row, modes) in [("1", vec![]), ("0", vec![json!("all")])] {
            let (r, id) = rig_with(script()).await;
            let (input, asked) = message("/settings steering all").asks(card(json!({ "q0": row })));
            let reply = r.send(&id, &input).await.unwrap().text;
            asks_for(&asked, &["Change global Pi setting", "all at once", "every Pi session on this computer, the terminal included"]);
            assert_eq!(field(&r.pi(), "set_steering_mode", "mode"), modes);
            assert_eq!(reply.contains("Steering mode is now all at once"), !modes.is_empty(), "{reply}");
        }
    });
}

#[test]
fn shows_an_extensions_confirmation_message_with_its_title() {
    run(async {
        for locale in [Locale::En, Locale::Zh] {
            let dialog = json!({ "id": "c1", "method": "confirm", "title": "Proceed?", "message": "This deletes the build directory fixture-dir." });
            let (received, asked) = answer_dialog(dialog, json!({ "q0": "1" }), locale).await;
            asks_for(&asked, &["Proceed?", "This deletes the build directory fixture-dir."]);
            assert_eq!(received, json!({ "type": "extension_ui_response", "id": "c1", "confirmed": false }));
        }
    });
}

#[test]
fn says_that_a_long_list_is_cut_and_forks_at_the_row_that_was_picked() {
    run(async {
        let (r, id) = rig_with(script()).await;
        for index in 0..33 {
            r.say(&id, &format!("message number {index}")).await;
        }
        let (input, asked) = message("/fork").asks(card(json!({ "q0": "2" })));
        r.send(&id, &input).await.unwrap();
        asks_for(&asked, &["the first 30 are shown"]);
        assert_eq!(r.pi().sent("fork").len(), 1);
    });
}

/// `quota-deepseek-pi-antigravity.test.ts`
#[test]
fn reports_that_pi_has_no_account_quota_instead_of_not_adapted() {
    run(async {
        let r = Setup::default().rig().await;
        let snapshot = serde_json::to_value(r.adapter.get_account_quota(QuotaOptions::default()).await.unwrap().snapshot).unwrap();
        assert_eq!((&snapshot["state"], &snapshot["reason"], &snapshot["pools"]), (&json!("unsupported"), &json!("mode_not_supported"), &json!([])));
        assert_eq!((&snapshot["capability"]["mode"], &snapshot["capability"]["reason"]), (&json!("unsupported"), &json!("mode_not_supported")));
    });
}
