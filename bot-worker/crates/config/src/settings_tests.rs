//! What the recorded cases of `settings_vectors_tests` cannot show: work that
//! overlaps, waits and links. From `tests/persona-settings.test.ts`,
//! `persona-agents`, `effort-settings`, `permissions-settings`,
//! `settings-commit-abort`, `deepseek-model-settings`,
//! `model-discovery-settings` and `speed-modes`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::{Engine, ObservedSpeed, SettingsCancellation, SpeedTier};
use tb_js::json::ValueExt;
use tb_js::{AbortController, Deferred, JsError, Promise, Res, Value, json};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};

use crate::bot_instructions::{bot_instructions_path, prepare_bot_instructions, read_bot_persona};
use crate::deepseek_models::parse_deep_seek_model_catalog;
use crate::effort_settings::{EffortRequest, effort_settings};
use crate::files::{CLOCK, LOG, Step, hooks};
use crate::instance_config::update_instance_config;
use crate::model_settings::{ModelRequest, model_settings};
use crate::model_sources::ModelSources;
use crate::permissions_settings::permission_settings;
use crate::persona_settings::persona_settings;
use crate::settings::{ActiveTurns, DeepSeekRead};
use crate::speed_settings::{SpeedRequest, SpeedSessionBridge, speed_settings};
use crate::testing::{Programs, Temp, env, local, sources, sources_with, temp};

fn idle() -> ActiveTurns {
    turns(0)
}

fn turns(count: usize) -> ActiveTurns {
    Rc::new(move || count)
}

/// The settings of an answer that went well.
fn settings(answer: Res<Value>) -> Value {
    let answer = answer.unwrap();
    answer.prop("settings").unwrap_or_else(|| panic!("{answer}")).clone()
}

fn refused(error: &str) -> Value {
    json!({ "ok": false, "error": error })
}

fn bot(config: Value) -> Temp {
    let root = temp("settings");
    root.write("config.json", &config.to_string());
    root
}

fn saved(root: &Temp) -> Value {
    tb_js::json::parse(&root.read("config.json")).unwrap()
}

/// Holds the lock of the Bot's `config.json` until told to let go.
async fn locked(root: &Temp) -> Deferred<()> {
    let (entered, release) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (inside, held, file) = (entered.clone(), release.clone(), root.join("config.json"));
    tb_js::promise::spawn(async move {
        let hold = move || async move {
            inside.resolve(());
            held.promise().await
        };
        with_file_mutex(&file, hold, FileMutexOptions::default()).await.unwrap();
    });
    entered.promise().await.unwrap();
    release
}

fn off() -> tb_engine_kit::Env {
    env(&[("TAROBOT_MODEL_DISCOVERY", "0"), ("CODEX_HOME", "/none")])
}

fn effort(root: &Temp, engine: Engine, patch: Option<Value>) -> EffortRequest {
    EffortRequest {
        state_dir: root.path().to_owned(),
        engine,
        active_turns: idle(),
        patch,
        cancel: None,
        deepseek: DeepSeekRead::Interactive,
        env: Some(off()),
    }
}

fn model(root: &Temp, engine: Engine, patch: Option<Value>) -> ModelRequest {
    ModelRequest {
        state_dir: root.path().to_owned(),
        engine,
        active_turns: idle(),
        patch,
        cancel: None,
        refresh: false,
        verified: None,
        deepseek: DeepSeekRead::Interactive,
        selected_opencode_model: None,
        env: Some(off()),
    }
}

fn speed(root: &Temp, patch: Option<Value>, bridge: SpeedSessionBridge, cancel: Option<SettingsCancellation>) -> SpeedRequest {
    SpeedRequest {
        state_dir: root.path().to_owned(),
        engine: Engine::Codex,
        active_turns: idle(),
        patch,
        session_bridge: bridge,
        conversation_scoped: false,
        cancel,
        env: Some(off()),
    }
}

async fn persona(root: &str) -> Value {
    settings(persona_settings(root, idle(), None).await)
}

