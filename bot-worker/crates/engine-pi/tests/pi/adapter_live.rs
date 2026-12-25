//! `pi-rpc-adapter.test.ts`: the live session handle, trust, session files,
//! model scope and the independent resets of model and thinking level.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::{EngineAdapter, IsCurrentSession, PiLiveSession};
use tb_engine_pi::pi_native_types::{
    PI_NATIVE_BUSY, PI_NATIVE_REJECTED, PI_NATIVE_UNCERTAIN, PiImportInspection, PiNativeModelScope, PiNativeProjectTrust, PiReplacedSession,
};
use tb_engine_pi::pi_rpc_protocol::PiModelRef;
use tb_engine_pi::pi_session_store::pi_bot_default_fingerprint;
use tb_js::timer::set_timeout;
use tb_js::{Deferred, JsError, Promise, Value, json};

use crate::common::*;

/// The requester's check, answered by `check`.
fn current(check: impl Fn() -> bool + 'static) -> IsCurrentSession {
    let check = Rc::new(check);
    Rc::new(move || {
        let check = check.clone();
        Box::pin(async move { Ok(check()) })
    })
}

fn yes() -> IsCurrentSession {
    current(|| true)
}

fn pick(provider: &str, model: &str) -> Option<(String, String)> {
    Some((provider.into(), model.into()))
}

fn reason(error: &JsError) -> String {
    error.get_str("reason").unwrap_or_default()
}

fn uncertain<T>(result: tb_js::Res<T>) {
    let error = refused(result);
    assert!(error.is(PI_NATIVE_UNCERTAIN), "{error}");
}

fn not_found<T>(result: tb_js::Res<T>) -> JsError {
    let error = refused(result);
    assert!(error.is(PI_NATIVE_REJECTED), "{error}");
    assert_eq!(reason(&error), "not-found");
    error
}

fn runs(state: &Value) -> String {
    format!("{}/{}", state["model"]["provider"].as_str().unwrap(), state["model"]["modelId"].as_str().unwrap())
}

/// A rig that has answered one message.
async fn warmed(setup: Setup) -> (Rig, String, Rc<dyn PiLiveSession>) {
    let r = setup.rig().await;
    let id = r.session().await;
    r.say(&id, "hi").await;
    let live = r.native().get_live_session(&id).unwrap();
    (r, id, live)
}

#[test]
fn the_live_handle_exists_only_for_a_process_that_is_alive_now_and_never_starts_one() {
    run(async {
        let r = Setup::default().rig().await;
        let id = r.session().await;
        assert!(r.native().get_live_session(&id).is_none());
        assert_eq!(r.spawner.count(), 0);
        r.say(&id, "hi").await;
        let live = r.native().get_live_session(&id).unwrap();
        assert!(live.is_current());
        assert_ne!(live.token(), id);
        assert_eq!(live.token().len(), 36);
        let state = live.get_state().await.unwrap();
        assert_eq!((&state["sessionId"], runs(&state).as_str()), (&json!(id), "fakeprov/dup-model"));
        assert_eq!(live.list_models().await.unwrap().len(), 3);
        r.adapter.destroy().await.unwrap();
        assert!(!live.is_current());
        assert!(refused(live.get_state().await).is(PI_NATIVE_REJECTED));
        assert_eq!(r.spawner.count(), 1);
    });
}

#[test]
fn writes_only_while_the_callers_own_check_still_holds_and_applies_mid_run() {
    run(async {
        let gate = Deferred::new();
        let r = Setup::pi(script().held(&gate, "ok")).rig().await;
        let id = r.session().await;
        let turn = r.send(&id, &message("long"));
        r.running().await;
        let live = r.native().get_live_session(&id).unwrap();
        not_found(live.set_model(pick("fakeprov2", "dup-model"), current(|| false)).await);
        assert!(r.pi().sent("set_model").is_empty());
        let state = live.set_model(pick("fakeprov2", "dup-model"), yes()).await.unwrap();
        assert_eq!((runs(&state).as_str(), &state["modelSource"], &state["isStreaming"]), ("fakeprov2/dup-model", &json!("session"), &json!(true)));
        assert_eq!(live.set_thinking_level(Some("low"), yes()).await.unwrap()["thinkingLevel"], "low");
        assert_eq!(reason(&refused(live.set_thinking_level(Some("max"), yes()).await)), "thinking-unsupported");
        gate.resolve(());
        turn.await.unwrap();
    });
}

#[test]
fn the_live_handle_is_invalidated_by_a_fork_and_never_touches_the_session_that_replaced_it() {
    run(async {
        let (r, id, before) = warmed(Setup::default()).await;
        let native = r.native();
        let entry = native.list_fork_points(&id).await.unwrap()[0].0.clone();
        let forked = native.fork(&id, &entry).await.unwrap().session_id;
        assert!(!before.is_current());
        not_found(before.set_model(pick("fakeprov", "plain-model"), yes()).await);
        assert!(r.pi().sent("set_model").is_empty());
        assert!(native.get_live_session(&id).is_none());
        let after = native.get_live_session(&forked).unwrap();
        assert_ne!(after.token(), before.token());
        assert_eq!(after.get_state().await.unwrap()["sessionId"], forked);
    });
}

