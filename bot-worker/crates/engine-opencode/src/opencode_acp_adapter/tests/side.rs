//! Side conversations.
use tb_js::AbortController;

use super::*;
use crate::testing::{expect, run, until};

fn question(text: &str, events: &Events) -> SideMessage {
    SideMessage {
        text: text.to_owned(),
        attachments: Vec::new(),
        app_platform_tools: None,
        turn_instructions: None,
        on_engine_event: events.sink(),
        abort_signal: AbortController::new().signal(),
    }
}

/// A question that is cancelled by its first piece of answer.
fn cancelled_question(text: &str) -> SideMessage {
    let stop = Rc::new(AbortController::new());
    let signal = stop.signal();
    let on_engine_event = event_sink(move |event| {
        if matches!(event, EngineStreamEvent::AssistantText(_)) {
            stop.abort();
        }
    });
    SideMessage { on_engine_event, abort_signal: signal, ..question(text, &Events::default()) }
}

fn from(session_id: &str) -> OpenSideInput {
    OpenSideInput { source_session_id: session_id.to_owned(), ..Default::default() }
}

#[test]
fn answers_in_plan_mode_and_deletes_the_fork() {
    run(async {
        let bot = Bot::new("side");
        let adapter = bot.adapter();
        let id = seed(&adapter, message("seed")).await;
        let side = adapter.open_side_session(OpenSideInput { workspace_override: Some(bot.dir.text()), ..from(&id) }).await.unwrap();
        assert!(side.native_id().starts_with("ses_fork_"));
        let events = Events::default();
        let note = bot.dir.write("note.txt", "inside");
        let picture = bot.dir.write("dot.png", [1, 2, 3]);
        let file = |kind: &'static str, path: &str, mime: &str, text: Option<&str>| SideAttachment {
            attachment_id: "a".to_owned(),
            path: path.to_owned(),
            name: "file".to_owned(),
            mime: mime.to_owned(),
            size: 6,
            kind,
            text: text.map(str::to_owned),
            partial: false,
        };
        let attachments = vec![file("text", &note, "application/octet-stream", Some("inside")), file("image", &picture, "image/png", None)];
        let answer = side.send(SideMessage { attachments, ..question("[TOOL_AND_DIFF]", &events) }).await.unwrap();
        assert_eq!(answer.text, "Done mode=plan model=openai/gpt-5.4 effort=default img=1 res=1 mcp=");
        assert_eq!(answer.usage.unwrap().input_tokens, 800);
        let kinds: Vec<_> = events.all().iter().map(|event| event.str_prop("type").unwrap().to_owned()).collect();
        assert_eq!(kinds, ["thinking", "assistant_text", "result"]);
        side.dispose().await.unwrap();
        let store = tb_js::json::parse(&bot.dir.read("mock-sessions.json")).unwrap();
        assert_eq!(store.pointer(&format!("/sessions/{}/deleted", side.native_id())), Some(&json!(true)));
        assert!(adapter.0.side_processes.borrow().is_empty());
        assert_eq!(side.send(question("late", &events)).await.unwrap_err().message(), "expired");

        for unknown in ["tarobot-1-new", "ses_gone"] {
            let error = adapter.open_side_session(from(unknown)).await.err().unwrap();
            assert_eq!(error.message(), "no_main_session", "{unknown}");
        }
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn does_not_mix_cancelled_output_into_the_next_prompt() {
    run(async {
        let bot = Bot::new("side-cancel");
        let adapter = bot.adapter();
        let id = seed(&adapter, message("seed")).await;
        let side = adapter.open_side_session(from(&id)).await.unwrap();
        assert_eq!(side.send(cancelled_question("[SIDE_OLD]")).await.unwrap_err().message(), "cancelled");
        assert_eq!(side.send(question("[SIDE_NEXT]", &Events::default())).await.unwrap().text, "new reply");
        side.dispose().await.unwrap();
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn keeps_a_slow_cancellation_isolated_without_discarding_the_fork() {
    run(async {
        let bot = Bot::new("side-drain");
        let adapter = bot.with(OpenCodeAcpAdapterOptions { cancel_grace_ms: Some(20), ..bot.options() });
        let id = seed(&adapter, message("seed")).await;
        let side = adapter.open_side_session(from(&id)).await.unwrap();
        assert_eq!(side.send(cancelled_question("[SIDE_OLD]")).await.unwrap_err().message(), "cancelled");
        assert_eq!(side.send(question("check", &Events::default())).await.unwrap_err().message(), "busy");
        let answer = loop {
            match side.send(question("check", &Events::default())).await {
                Ok(answer) => break answer.text,
                Err(error) => assert_eq!(error.message(), "busy"),
            }
        };
        assert!(answer.contains("echo:check"));
        side.dispose().await.unwrap();
        adapter.destroy().await.unwrap();
    });
}

#[test]
fn enforces_read_only_permissions_and_blocks_escalation() {
    run(async {
        let bot = Bot::new("side-security");
        let with_mode = |mode: &str| {
            let config = bot.dir.write(&format!("{mode}.json"), format!(r#"{{"engine":"opencode","approvalMode":"{mode}"}}"#));
            bot.with(OpenCodeAcpAdapterOptions { config_path: Some(config), ..bot.options() })
        };
        let (normal, bypass) = (with_mode("normal"), with_mode("bypass"));
        // Normal mode never advertises inherited tools; bypass mode does when requested.
        for (adapter, wanted, inherits, read_only) in [
            (&normal, true, false, SideReadOnly::Enforced),
            (&normal, false, false, SideReadOnly::Enforced),
            (&bypass, false, false, SideReadOnly::Enforced),
            (&bypass, true, true, SideReadOnly::Advisory),
        ] {
            let capability = adapter.side_capability(None, wanted);
            assert_eq!((capability.inherits_tools, capability.read_only), (inherits, read_only));
            assert_eq!((capability.native_context, capability.residue), (true, SideResidue::DeletedOnClose));
        }
        let id = seed(&normal, message("seed")).await;
        for (adapter, inherit_tools, chosen, configured) in [
            // A read-only side session spawns with an explicit read-only policy (not "allow") and refuses permissions.
            (&normal, false, "perm=reject", r#""*":"deny""#),
            // An inherited side session on a normal-mode Bot must NOT auto-approve permission requests.
            (&normal, true, "perm=reject", r#""*":"ask""#),
            // On a bypass-mode Bot it allows permissions as configured.
            (&bypass, true, "perm=always", r#""permission":"allow""#),
        ] {
            let side = adapter.open_side_session(OpenSideInput { inherit_tools, ..from(&id) }).await.unwrap();
            let answer = side.send(question("[PERMISSION]", &Events::default())).await.unwrap().text;
            assert!(answer.contains(chosen) && answer.contains(configured), "{answer}");
            side.dispose().await.unwrap();
        }
        // Tools are shown only where they are inherited.
        let side = bypass.open_side_session(OpenSideInput { inherit_tools: true, ..from(&id) }).await.unwrap();
        let events = Events::default();
        side.send(question("[TOOL_AND_DIFF]", &events)).await.unwrap();
        expect(events.of("tool_use"), json!([{ "toolName": "edit", "toolUseId": "tc_1", "toolInput": { "filePath": "demo.txt" } }]));
        expect(events.of("tool_result"), json!([{ "toolName": "edit", "output": "Edited demo.txt", "isError": false }]));
        normal.destroy().await.unwrap();
        // Closes what is still open.
        bypass.destroy().await.unwrap();
        assert!(bypass.0.side_processes.borrow().is_empty());
    });
}

#[test]
fn does_not_spawn_after_destruction_during_config_loading() {
    run(async {
        let bot = Bot::new("side-destroy");
        let config = bot.dir.write("config.json", r#"{"engine":"opencode"}"#);
        let spawned = Rc::new(Cell::new(false));
        let seen = spawned.clone();
        let spawn_fn: SpawnFn = Rc::new(move |_, _, _| {
            seen.set(true);
            Err(JsError::new("not expected"))
        });
        let adapter = bot.with(OpenCodeAcpAdapterOptions { config_path: Some(config), spawn_fn: Some(spawn_fn), ..bot.options() });
        let pending = Promise::start(adapter.clone().open_side(from("ses_seed")));
        let stopped = Promise::start({
            let adapter = adapter.clone();
            async move { adapter.destroy().await }
        });
        assert_eq!(pending.await.err().unwrap().message(), "expired");
        stopped.await.unwrap();
        assert!(!spawned.get());
    });
}

/// The process ends while a program it started still holds its output open, so
/// that the end of the output comes late.
#[test]
fn settles_the_start_when_the_process_ends_but_its_output_stays_open() {
    run(async {
        let dir = TempDir::new("side-exit");
        let executable = dir.program("acp-side-exit.cjs");
        let bot = Bot { dir, executable };
        let killed = Rc::new(Cell::new(0));
        let count = killed.clone();
        let adapter = bot.with(OpenCodeAcpAdapterOptions {
            kill_process_tree_fn: Some(Rc::new(move |_, _| {
                count.set(count.get() + 1);
                Promise::resolved(())
            })),
            ..bot.options()
        });
        let opening = Promise::start(adapter.clone().open_side(from("ses_main")));
        let begun = std::time::Instant::now();
        until("the failure", || opening.is_settled()).await;
        assert!(begun.elapsed().as_millis() < 2_900, "waited for the end of the output");
        assert_eq!(opening.await.err().unwrap().message(), "OpenCode side process exited");
        assert_eq!(killed.get(), 1);
        adapter.destroy().await.unwrap();
    });
}