async fn save_persona(root: &str, revision: &Value, text: &str) -> Res<Value> {
    persona_settings(root, idle(), Some(json!({ "revision": revision, "text": text }))).await
}

#[test]
fn keeps_a_private_backup_of_the_persona() {
    local(async {
        let root = temp("persona");
        root.write("config.json", "untouched config");
        let before = settings(persona_settings(root.path(), turns(2), None).await);
        assert_eq!((before.str_prop("text"), &before["activeTurns"]), (Some(""), &json!(2)));
        let next = settings(save_persona(root.path(), &before["revision"], "用中文回答，先结论。").await);
        assert_eq!(settings(save_persona(root.path(), &next["revision"], "").await)["text"], "");
        assert_eq!(read_bot_persona(&root.read("workspace/AGENTS.md.previous")).unwrap(), "用中文回答，先结论。");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(root.join("workspace/AGENTS.md")).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(root.read("config.json"), "untouched config");
    });
}

#[test]
fn accepts_one_of_two_persona_edits_at_a_time() {
    local(async {
        let root = temp("persona");
        let revision = persona(root.path()).await["revision"].clone();
        let (first, second) = tokio::join!(save_persona(root.path(), &revision, "A"), save_persona(root.path(), &revision, "B"));
        let answers = [first.unwrap(), second.unwrap()];
        assert_eq!(answers.iter().filter(|answer| answer["ok"] == true).count(), 1);
        assert!(answers.contains(&refused("persona_conflict")));
        let next = persona(root.path()).await;
        root.write("workspace/AGENTS.md", "edited on host");
        assert_eq!(save_persona(root.path(), &next["revision"], "stale").await.unwrap(), refused("persona_conflict"));
        assert_eq!(root.read("workspace/AGENTS.md"), "edited on host");
    });
}

#[cfg(unix)]
#[test]
fn refuses_links_and_malformed_personas() {
    use std::os::unix::fs::symlink;
    local(async {
        let root = temp("persona");
        let read = async || persona_settings(root.path(), idle(), None).await.unwrap();
        root.write("other.md", "private");
        symlink(root.join("other.md"), root.join("agent.md")).unwrap();
        assert_eq!(read().await, refused("persona_unreadable"));
        std::fs::remove_file(root.join("agent.md")).unwrap();
        std::fs::write(root.join("agent.md"), [0xff, 0xfe]).unwrap();
        assert_eq!(read().await, refused("persona_unreadable"));
        // The start of a service goes on without the instructions, and says why.
        assert_eq!(prepare_bot_instructions(root.path()).await.unwrap(), bot_instructions_path(root.path()));
        assert!(LOG.take()[0].starts_with("Bot instructions need manual repair (persona_unreadable): "));
        std::fs::remove_file(root.join("agent.md")).unwrap();
        // A linked workspace belongs to another Bot or project.
        root.write("shared/AGENTS.md", "private");
        std::fs::remove_dir_all(root.join("workspace")).unwrap();
        symlink(root.join("shared"), root.join("workspace")).unwrap();
        assert_eq!(read().await, refused("persona_unreadable"));
        assert_eq!(root.read("shared/AGENTS.md"), "private");
    });
}

#[test]
fn keeps_the_personas_of_bots_with_one_project_apart() {
    local(async {
        let root = temp("persona");
        root.write("project/AGENTS.md", "Shared project rules");
        for (name, text) in [("one", "Alpha only"), ("two", "Beta only")] {
            root.write(&format!("{name}/config.json"), &json!({ "workspacePath": root.join("project") }).to_string());
            let before = persona(&root.join(name)).await;
            settings(save_persona(&root.join(name), &before["revision"], text).await);
        }
        assert!(root.read("one/workspace/AGENTS.md").contains("Alpha only") && !root.read("two/workspace/AGENTS.md").contains("Alpha only"));
        assert_eq!(root.read("project/AGENTS.md"), "Shared project rules");
    });
}