#[test]
fn does_not_write_when_the_process_is_replaced_while_the_callers_check_is_pending() {
    run(async {
        let (r, id, live) = warmed(Setup::default()).await;
        let native = r.native();
        let check: IsCurrentSession = Rc::new(move || {
            let (native, id) = (native.clone(), id.clone());
            Box::pin(async move { native.clone_session(&id).await.map(|_| true) })
        });
        not_found(live.set_model(pick("fakeprov2", "dup-model"), check).await);
        assert!(r.pi().sent("set_model").is_empty());
    });
}

#[test]
fn drops_the_conversations_own_model_at_once_bot_default_if_there_is_one_otherwise_pis_default() {
    run(async {
        let (r, id, _) = warmed(Setup::default().config(config("fakeprov2/dup-model", ""))).await;
        r.native().set_model(&id, choice("fakeprov", "plain-model")).await.unwrap();
        r.native().set_model(&id, None).await.unwrap();
        let (source, model, _) = r.chosen(&id).await;
        assert_eq!((source, model.as_str()), ("bot-default", "fakeprov2/dup-model"));

        r.write_config(config("", ""));
        r.say(&id, "b").await;
        r.native().set_model(&id, choice("fakeprov", "plain-model")).await.unwrap();
        // No Bot default any more: dropping the choice must not leave the session claiming a default it does not run.
        r.native().set_model(&id, None).await.unwrap();
        let (source, model, _) = r.chosen(&id).await;
        assert_eq!((source, model.as_str()), ("native", "fakeprov/dup-model"));
    });
}

#[test]
fn redecides_project_trust_for_this_workspace_only_and_restarts_so_it_takes_effect() {
    run(async {
        let r = Setup::default().rig().await;
        r.root.dir("ws/.pi/skills");
        let id = r.session().await;
        r.say(&id, "hi").await;
        let trust = || async { r.bridge().handler.trust(r.workspace.clone()).await.unwrap() };
        assert_eq!(r.native().get_project_trust(&id).await.unwrap(), PiNativeProjectTrust { has_project_files: true, decision: None, loaded: None });
        assert_eq!(trust().await, "undecided");
        let decided = r.native().set_project_trust(&id, "yes").await.unwrap();
        assert_eq!((decided.has_project_files, decided.decision.as_deref()), (true, Some("yes")));
        assert_eq!(r.spawner.count(), 2);
        wait_for(|| r.spawner.at(0).exit_code.get() == Some(Some(0))).await;
        assert_eq!(trust().await, "yes");
        assert_eq!(r.native().set_project_trust(&id, "no").await.unwrap().decision.as_deref(), Some("no"));
        assert_eq!(trust().await, "no");
        // Pi's own trust list, which the terminal uses, is not this Bot's to edit.
        assert!(!std::path::Path::new(&r.root.path("agent/trust.json")).exists());
        assert_eq!(r.say(&id, "still works").await.session_id, Some(id));
    });
}

#[test]
fn exports_the_active_branch_as_a_native_session_file() {
    run(async {
        let (r, id, _) = warmed(Setup::default()).await;
        r.say(&id, "second").await;
        let target = r.root.path("out/nested/branch.jsonl");
        assert_eq!(r.native().export_jsonl(&id, &target).await.unwrap(), (target.clone(), 4));
        let lines: Vec<Value> = read(&target).trim_end().split('\n').map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(
            (&lines[0]["type"], &lines[0]["version"], &lines[0]["id"], &lines[0]["cwd"]),
            (&json!("session"), &json!(3), &json!(id), &json!(r.workspace))
        );
        let roles: Vec<_> = lines[1..].iter().map(|line| line["message"]["role"].clone()).collect();
        assert_eq!(roles, ["user", "assistant", "user", "assistant"]);
        // Re-linked as one chain, as Pi writes it.
        assert!(lines[1]["parentId"].is_null());
        for pair in lines[1..].windows(2) {
            assert_eq!(pair[1]["parentId"], pair[0]["id"]);
        }
    });
}

fn imported(id: &str) -> PiReplacedSession {
    PiReplacedSession { session_id: id.into(), text: String::new(), cancelled: false }
}