#[test]
fn counts_the_tasks_that_start_while_a_save_waits_for_the_file() {
    local(async {
        let root = bot(json!({ "engine": "codex", "effort": "high", "approvalMode": "bypass" }));
        let sources = sources();
        let active = Rc::new(Cell::new(0));
        let counted = active.clone();
        let count: ActiveTurns = Rc::new(move || counted.get());
        let before = settings(effort_settings(&sources, effort(&root, Engine::Codex, None)).await);
        let release = locked(&root).await;
        let patch = json!({ "revision": before["revision"], "effort": "low" });
        let saving = effort_settings(&sources, EffortRequest { active_turns: count.clone(), ..effort(&root, Engine::Codex, Some(patch)) });
        let (saved, ()) = tokio::join!(saving, async {
            tb_js::next_turn().await;
            active.set(2);
            release.resolve(());
        });
        let saved = settings(saved);
        assert_eq!((&saved["effort"], &saved["activeTurns"]), (&json!("low"), &json!(2)));

        // Permissions do not change under a running task, not even in the last moment.
        active.set(0);
        let read = async || settings(permission_settings(root.path(), Engine::Codex, count.clone(), None).await);
        let before = read().await;
        let patch = json!({ "revision": before["revision"], "choice": "normal" });
        let started = active.clone();
        let hook = hooks::install(move |step, _| {
            let started = started.clone();
            Box::pin(async move {
                if step == Step::Synced {
                    started.set(1);
                }
                Ok(())
            })
        });
        assert_eq!(permission_settings(root.path(), Engine::Codex, count.clone(), Some(patch.clone())).await.unwrap(), refused("permissions_busy"));
        assert_eq!(active.get(), 1);
        drop(hook);
        assert_eq!(root.names(), ["config.json"]);
        active.set(0);
        assert_eq!(read().await["revision"], before["revision"]);
        assert_eq!(settings(permission_settings(root.path(), Engine::Codex, count.clone(), Some(patch)).await)["choice"], "normal");
    });
}

#[test]
fn stops_a_save_until_the_file_is_replaced() {
    local(async {
        let root = bot(json!({ "engine": "codex", "model": "gpt-6.1-sol", "effort": "medium" }));
        let sources = sources();
        let before = settings(model_settings(&sources, model(&root, Engine::Codex, None)).await);
        for (step, reason) in [(Step::Written, "gateway_call_timeout"), (Step::BeforeSync, "gateway_call_timeout"), (Step::Synced, "gateway_disconnected")] {
            for with_model in [true, false] {
                let controller = AbortController::new();
                let cancel = Some(SettingsCancellation { signal: Some(controller.signal()), ..SettingsCancellation::default() });
                let _hook = hooks::install(move |reached, _| {
                    if reached == step {
                        controller.abort_with(JsError::new(reason));
                    }
                    Box::pin(async { Ok(()) })
                });
                let revision = &before["revision"];
                let answer = if with_model {
                    model_settings(
                        &sources,
                        ModelRequest { cancel, ..model(&root, Engine::Codex, Some(json!({ "revision": revision, "model": "gpt-6-astra" }))) },
                    )
                    .await
                } else {
                    effort_settings(&sources, EffortRequest { cancel, ..effort(&root, Engine::Codex, Some(json!({ "revision": revision, "effort": "high" }))) })
                        .await
                };
                assert_eq!(answer.unwrap_err().message(), reason, "{step:?}");
                assert_eq!(saved(&root), json!({ "engine": "codex", "model": "gpt-6.1-sol", "effort": "medium" }));
                assert_eq!(root.names(), ["config.json"]);
            }
        }
    });
}

/// DeepSeek with a catalog that can change, and a note of each question:
/// `[fresh, interactive, reread]`.
fn deepseek(catalog: &Rc<RefCell<Value>>) -> (ModelSources, Rc<RefCell<Vec<[bool; 3]>>>) {
    let asked = Rc::new(RefCell::new(Vec::new()));
    let (catalog, notes) = (catalog.clone(), asked.clone());
    let sources = sources_with(Rc::new(move |query| {
        notes.borrow_mut().push([query.fresh, query.interactive, query.reread]);
        let answer = parse_deep_seek_model_catalog(&catalog.borrow());
        Box::pin(async move { Ok(answer) })
    }));
    (sources, asked)
}