#[test]
fn imports_a_local_session_file_of_this_workspace_and_rebinds_the_conversation_to_it() {
    run(async {
        let (r, id, _) = warmed(Setup::default()).await;
        let native = r.native();
        let name = "2026-01-01T00-00-00-000Z_imported-one.jsonl";
        let (mine, foreign, notes) = (r.root.path(name), r.root.path("2026-01-01T00-00-00-000Z_foreign.jsonl"), r.root.path("notes.jsonl"));
        write(&mine, &session_header("imported-one", &r.workspace));
        write(&foreign, &session_header("foreign", &r.root.path("elsewhere")));
        write(&notes, "{\"hello\":1}\n");

        assert_eq!(native.inspect_import(&id, &notes).await.unwrap(), None);
        assert_eq!(native.inspect_import(&id, &r.root.path("missing.jsonl")).await.unwrap(), None);
        let other = PiImportInspection { session_id: "foreign".into(), name: None, same_workspace: false, already_present: false };
        assert_eq!(native.inspect_import(&id, &foreign).await.unwrap(), Some(other));
        // Pi runs a session's tools in the directory the session records.
        contains(refused(native.import_session(&id, &foreign).await).message(), "another workspace");
        assert!(refused(native.import_session(&id, &notes).await).is(PI_NATIVE_REJECTED));

        assert_eq!(native.import_session(&id, &mine).await.unwrap(), imported("imported-one"));
        let copy = format!("{}/{name}", r.sessions_dir());
        assert_eq!(read(&copy), session_header("imported-one", &r.workspace));
        assert_eq!(read(&mine), read(&copy));
        assert_eq!(field(&r.pi(), "switch_session", "sessionPath"), [copy]);
        assert_eq!(r.spawner.count(), 1);
        assert_eq!(r.say("imported-one", "continue").await.session_id.as_deref(), Some("imported-one"));
        assert!(native.inspect_import("imported-one", &mine).await.unwrap().unwrap().already_present);
        contains(refused(native.import_session("imported-one", &mine).await).message(), "already among");
    });
}

fn session_argument(pi: &Pi) -> String {
    pi.args[pi.args.iter().position(|arg| arg == "--session").unwrap() + 1].clone()
}

/// The Pi process ends (idle sweep, Host restart). The Host has to find the file by itself from here on.
async fn ends(r: &Rig, id: &str) {
    r.pi().exit(Some(0), None);
    wait_for(|| r.adapter.supports_session_steering(id) == Some(false)).await;
}

#[test]
fn still_finds_an_imported_session_once_its_process_is_gone_whatever_its_source_file_was_called() {
    run(async {
        let (r, id, _) = warmed(Setup::default()).await;
        // What `/export backup.jsonl` hands over: a name the owner chose, with the session id only in the header.
        let exported = r.root.path("backup.jsonl");
        write(&exported, &session_header("exported-one", &r.workspace));
        assert_eq!(r.native().import_session(&id, &exported).await.unwrap(), imported("exported-one"));
        let copy = r.pi().sent("switch_session")[0]["sessionPath"].as_str().unwrap().to_owned();
        assert_eq!(copy, format!("{}/backup_exported-one.jsonl", r.sessions_dir()));
        assert_eq!(read(&copy), read(&exported));

        ends(&r, "exported-one").await;
        // `/resume` lists the session, so choosing it there must work.
        assert!(r.adapter.list_external_sessions(Some(&r.workspace), None).await.unwrap().iter().any(|session| session.session_id == "exported-one"));
        assert_eq!(r.adapter.validate_external_session("exported-one", None).await.unwrap().unwrap().cwd, r.workspace);
        // It is reopened from its own file, which is also what the other-workspace check reads.
        assert_eq!(r.say("exported-one", "continue").await.session_id.as_deref(), Some("exported-one"));
        assert_eq!(session_argument(&r.pi()), copy);
        assert!(!r.pi().has_args(&["--session-id"]));
    });
}

#[test]
fn refuses_to_import_the_same_owner_named_file_a_second_time_next_to_its_first_copy() {
    run(async {
        let (r, id, _) = warmed(Setup::default()).await;
        let exported = r.root.path("backup.jsonl");
        write(&exported, &session_header("exported-one", &r.workspace));
        r.native().import_session(&id, &exported).await.unwrap();
        ends(&r, "exported-one").await;

        let other = r.session().await;
        r.say(&other, "hi").await;
        let present = PiImportInspection { session_id: "exported-one".into(), name: None, same_workspace: true, already_present: true };
        assert_eq!(r.native().inspect_import(&other, &exported).await.unwrap(), Some(present));
        contains(refused(r.native().import_session(&other, &exported).await).message(), "already among");
        // One session id, one file: a second copy would leave two transcripts under the same id.
        let files = std::fs::read_dir(r.sessions_dir()).unwrap().map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap());
        assert_eq!(files.filter(|text| text.contains("\"id\":\"exported-one\"")).count(), 1);
    });
}

#[test]
fn serves_a_session_an_earlier_build_imported_under_the_owners_file_name() {
    run(async {
        let r = Setup::default().rig().await;
        let (kept, header) = (format!("{}/backup.jsonl", r.sessions_dir()), session_header("kept-one", &r.workspace));
        write(&kept, &header);
        let elsewhere = r.root.dir("elsewhere");
        assert_eq!(r.adapter.validate_external_session("kept-one", None).await.unwrap().unwrap().cwd, r.workspace);
        // The check that keeps Pi from asking [y/N] on a terminal nobody sees needs the file's own header.
        contains(refused(r.adapter.validate_external_session("kept-one", Some(&elsewhere)).await).message(), "another workspace");
        let there = message("hi").set(|input| input.workspace_override = Some(elsewhere));
        contains(r.fails("kept-one", &there).await.message(), "another workspace");
        assert_eq!(r.spawner.count(), 0);

        assert_eq!(r.say("kept-one", "continue").await.session_id.as_deref(), Some("kept-one"));
        assert_eq!(session_argument(&r.pi()), kept);
        assert!(!r.pi().has_args(&["--session-id"]));

        // The same export offered again, from another conversation while this one has no live process.
        ends(&r, "kept-one").await;
        let exported = r.root.path("backup.jsonl");
        write(&exported, &header);
        let other = r.session().await;
        r.say(&other, "hi").await;
        assert!(r.native().inspect_import(&other, &exported).await.unwrap().unwrap().already_present);
        contains(refused(r.native().import_session(&other, &exported).await).message(), "already among");
        let names = std::fs::read_dir(r.sessions_dir()).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap());
        assert_eq!(names.filter(|name| name.starts_with("backup")).collect::<Vec<_>>(), ["backup.jsonl"]);
    });
}