fn native_catalog() -> Value {
    json!({
        "default": { "provider": "a", "model": "org/model", "reasoningEffort": "medium" }, "routableProviders": ["a", "b"], "failures": [],
        "groups": [
            { "id": "a", "models": [{ "id": "org/model", "reasoning": { "efforts": [{ "id": "off" }, { "id": "medium" }] } }] },
            { "id": "b", "models": [{ "id": "org/model" }] },
        ],
    })
}

#[test]
fn reads_deepseek_again_before_a_change_and_only_then() {
    local(async {
        let root = bot(json!({ "engine": "deepseek", "model": "a/org/model", "effort": "medium", "customField": "keep" }));
        let native = Rc::new(RefCell::new(native_catalog()));
        let (sources, asked) = deepseek(&native);
        let change = async |request: ModelRequest| model_settings(&sources, request).await.unwrap();
        let patch = |revision: &Value, model: &str, effort: &str| Some(json!({ "revision": revision, "model": model, "effort": effort }));
        let before = settings(model_settings(&sources, model(&root, Engine::Deepseek, None)).await);
        assert_eq!(before["catalogStatus"], "ready");
        let same = json!({ "ok": true, "settings": before });
        assert_eq!(change(model(&root, Engine::Deepseek, patch(&before["revision"], "a/org/model", "medium"))).await, same);
        assert_eq!(change(ModelRequest { refresh: true, ..model(&root, Engine::Deepseek, None) }).await, same);
        assert_eq!(change(ModelRequest { deepseek: DeepSeekRead::Short, ..model(&root, Engine::Deepseek, None) }).await, same);
        assert_eq!(asked.take(), [[false, true, false], [false, true, false], [true, true, false], [false, false, false]]);
        let answer = change(model(&root, Engine::Deepseek, patch(&before["revision"], "a/org/model", "off"))).await;
        assert_eq!(answer["settings"]["effort"], "off");
        let before = answer["settings"].clone();
        let bytes = root.read("config.json");
        assert_eq!(change(model(&root, Engine::Deepseek, patch(&before["revision"], "b/org/model", "off"))).await, refused("model_effort_incompatible"));
        native.borrow_mut()["failures"] = json!([{ "message": "private native failure" }]);
        assert_eq!(change(model(&root, Engine::Deepseek, patch(&before["revision"], "b/org/model", ""))).await, refused("model_catalog_unavailable"));
        *native.borrow_mut() = native_catalog();
        native.borrow_mut()["groups"].as_array_mut().unwrap().remove(0);
        assert_eq!(change(model(&root, Engine::Deepseek, patch(&before["revision"], "a/org/model", ""))).await, refused("model_unavailable"));
        assert_eq!(root.read("config.json"), bytes);
        assert_eq!(asked.take(), [[true, true, false]; 4]);
    });
}

#[test]
fn accepts_one_of_a_model_and_an_effort_saved_together() {
    local(async {
        let root = bot(json!({ "engine": "deepseek", "model": "a/org/model", "bus": { "secret": "preserve" } }));
        let (sources, _) = deepseek(&Rc::new(RefCell::new(native_catalog())));
        let before = settings(model_settings(&sources, model(&root, Engine::Deepseek, None)).await);
        let revision = &before["revision"];
        let (first, second) = tokio::join!(
            model_settings(&sources, model(&root, Engine::Deepseek, Some(json!({ "revision": revision, "model": "a/org/model", "effort": "off" })))),
            effort_settings(&sources, effort(&root, Engine::Deepseek, Some(json!({ "revision": revision, "effort": "medium" })))),
        );
        let answers = [first.unwrap(), second.unwrap()];
        assert_eq!(answers.iter().filter(|answer| answer["ok"] == true).count(), 1);
        assert!(answers.iter().any(|answer| answer.str_prop("error").is_some_and(|error| error.ends_with("_conflict"))));
        assert_eq!(saved(&root)["bus"], json!({ "secret": "preserve" }));
        let effort = settings(effort_settings(&sources, effort(&root, Engine::Deepseek, None)).await);
        assert_eq!((&effort["catalogStatus"], &effort["choices"]), (&json!("ready"), &json!(["", "off", "medium"])));
    });
}