#[test]
fn leaves_nothing_behind_when_an_extension_vetoes_the_import() {
    run(async {
        let (r, id, _) = warmed(Setup::pi(Script { cancel_switch: true, ..script() })).await;
        let file = r.root.path("2026-01-01T00-00-00-000Z_vetoed.jsonl");
        write(&file, &session_header("vetoed", &r.workspace));
        assert_eq!(r.native().import_session(&id, &file).await.unwrap(), PiReplacedSession { cancelled: true, ..imported(&id) });
        assert!(!std::fs::read_dir(r.sessions_dir()).unwrap().any(|entry| entry.unwrap().file_name().to_string_lossy().contains("vetoed")));
    });
}

fn scope(models: &[(&str, &str)]) -> PiNativeModelScope {
    PiNativeModelScope { scope: models.iter().map(|(provider, model)| PiModelRef::new(*provider, *model)).collect(), native_patterns: vec![] }
}

fn scoped_models(r: &Rig) -> Value {
    serde_json::from_str::<Value>(&read(&format!("{}/pi/state.json", r.state_dir))).unwrap()["scopedModels"].clone()
}

#[test]
fn scopes_models_per_bot_with_models_and_never_writes_pis_global_settings() {
    run(async {
        let (r, id, _) = warmed(Setup::default()).await;
        let native = r.native();
        assert!(!r.pi().has_args(&["--models"]));
        assert_eq!(native.get_model_scope(&id).await.unwrap(), scope(&[]));
        assert_eq!(reason(&refused(native.set_model_scope(&id, scope(&[("anthropic", "not-signed-in")]).scope).await)), "model-unavailable");
        let wanted = scope(&[("fakeprov2", "dup-model"), ("fakeprov", "plain-model")]);
        assert_eq!(native.set_model_scope(&id, wanted.scope.clone()).await.unwrap().scope, wanted.scope);
        assert_eq!(r.spawner.count(), 2);
        assert!(r.pi().has_args(&["--models", "fakeprov2/dup-model,fakeprov/plain-model"]));
        assert!(!r.pi().has_args(&["--model"]));
        assert_eq!(scoped_models(&r), json!(["fakeprov2/dup-model", "fakeprov/plain-model"]));
        assert!(!std::path::Path::new(&r.root.path("agent/settings.json")).exists());
        assert!(native.set_model_scope(&id, vec![]).await.unwrap().scope.is_empty());
        assert!(!r.pi().has_args(&["--models"]));
    });
}

#[test]
fn stores_the_model_scope_through_the_shared_codec_and_hands_pi_the_native_pair() {
    run(async {
        let (r, id, _) = warmed(Setup::pi(script().models([model("fakeprov", "dup-model"), model("corp/gateway", "team model:v1%")]))).await;
        let odd = scope(&[("corp/gateway", "team model:v1%")]).scope;
        // A provider with a slash, a model with a space and a literal percent sign come back exactly.
        assert_eq!(r.native().set_model_scope(&id, odd.clone()).await.unwrap().scope, odd);
        assert_eq!(scoped_models(&r), json!(["corp%2Fgateway/team%20model:v1%25"]));
        assert!(r.pi().has_args(&["--models", "corp/gateway/team model:v1%"]));
    });
}

#[test]
fn refuses_trust_import_and_scope_changes_while_the_model_is_running() {
    run(async {
        let gate = Deferred::new();
        let r = Setup::pi(script().held(&gate, "ok")).rig().await;
        let id = r.session().await;
        let turn = r.send(&id, &message("long"));
        r.running().await;
        assert!(refused(r.native().set_project_trust(&id, "yes").await).is(PI_NATIVE_BUSY));
        assert!(refused(r.native().set_model_scope(&id, vec![]).await).is(PI_NATIVE_BUSY));
        assert!(refused(r.native().import_session(&id, "/synthetic/x.jsonl").await).is(PI_NATIVE_BUSY));
        assert_eq!(r.spawner.count(), 1);
        gate.resolve(());
        turn.await.unwrap();
    });
}

#[test]
fn resets_only_the_thinking_level_and_keeps_the_model_the_conversation_chose() {
    run(async {
        let (r, id, live) = warmed(Setup::default().config(config("fakeprov/dup-model", "high"))).await;
        r.native().set_model(&id, choice("fakeprov2", "dup-model")).await.unwrap();
        r.native().set_thinking_level(&id, Some("low")).await.unwrap();
        // Back to the Bot effort, on the model the conversation still runs.
        let state = live.set_thinking_level(None, yes()).await.unwrap();
        assert_eq!((&state["thinkingLevel"], runs(&state).as_str(), &state["modelSource"]), (&json!("high"), "fakeprov2/dup-model", &json!("session")));
        assert_eq!(models(&r.pi()), ["fakeprov2/dup-model"]);
        r.say(&id, "b").await;
        let (_, model, level) = r.chosen(&id).await;
        assert_eq!((model.as_str(), level.as_str()), ("fakeprov2/dup-model", "high"));
    });
}

#[test]
fn refuses_a_bot_effort_the_current_model_does_not_have_instead_of_switching_models() {
    run(async {
        let (r, id, _) = warmed(Setup::default().config(config("fakeprov/dup-model", "high"))).await;
        r.native().set_model(&id, choice("fakeprov", "plain-model")).await.unwrap();
        assert_eq!(reason(&refused(r.native().set_thinking_level(&id, None).await)), "thinking-unsupported");
        let (_, model, level) = r.chosen(&id).await;
        assert_eq!((model.as_str(), level.as_str()), ("fakeprov/plain-model", "off"));
    });
}

#[test]
fn resets_only_the_model_and_leaves_a_level_change_to_pi() {
    run(async {
        let (r, id, _) = warmed(Setup::default().config(config("fakeprov/dup-model", "high"))).await;
        r.native().set_model(&id, choice("fakeprov2", "dup-model")).await.unwrap();
        r.native().set_thinking_level(&id, Some("low")).await.unwrap();
        r.native().set_model(&id, None).await.unwrap();
        assert_eq!(r.chosen(&id).await, ("bot-default", "fakeprov/dup-model".into(), "low".into()));
        assert_eq!(levels(&r.pi()), ["high", "low"]);
    });
}

#[test]
fn returns_a_bot_owned_thinking_level_together_with_the_model_when_the_model_is_reset() {
    // P-test 2026-11-21: a conversation model Pi clamped to "off", then "default" restored only the model.
    run(async {
        let (r, id, _) = warmed(Setup::default().config(config("fakeprov/dup-model", "medium"))).await;
        r.native().set_model(&id, choice("fakeprov", "plain-model")).await.unwrap();
        assert_eq!(r.chosen(&id).await.2, "off");
        r.native().set_model(&id, None).await.unwrap();
        assert_eq!(r.chosen(&id).await, ("bot-default", "fakeprov/dup-model".into(), "medium".into()));
        // The next turn finds nothing to correct, and the level is still the Bot's to change.
        r.say(&id, "b").await;
        assert_eq!(r.chosen(&id).await.2, "medium");
        r.write_config(config("fakeprov/dup-model", "high"));
        r.say(&id, "c").await;
        assert_eq!(r.chosen(&id).await, ("bot-default", "fakeprov/dup-model".into(), "high".into()));
    });
}

#[test]
fn records_a_completed_model_reset_even_when_putting_the_bots_level_back_then_fails() {
    // Independent review 9: a throw after set_model left the reset unrecorded and the caller saw "uncertain".
    run(async {
        let drops = Rc::new(Cell::new(false));
        let dropping = drops.clone();
        let pi = script().on_command(move |command, _| command["type"] == "set_thinking_level" && dropping.get());
        let setup = Setup::pi(pi).config(config("fakeprov/dup-model", "medium")).options(|options| options.settings_write_timeout_ms = Some(50));
        let (r, id, _) = warmed(setup).await;
        r.native().set_model(&id, choice("fakeprov", "plain-model")).await.unwrap();
        drops.set(true);
        let notices = r.notices(&id);
        let state = r.native().set_model(&id, None).await.unwrap();
        assert_eq!((state.model_source.as_str(), state.model.unwrap().reference()), ("bot-default", PiModelRef::new("fakeprov", "dup-model")));
        let record = r.record(&id);
        assert_eq!((&record["modelSource"], &record["botDefaultModel"]), (&json!("bot-default"), &json!({ "provider": "fakeprov", "modelId": "dup-model" })));
        assert!(notices.borrow().iter().any(|(_, text)| text.to_lowercase().contains("thinking level")));
    });
}

#[test]
fn returns_a_bot_owned_level_when_the_model_falls_back_to_pis_default() {
    run(async {
        let setup = Setup::default().config(config("", "medium")).native_default(Some(("fakeprov", "dup-model", "low")));
        let (r, id, _) = warmed(setup).await;
        r.native().set_model(&id, choice("fakeprov", "plain-model")).await.unwrap();
        r.native().set_model(&id, None).await.unwrap();
        assert_eq!(r.chosen(&id).await, ("native", "fakeprov/dup-model".into(), "medium".into()));
    });
}

#[test]
fn keeps_the_level_when_there_is_no_bot_effort_and_says_so_by_not_writing() {
    run(async {
        let (r, id, _) = warmed(Setup::default()).await;
        r.native().set_thinking_level(&id, Some("low")).await.unwrap();
        assert_eq!(r.native().set_thinking_level(&id, None).await.unwrap().thinking_level, "low");
        assert_eq!(levels(&r.pi()), ["low"]);
        assert!(models(&r.pi()).is_empty());
    });
}