#[test]
fn shares_one_deadline_between_settings_that_ask_a_silent_program() {
    local(async {
        let programs = Programs::new(
            &json!({ "codex": { "initialize": { "userAgent": "fake" }, "pages": [], "silent": true }, "claude": { "silent": true } }),
            &Value::Null,
        );
        for (engine, name, asked) in [(Engine::Claude, "opus", 2), (Engine::Codex, "gpt-6.1-sol", 4)] {
            let roots: Vec<_> = (0..4).map(|_| bot(json!({ "engine": engine.as_str(), "model": name, "effort": "high" }))).collect();
            let sources = sources();
            let before = settings(model_settings(&sources, model(&roots[0], engine, None)).await);
            let revision = &before["revision"];
            let env = Some(programs.env.clone());
            let started = std::time::Instant::now();
            let (first, second, third, fourth) = tokio::join!(
                model_settings(&sources, ModelRequest { env: env.clone(), ..model(&roots[0], engine, None) }),
                effort_settings(&sources, EffortRequest { env: env.clone(), ..effort(&roots[1], engine, None) }),
                model_settings(
                    &sources,
                    ModelRequest { env: env.clone(), ..model(&roots[2], engine, Some(json!({ "revision": revision, "model": name, "effort": "low" }))) }
                ),
                effort_settings(
                    &sources,
                    EffortRequest { env: env.clone(), ..effort(&roots[3], engine, Some(json!({ "revision": revision, "effort": "low" }))) }
                ),
            );
            assert!((3_500..8_000).contains(&started.elapsed().as_millis()));
            assert_eq!(settings(first)["choices"], before["choices"]);
            for answer in [second, third, fourth] {
                settings(answer);
            }
            assert!(roots[2..].iter().all(|root| saved(root)["effort"] == "low"));
            // One program for all four: its start and what it was asked.
            assert_eq!(programs.log().lines().count(), asked, "{}", programs.log());
            std::fs::remove_file(programs.root.join("plan.json.log")).unwrap();
        }
    });
}

/// A running session whose answer comes when `answer` is settled.
fn slow_session(answer: &Deferred<Option<ObservedSpeed>>) -> (SpeedSessionBridge, Deferred<()>) {
    let (asked, answer) = (Deferred::new(), answer.clone());
    let noted = asked.clone();
    let get = move || {
        noted.resolve(());
        let answer: Promise<_> = answer.promise();
        Box::pin(answer) as _
    };
    (SpeedSessionBridge { get_speed_state: Some(Rc::new(get)), ..SpeedSessionBridge::default() }, asked)
}

fn commits() -> (Rc<Cell<usize>>, Rc<dyn Fn() -> Box<dyn FnOnce()>>) {
    let count = Rc::new(Cell::new(0));
    let counted = count.clone();
    let start = move || {
        counted.set(counted.get() + 1);
        Box::new(|| {}) as Box<dyn FnOnce()>
    };
    (count, Rc::new(start))
}