// ------------------------------------------------------------ model-write fence

fn writes(pi: &Pi) -> Vec<String> {
    pi.kinds().into_iter().filter(|kind| kind == "set_model" || kind == "set_thinking_level").collect()
}

type Held = Rc<RefCell<Option<Box<dyn Fn()>>>>;

/// A fake whose first `set_model` to fakeprov2 is held, as Pi holds it while it checks the provider's credentials.
fn holding() -> (Held, Script) {
    let held = Held::default();
    let keep = held.clone();
    let script = script().on_command(move |command, pi| {
        let holds = command["type"] == "set_model" && command["provider"] == "fakeprov2" && keep.borrow().is_none();
        if holds {
            let (pi, command) = (pi.clone(), command.clone());
            *keep.borrow_mut() = Some(Box::new(move || {
                let model = pi.models.borrow().iter().find(|model| model["provider"] == "fakeprov2").unwrap().clone();
                pi.set("model", model.clone());
                pi.respond(&command, model);
            }));
        }
        holds
    });
    (held, script)
}

fn release(held: &Held) {
    held.borrow().as_ref().unwrap()();
}

async fn until(held: &Held) {
    wait_for(|| held.borrow().is_some()).await;
}

fn hasty(setup: Setup) -> Setup {
    setup.options(|options| options.settings_write_timeout_ms = Some(40))
}

/// Per-session bookkeeping as written to disk; empty while nothing was recorded yet.
fn records(r: &Rig) -> Value {
    let text = std::fs::read_to_string(format!("{}/pi/state.json", r.state_dir)).unwrap_or_else(|_| "{}".into());
    serde_json::from_str::<Value>(&text).unwrap()["sessions"].clone()
}

#[test]
fn sends_no_second_write_to_a_process_whose_first_write_was_never_confirmed_even_after_that_write_lands_late() {
    run(async {
        let (held, script) = holding();
        let (r, id, live) = warmed(hasty(Setup::pi(script))).await;
        let pi = r.pi();
        uncertain(live.set_model(pick("fakeprov2", "dup-model"), yes()).await);
        assert_eq!(writes(&pi).len(), 1);
        // A fresh request (another device), a thinking change, the non-live control and the typed command: none may write.
        uncertain(live.set_model(pick("fakeprov", "plain-model"), yes()).await);
        uncertain(live.set_thinking_level(Some("low"), yes()).await);
        uncertain(r.native().set_model(&id, choice("fakeprov", "plain-model")).await);
        let typed = r.say(&id, "/model fakeprov/plain-model").await.text;
        contains(&typed, "got no confirmed answer and may still take effect, so /model was not attempted");
        assert_eq!(writes(&pi).len(), 1);
        // Nobody is recorded as having chosen a model that may or may not be in place.
        assert_eq!(live.get_state().await.unwrap()["modelSource"], "native");

        release(&held);
        wait_for(|| pi.state.borrow()["model"]["provider"] == "fakeprov2").await;
        // Reads keep working and tell the truth; the handle is the same process, still uncertain.
        assert_eq!(runs(&live.get_state().await.unwrap()), "fakeprov2/dup-model");
        assert!(live.is_current());
        uncertain(live.set_model(pick("fakeprov", "plain-model"), yes()).await);
        assert_eq!(writes(&pi).len(), 1);
        // A fork is still this process, so the late write could land on the new session too.
        let cloned = r.native().clone_session(&id).await.unwrap().session_id;
        uncertain(r.native().set_thinking_level(&cloned, Some("low")).await);
        assert_eq!(writes(&pi).len(), 1);
    });
}

#[test]
fn still_runs_turns_that_need_no_model_write_and_fails_one_that_would_need_it() {
    run(async {
        let (r, id, _) = warmed(hasty(Setup::pi(holding().1))).await;
        uncertain(r.native().set_model(&id, choice("fakeprov2", "dup-model")).await);
        assert_eq!(r.say(&id, "still talking").await.text, "ok");
        // The Bot default changed: applying it would be a second write to the uncertain process.
        r.write_config(config("fakeprov/plain-model", ""));
        contains(r.fails(&id, &message("with a new default")).await.message(), "no confirmed result and may still take effect");
        assert_eq!((writes(&r.pi()).len(), r.pi().sent("prompt").len()), (1, 2));
        assert_eq!(r.record(&id)["appliedBotDefault"], pi_bot_default_fingerprint(None, None));
    });
}

#[test]
fn the_uncertain_state_is_cleared_only_by_a_new_process() {
    run(async {
        let first = holding().1;
        let setup = Setup::each(move |index, _| if index == 0 { first.clone() } else { script() });
        let (r, id, before) = warmed(hasty(setup)).await;
        uncertain(before.set_model(pick("fakeprov2", "dup-model"), yes()).await);
        // Changing project trust restarts the process for this session, as a Bot restart would.
        r.native().set_project_trust(&id, "no").await.unwrap();
        let after = r.native().get_live_session(&id).unwrap();
        assert_ne!(after.token(), before.token());
        assert_eq!(runs(&after.set_model(pick("fakeprov", "plain-model"), yes()).await.unwrap()), "fakeprov/plain-model");
        not_found(before.set_model(pick("fakeprov", "plain-model"), yes()).await);
    });
}

#[test]
fn runs_model_and_thinking_changes_to_one_process_strictly_one_after_another() {
    run(async {
        let slow = script().on_command(|command, pi| {
            let slows = command["type"] == "set_model";
            if slows {
                let (pi, command) = (pi.clone(), command.clone());
                set_timeout(25, move || pi.handle(&command)).forget();
            }
            slows
        });
        let (r, id, live) = warmed(Setup::pi(slow)).await;
        let pi = r.pi();
        let now = |pi: &Pi| format!("{}/{}", pi.state.borrow()["model"]["provider"].as_str().unwrap(), pi.state.borrow()["model"]["id"].as_str().unwrap());
        let seen: Rc<RefCell<Vec<String>>> = Rc::default();
        let (sink, watched) = (seen.clone(), pi.clone());
        let check = current(move || {
            sink.borrow_mut().push(now(&watched));
            true
        });
        let (one, two, native) = (live.clone(), live.clone(), r.native());
        let first = go(async move { one.set_model(pick("fakeprov2", "dup-model"), yes()).await });
        let second = go(async move { two.set_model(pick("fakeprov", "plain-model"), check).await });
        let third = go(async move { native.set_model(&id, choice("fakeprov2", "dup-model")).await.map(drop) });
        first.await.unwrap();
        second.await.unwrap();
        third.await.unwrap();
        // The second choice was only checked once the first had fully landed.
        assert_eq!(seen.borrow()[0], "fakeprov2/dup-model");
        assert_eq!(models(&pi), ["fakeprov2/dup-model", "fakeprov/plain-model", "fakeprov2/dup-model"]);
        assert_eq!(now(&pi), "fakeprov2/dup-model");
    });
}

#[test]
fn asks_the_callers_check_before_recording_a_choice_that_needs_no_native_write() {
    run(async {
        let (r, _, live) = warmed(Setup::default().config(config("fakeprov/dup-model", "high"))).await;
        let before = writes(&r.pi()).len();
        let asked = Rc::new(Cell::new(0));
        let count = asked.clone();
        let refuses = current(move || {
            count.set(count.get() + 1);
            false
        });
        not_found(live.set_model(pick("fakeprov", "dup-model"), refuses).await);
        assert!(asked.get() > 0);
        // Same model as now: no native write either way, and a refused request must not change who chose it.
        assert_eq!(live.get_state().await.unwrap()["modelSource"], "bot-default");
        not_found(live.set_thinking_level(Some("high"), current(|| false)).await);
        assert_eq!(live.set_model(pick("fakeprov", "dup-model"), yes()).await.unwrap()["modelSource"], "session");
        assert_eq!(writes(&r.pi()).len(), before);
    });
}

#[test]
fn reports_an_unconfirmed_return_to_pis_default_as_uncertain_not_as_an_unavailable_model() {
    run(async {
        // Hold only the write that would restore the native default.
        let holds = script().on_command(|command, _| command["type"] == "set_model" && command["provider"] == "fakeprov");
        let (r, id, _) = warmed(hasty(Setup::pi(holds).config(config("fakeprov2/dup-model", "")))).await;
        let notices = r.notices(&id);
        r.write_config(config("", ""));
        contains(r.fails(&id, &message("b")).await.message(), "no confirmed result");
        // Not the "default is unavailable, keeping the current model" path: that would hide a write that may still land.
        assert!(notices.borrow().is_empty());
        assert_eq!(r.record(&id)["appliedBotDefault"], pi_bot_default_fingerprint(Some("fakeprov2/dup-model"), None));
        uncertain(r.native().set_model(&id, None).await);
    });
}

#[test]
fn does_not_record_a_choice_for_the_session_that_replaced_the_one_it_was_made_for() {
    for via_handle in [true, false] {
        run(async {
            let (held, script) = holding();
            let (r, id, live) = warmed(Setup::pi(script)).await;
            let (native, own) = (r.native(), id.clone());
            let attempt: Promise<()> = go(async move {
                if via_handle {
                    live.set_model(pick("fakeprov2", "dup-model"), yes()).await.map(drop)
                } else {
                    native.set_model(&own, choice("fakeprov2", "dup-model")).await.map(drop)
                }
            });
            until(&held).await;
            // Pi is still checking the provider's credentials when the conversation moves to a new session.
            let next = r.native().new_session(&id).await.unwrap().session_id;
            assert_ne!(next, id);
            release(&held);
            let error = not_found(attempt.await);
            let sessions = records(&r);
            assert!(sessions[&next].get("modelSource").is_none() && sessions[&id].get("modelSource").is_none());
            assert_eq!(r.chosen(&next).await.0, "native");
            assert_eq!(writes(&r.pi()).len(), 1);
            // The write may be in place by now, so the refusal must not say otherwise.
            lacks(error.message(), "nothing was changed");
        });
    }
}