#[test]
fn waits_for_a_session_s_speed_only_to_read_it() {
    local(async {
        let root = bot(json!({ "engine": "codex", "model": "gpt-6.2-sol", "codexServiceTier": "priority" }));
        let sources = sources();
        let read = async |bridge| settings(speed_settings(&sources, speed(&root, None, bridge, None)).await);
        let revision = read(SpeedSessionBridge::default()).await["revision"].clone();
        let answer = Deferred::new();
        let (bridge, _) = slow_session(&answer);
        let patch = json!({ "revision": revision, "tier": "default" });
        let started = std::time::Instant::now();
        let (shown, refusal, ()) = tokio::join!(read(bridge.clone()), speed_settings(&sources, speed(&root, Some(patch), bridge, None)), async {
            tb_js::time::sleep(4_500).await;
            let live = ObservedSpeed {
                live: true,
                model: Some("gpt-6.2-sol".to_owned()),
                configured: Some(SpeedTier::Priority),
                effective: Some(SpeedTier::Priority),
                effective_status: Some("active"),
                ..ObservedSpeed::default()
            };
            answer.resolve(Some(live));
        });
        assert!(started.elapsed().as_millis() >= 4_500);
        assert_eq!((&shown["liveObserved"], &shown["effectiveStatus"]), (&json!(true), &json!("active")));
        assert_eq!(refusal.unwrap(), refused("speed_session_unavailable"));
        assert_eq!(saved(&root)["codexServiceTier"], "priority");
    });
}

#[test]
fn refuses_a_speed_that_was_observed_too_long_ago() {
    local(async {
        let root = bot(json!({ "engine": "codex", "model": "gpt-6.2-sol" }));
        let initial = root.read("config.json");
        let sources = sources();
        let before = settings(speed_settings(&sources, speed(&root, None, SpeedSessionBridge::default(), None)).await);
        let release = locked(&root).await;
        let (count, start) = commits();
        let write = |bridge| {
            let cancel = SettingsCancellation { on_commit_start: Some(start.clone()), ..SettingsCancellation::default() };
            speed_settings(&sources, speed(&root, Some(json!({ "revision": before["revision"], "tier": "default" })), bridge, Some(cancel)))
        };
        let answer = Deferred::new();
        answer.resolve(None);
        let (bridge, asked) = slow_session(&answer);
        let (refusal, ()) = tokio::join!(write(bridge.clone()), async {
            asked.promise().await.unwrap();
            // The observation ends and the write joins the queue for the lock.
            tb_js::time::sleep(50).await;
            CLOCK.set(Some(tb_js::time::now_ms() + 4_001));
            release.resolve(());
        });
        assert_eq!(refusal.unwrap(), refused("speed_session_unavailable"));
        assert_eq!((root.read("config.json"), count.get()), (initial, 0));
        assert_eq!(settings(write(bridge).await)["configured"], "default");
        assert_eq!(count.get(), 1);
        CLOCK.set(None);
    });
}

#[test]
fn drops_a_speed_when_the_model_changed_or_the_caller_left() {
    local(async {
        let root = bot(json!({ "engine": "codex", "model": "gpt-6.2-sol" }));
        let sources = sources();
        let before = settings(speed_settings(&sources, speed(&root, None, SpeedSessionBridge::default(), None)).await);
        let patch = json!({ "revision": before["revision"], "tier": "priority" });
        let hold = Deferred::new();
        let (bridge, asked) = slow_session(&hold);
        let (refusal, ()) = tokio::join!(speed_settings(&sources, speed(&root, Some(patch.clone()), bridge, None)), async {
            asked.promise().await.unwrap();
            root.write("config.json", &json!({ "engine": "codex", "model": "gpt-6.2-astra" }).to_string());
            hold.resolve(None);
        });
        assert_eq!(refusal.unwrap(), refused("speed_conflict"));

        let controller = AbortController::new();
        let (count, start) = commits();
        let cancel = SettingsCancellation { signal: Some(controller.signal()), on_commit_start: Some(start), ..SettingsCancellation::default() };
        let (bridge, asked) = slow_session(&Deferred::new());
        let (stopped, ()) = tokio::join!(speed_settings(&sources, speed(&root, Some(patch), bridge, Some(cancel))), async {
            asked.promise().await.unwrap();
            controller.abort_with(JsError::new("gateway_call_timeout"));
        });
        assert_eq!(stopped.unwrap_err().message(), "gateway_call_timeout");
        assert_eq!((count.get(), saved(&root)), (0, json!({ "engine": "codex", "model": "gpt-6.2-astra" })));
    });
}