#[test]
fn does_not_record_a_choice_while_pi_already_serves_a_session_the_host_has_not_filed_the_process_under_yet() {
    run(async {
        // Held: the write, and the state read from which the Host learns the new session's id.
        let (write, holds_write) = holding();
        let holds_write = holds_write.command.unwrap();
        let (adoption, switched) = (Held::default(), Cell::new(false));
        let keep = adoption.clone();
        let script = script().on_command(move |command, pi| {
            if command["type"] == "new_session" {
                switched.set(true);
            }
            if holds_write(command, pi) {
                return true;
            }
            let adopts = command["type"] == "get_state" && switched.get() && keep.borrow().is_none();
            if adopts {
                let (pi, command) = (pi.clone(), command.clone());
                *keep.borrow_mut() = Some(Box::new(move || pi.handle(&command)));
            }
            adopts
        });
        let (r, id, live) = warmed(Setup::pi(script)).await;
        let handle = live.clone();
        let attempt = go(async move { handle.set_model(pick("fakeprov2", "dup-model"), yes()).await });
        until(&write).await;
        let (native, own) = (r.native(), id.clone());
        let replacing = go(async move { native.new_session(&own).await.map(|next| next.session_id) });
        until(&adoption).await;
        // Pi has switched; the handle still looks current to the Host.
        assert!(live.is_current());
        release(&write);
        not_found(attempt.await);
        assert!(records(&r)[&id].get("modelSource").is_none());
        release(&adoption);
        let next = replacing.await.unwrap();
        assert_ne!(next, id);
        assert!(records(&r)[&next].get("modelSource").is_none());
    });
}

#[test]
fn sends_no_further_native_write_once_the_process_serves_another_session() {
    run(async {
        // Held here: the lookup of supported levels that comes before a thinking write.
        let (armed, held) = (Rc::new(Cell::new(false)), Held::default());
        let (arms, keep) = (armed.clone(), held.clone());
        let script = script().on_command(move |command, pi| {
            let holds = command["type"] == "get_available_thinking_levels" && arms.get() && keep.borrow().is_none();
            if holds {
                let (pi, command) = (pi.clone(), command.clone());
                *keep.borrow_mut() = Some(Box::new(move || pi.respond(&command, json!({ "levels": ["off", "low", "medium", "high"] }))));
            }
            holds
        });
        let (r, id, _) = warmed(Setup::pi(script)).await;
        let level = r.chosen(&id).await.2;
        assert_ne!(level, "high");
        armed.set(true);
        let (native, own) = (r.native(), id.clone());
        let attempt = go(async move { native.set_thinking_level(&own, Some("high")).await.map(drop) });
        until(&held).await;
        let next = r.native().new_session(&id).await.unwrap().session_id;
        release(&held);
        not_found(attempt.await);
        assert!(writes(&r.pi()).is_empty());
        assert_eq!(r.chosen(&next).await.2, level);
    });
}

#[test]
fn does_not_record_a_choice_whose_requester_stopped_being_current_while_pi_applied_it() {
    run(async {
        let (r, id, live) = warmed(Setup::default().config(config("fakeprov/dup-model", ""))).await;
        let before = records(&r)[&id].clone();
        // Allowed until Pi has taken the write; by then the conversation is bound to another session, say.
        let pi = r.pi();
        let taken = move || pi.sent("set_model").iter().any(|command| command["provider"] == "fakeprov2");
        let check = taken.clone();
        let error = not_found(live.set_model(pick("fakeprov2", "dup-model"), current(move || !check())).await);
        lacks(error.message(), "nothing was changed");
        assert!(taken());
        // The model is the new one and is shown as such; who chose it is not rewritten.
        assert_eq!(records(&r)[&id], before);
        let state = live.get_state().await.unwrap();
        assert_eq!((runs(&state).as_str(), &state["modelSource"]), ("fakeprov2/dup-model", &json!("bot-default")));
    });
}

#[test]
fn stops_applying_a_bot_default_when_the_session_is_replaced_under_it() {
    run(async {
        let (held, script) = holding();
        let r = Setup::pi(script).config(config("fakeprov2/dup-model", "high")).rig().await;
        let id = r.session().await;
        let turn = r.send(&id, &message("hi"));
        until(&held).await;
        let next = r.native().new_session(&id).await.unwrap().session_id;
        release(&held);
        assert_eq!(reason(&refused(turn.await)), "not-found");
        // Neither the effort nor the message went to a session nobody sent them to.
        assert_eq!(writes(&r.pi()), ["set_model"]);
        assert!(r.pi().sent("prompt").is_empty());
        // And neither session is on record as having the default applied.
        let sessions = records(&r);
        assert!(sessions[&id].get("appliedBotDefault").is_none() && sessions[&next].get("appliedBotDefault").is_none());
        // The next message runs normally, in the session the process serves now.
        let again = r.say(&next, "again").await;
        assert_eq!((again.text.as_str(), again.session_id.as_deref()), ("ok", Some(next.as_str())));
        assert_eq!(records(&r)[&next]["appliedBotDefault"], pi_bot_default_fingerprint(Some("fakeprov2/dup-model"), Some("high")));
    });
}