/// Needs the repository's own packages; without them there is nothing to run.
#[cfg(unix)]
#[test]
fn shares_the_file_with_the_original() {
    let vectors = concat!(env!("CARGO_MANIFEST_DIR"), "/../../vectors");
    let tsx = format!("{vectors}/../../node_modules/.bin/tsx");
    if !std::path::Path::new(&tsx).exists() {
        return;
    }
    local(async {
        let root = bot(json!({ "engine": "codex", "effort": "low", "approvalMode": "bypass", "keep": { "b": 1, "a": 2 } }));
        let sources = sources();
        let mut original = std::process::Command::new(tsx).args([&format!("{vectors}/config-cross.ts"), root.path(), "60"]).spawn().unwrap();
        let mut rounds = 0;
        let status = loop {
            if let Some(status) = original.try_wait().unwrap() {
                break status;
            }
            rounds += 1;
            update_instance_config(root.path(), |config| {
                let done = config.get("portRounds").and_then(Value::as_f64).unwrap_or_default();
                config.insert("portRounds".into(), json!(done + 1.0));
                Ok(())
            })
            .await
            .unwrap();
            let before = settings(effort_settings(&sources, effort(&root, Engine::Codex, None)).await);
            let level = if rounds % 2 == 1 { "high" } else { "medium" };
            settings(effort_settings(&sources, effort(&root, Engine::Codex, Some(json!({ "revision": before["revision"], "effort": level })))).await);
        };
        assert!(status.success());
        let config = saved(&root);
        assert_eq!((&config["originalRounds"], config["portRounds"].as_f64()), (&json!(60), Some(f64::from(rounds))));
        assert_eq!((&config["approvalMode"], &config["effort"]), (&json!("bypass"), &json!(if rounds % 2 == 1 { "high" } else { "medium" })));
        assert_eq!(config["keep"], json!({ "b": 1, "a": 2 }));
        assert_eq!(root.names(), ["config.json"]);
        eprintln!("the port changed the file {rounds} times meanwhile");
    });
}

#[test]
fn speed_save_commits_before_live_apply_and_rejects_stale_writers() {
    local(async {
        for engine in [Engine::Codex, Engine::Claude] {
            let root = bot(json!({"engine":engine.as_str(),"codexServiceTier":"priority","claudeFastMode":true}));
            let sources = sources();
            let applied = Rc::new(Cell::new(0));
            let counter = applied.clone();
            let file = root.join("config.json");
            let bridge = SpeedSessionBridge {
                apply_saved_speed: Some(Rc::new(move |tier, cancel, model| {
                    let saved = tb_js::json::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
                    assert!(saved.prop("_clientSpeedRevision").is_some());
                    if engine == Engine::Codex {
                        assert_eq!(saved["codexServiceTier"], "default");
                    } else {
                        assert_eq!(saved["claudeFastMode"], false);
                    }
                    assert_eq!(tier, SpeedTier::Default);
                    assert!(cancel.is_none() && model.is_none());
                    counter.set(counter.get() + 1);
                    Box::pin(async move {
                        Ok(Ok(ObservedSpeed {
                            live: true,
                            configured: Some(tier),
                            effective: Some(tier),
                            effective_status: Some("off"),
                            fast_mode_state_on: Some(false),
                            ..ObservedSpeed::default()
                        }))
                    })
                })),
                ..SpeedSessionBridge::default()
            };
            let request = |patch| SpeedRequest { engine, active_turns: Rc::new(|| 1), ..speed(&root, patch, bridge.clone(), None) };
            let before = settings(speed_settings(&sources, request(None)).await);
            let patch = json!({"revision":before["revision"],"tier":"default"});
            let result = settings(speed_settings(&sources, request(Some(patch.clone()))).await);
            assert_eq!(result["effective"], "default");
            assert_eq!(result["activeTurns"], 1);
            assert_eq!(result["liveObserved"], true);
            assert_eq!(speed_settings(&sources, request(Some(patch))).await.unwrap(), refused("speed_conflict"));
            assert_eq!(applied.get(), 1);
        }
    });
}
