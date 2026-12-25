//! What the recorded cases of `model_vectors_tests` cannot show: time, noise
//! and readers that overlap. From `tests/cli-model-discovery.test.ts`,
//! `pi-model-discovery`, `antigravity-models`, `kimi-models` and
//! `opencode-executable-and-discovery`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_kit::Env;
use tb_js::{Deferred, JsError, Value, json};

use crate::antigravity_models::{discover_antigravity_models, discover_antigravity_models_with};
use crate::cli_model_discovery::{DiscoveryEngine, discover_cli_models};
use crate::files::CLOCK;
use crate::kimi_models::{read_kimi_configures_hooks, read_kimi_model_config};
use crate::model_choice::CatalogStatus;
use crate::model_sources::{RpcCatalogAnswer, RpcCatalogQuery, RpcCatalogReader};
use crate::omp_model_discovery::discover_omp_models;
use crate::opencode_model_discovery::discover_opencode_models;
use crate::pi_model_discovery::discover_pi_models;
use crate::testing::{Programs, Temp, env, local, temp};

/// A program of its own, written for one test.
fn script(root: &Temp, name: &str, source: &str) -> String {
    let path = root.write(name, &format!("#!/usr/bin/env node\n{source}"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

fn with(name: &str, program: &str) -> Env {
    env(&[("PATH", &std::env::var("PATH").unwrap()), (name, program)])
}

#[test]
fn knows_no_models_without_a_program() {
    local(async {
        for (engine, name) in [(DiscoveryEngine::Claude, "CLAUDE_EXECUTABLE"), (DiscoveryEngine::Codex, "CODEX_EXECUTABLE")] {
            assert!(discover_cli_models(engine, &env(&[("PATH", ""), (name, "/missing/program")]), false, None).await.unwrap().is_none());
        }
        assert!(discover_antigravity_models(&env(&[("PATH", ""), ("ANTIGRAVITY_EXECUTABLE", "/missing/agy")]), false).await.unwrap().is_empty());
        let catalog = discover_opencode_models(&env(&[("PATH", ""), ("OPENCODE_EXECUTABLE", "/missing/opencode")]), None, false, &[]).await.unwrap();
        assert_eq!((catalog.status, catalog.models.len()), (CatalogStatus::Unavailable, 0));
    });
}

#[test]
fn does_not_read_an_endless_answer() {
    local(async {
        let root = temp("noise");
        let noisy = script(
            &root,
            "noisy.mjs",
            "process.stdin.resume(); const line = 'x'.repeat(65536) + '\\n'; for (let i = 0; i < 20; i++) process.stdout.write(line);",
        );
        let started = std::time::Instant::now();
        assert!(discover_cli_models(DiscoveryEngine::Claude, &with("CLAUDE_EXECUTABLE", &noisy), false, None).await.unwrap().is_none());
        assert!(started.elapsed().as_millis() < 3_500);
    });
}

#[test]
fn waits_for_a_slow_antigravity_within_its_time() {
    local(async {
        let root = temp("slow");
        let slow = script(&root, "slow.mjs", "setTimeout(() => console.log('gemini-4-argon-medium\\tGemini 4 Argon (Medium)'), 150);");
        let env = with("ANTIGRAVITY_EXECUTABLE", &slow);
        assert!(discover_antigravity_models_with(&env, true, 40, None).await.unwrap().is_empty());
        let models = discover_antigravity_models_with(&env, true, 5_000, None).await.unwrap();
        assert_eq!(models[0].id, "gemini-4-argon-medium");
    });
}

#[test]
fn reads_only_an_ordinary_kimi_configuration() {
    local(async {
        let home = temp("kimi");
        let read = async || read_kimi_model_config(&env(&[("HOME", home.path())]), None).await;
        home.write(".kimi-code/config.toml", &format!("default_model = \"k3\"\n#{}", "x".repeat(1024 * 1024)));
        assert_eq!(read().await.default_model, None);
        #[cfg(unix)]
        {
            home.write("mine.toml", "default_model = \"k3\"\n");
            std::fs::remove_file(home.join(".kimi-code/config.toml")).unwrap();
            std::os::unix::fs::symlink(home.join("mine.toml"), home.join(".kimi-code/config.toml")).unwrap();
            assert_eq!(read().await.default_model.as_deref(), Some("k3"));
        }
        assert_eq!(read_kimi_model_config(&env(&[("KIMI_CODE_HOME", home.path())]), Some("/none")).await.default_model, None);
    });
}

#[test]
fn tells_whether_the_owner_s_kimi_runs_hooks() {
    local(async {
        let home = temp("kimi-hooks");
        let hooks = async || read_kimi_configures_hooks(&env(&[]), Some(home.path())).await;
        // No file, and one that cannot be read, say nothing.
        assert_eq!(hooks().await, None);
        for (config, expected) in [
            ("default_model = \"k3\"\n", Some(false)),
            ("hooks = []\n", Some(false)),
            ("[[hooks]]\nevent = \"UserPromptSubmit\"\ncommand = \"notify\"\n", Some(true)),
            ("[hooks]\n", Some(true)),
            ("not = = toml", None),
        ] {
            home.write("config.toml", config);
            assert_eq!(hooks().await, expected, "{config}");
        }
    });
}

/// A reader that answers when told, and keeps the questions.
fn held() -> (RpcCatalogReader, Rc<RefCell<Vec<RpcCatalogQuery>>>, Deferred<()>) {
    let (asked, answer) = (Rc::new(RefCell::new(Vec::new())), Deferred::<()>::new());
    let (questions, held) = (asked.clone(), answer.clone());
    let reader: RpcCatalogReader = Rc::new(move |query| {
        questions.borrow_mut().push(query);
        let held = held.promise();
        Box::pin(async move {
            held.await?;
            Ok(RpcCatalogAnswer { models: json!([]), ..RpcCatalogAnswer::default() })
        })
    });
    (reader, asked, answer)
}

#[test]
fn joins_the_readers_of_one_place_and_asks_again_later() {
    local(async {
        let env_with = |home: &str| env(&[("PI_EXECUTABLE", "/fixture/bin/pi"), ("PI_CODING_AGENT_DIR", home)]);
        let (reader, asked, answer) = held();
        let env = env_with("/fixture/pi");
        let read = |env: &Env, place: &str| discover_pi_models(&reader, env, Some(place), false);
        let (first, second) = (read(&env, "/one"), read(&env, "/one"));
        tb_js::next_turn().await;
        assert_eq!(asked.borrow().len(), 1);
        answer.resolve(());
        assert_eq!(first.await.unwrap().status, CatalogStatus::NoModels);
        second.await.unwrap();
        read(&env, "/one").await.unwrap();
        assert_eq!(asked.borrow().len(), 1);
        read(&env, "/two").await.unwrap();
        read(&env_with("/different"), "/one").await.unwrap();
        assert_eq!(asked.borrow().len(), 3);
        CLOCK.set(Some(tb_js::time::now_ms() + 1_001));
        read(&env, "/one").await.unwrap();
        CLOCK.set(None);
        assert_eq!(asked.borrow().len(), 4);
        let query = asked.borrow()[0].clone();
        assert_eq!((query.command.as_str(), query.extra_args, query.cwd.as_str(), query.env), ("/fixture/bin/pi", vec!["--no-mcp"], "/one", env));
    });
}

#[test]
fn keeps_what_omp_said_about_one_model() {
    local(async {
        let home = temp("omp-kept-catalog");
        let asked = Rc::new(Cell::new(0));
        let fails = Rc::new(Cell::new(false));
        let (count, broken) = (asked.clone(), fails.clone());
        let reader: RpcCatalogReader = Rc::new(move |_| {
            count.set(count.get() + 1);
            let failed = broken.get();
            Box::pin(async move {
                if failed {
                    return Err(JsError::new("too slow"));
                }
                let models = json!([{ "provider": "fixture", "id": "one", "name": "One" }]);
                Ok(RpcCatalogAnswer { models, current: Some(("fixture".into(), "one".into())), state: None })
            })
        });
        let env = env(&[("OMP_EXECUTABLE", "/fixture/bin/omp"), ("PI_CODING_AGENT_DIR", home.path())]);
        let read = async |model: Option<&str>, reread: bool| discover_omp_models(&reader, &env, Some("/fixture/project"), reread, model).await.unwrap().status;
        let start = tb_js::time::now_ms();
        let at = |ms: i64| CLOCK.set(Some(start + ms));
        let hour = 60 * 60_000;

        // The answer holds until the files of omp change.
        at(0);
        read(Some("fixture/one"), false).await;
        at(hour);
        assert_eq!(read(Some("fixture/one"), false).await, CatalogStatus::Ready);
        read(Some(""), false).await;
        assert_eq!(asked.get(), 1);
        home.write("models.yml", "providers: {}\n");
        read(Some("fixture/one"), false).await;
        assert_eq!(asked.get(), 2);
        // Who wants the list, and who has just changed something, reads it again.
        at(hour + 2_000);
        read(None, false).await;
        read(Some("fixture/one"), true).await;
        assert_eq!(asked.get(), 4);
        // A model that is not listed is looked for again after a while.
        at(hour + 60_000);
        read(Some("fixture/new"), false).await;
        assert_eq!(asked.get(), 4);
        fails.set(true);
        at(hour + 6 * 60_000);
        assert_eq!(read(Some("fixture/new"), false).await, CatalogStatus::Unavailable);
        at(hour + 6 * 60_000 + 1_000);
        read(Some("fixture/new"), false).await;
        assert_eq!(asked.get(), 6);
        CLOCK.set(None);
    });
}

#[test]
fn joins_a_pending_read_even_beyond_the_kept_answers() {
    local(async {
        for omp in [false, true] {
            let (reader, asked, answer) = held();
            let env = env(&[("PI_EXECUTABLE", "/fixture/bin/pi"), ("OMP_EXECUTABLE", "/fixture/bin/omp")]);
            let status = |index: usize, reread: bool| {
                let place = format!("/fixture/project-{index}");
                let (reader, env) = (reader.clone(), env.clone());
                tb_js::Promise::start(async move {
                    Ok(if omp {
                        discover_omp_models(&reader, &env, Some(&place), reread, None).await?.status
                    } else {
                        discover_pi_models(&reader, &env, Some(&place), reread).await?.status
                    })
                })
            };
            let mut reads: Vec<_> = (0..17).map(|index| status(index, false)).collect();
            tb_js::next_turn().await;
            reads.push(status(0, true));
            tb_js::next_turn().await;
            assert_eq!(asked.borrow().len(), 17);
            answer.resolve(());
            for read in reads {
                assert_eq!(read.await.unwrap(), CatalogStatus::NoModels);
            }
        }
    });
}

#[test]
fn reads_without_a_workspace_in_a_private_empty_place() {
    local(async {
        for failure in [false, true] {
            let place = Rc::new(RefCell::new(String::new()));
            let seen = place.clone();
            let calls = Rc::new(Cell::new(0));
            let counted = calls.clone();
            let reader: RpcCatalogReader = Rc::new(move |query| {
                counted.set(counted.get() + 1);
                assert_ne!(query.cwd, tb_js::path::tmp());
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(std::fs::metadata(&query.cwd).unwrap().permissions().mode() & 0o077, 0);
                }
                assert_eq!(std::fs::read_dir(&query.cwd).unwrap().count(), 0);
                *seen.borrow_mut() = query.cwd;
                Box::pin(async move {
                    if failure { Err(JsError::new("unavailable")) } else { Ok(RpcCatalogAnswer { models: json!([]), ..RpcCatalogAnswer::default() }) }
                })
            });
            let env = env(&[("PI_EXECUTABLE", if failure { "/fixture/a" } else { "/fixture/b" })]);
            let (first, second) = tokio::join!(discover_pi_models(&reader, &env, None, false), discover_pi_models(&reader, &env, None, false));
            assert_eq!(first.unwrap().status, if failure { CatalogStatus::Unavailable } else { CatalogStatus::NoModels });
            second.unwrap();
            assert_eq!(calls.get(), 1);
            assert!(!std::path::Path::new(&*place.borrow()).exists());
        }
    });
}

const LATE: &str = r#"
import { createInterface } from "node:readline";
import { appendFileSync } from "node:fs";
const models = Array.from({ length: 81 }, (_, i) => ({ value: "test/model-" + i }));
const options = model => [
  { id: "model", currentValue: model, options: models },
  { id: "effort", options: model === "test/model-76" ? [{ value: "persistent" }, { value: "max" }, { value: "persistent" }] : [{ value: "low" }] },
];
let first = true;
for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params } = JSON.parse(line);
  const reply = result => console.log(JSON.stringify({ jsonrpc: "2.0", id, result }));
  if (method === "initialize") reply({ protocolVersion: 1 });
  if (method === "session/new") reply({ sessionId: "probe", configOptions: options(models[0].value) });
  if (method === "session/delete") { if (process.env.DELETED) appendFileSync(process.env.DELETED, params.sessionId); reply({}); }
  if (method === "session/set_config_option") {
    if (process.env.SILENT) continue;
    if (process.env.SLOW === "1" && first && params.value === models[1].value) await new Promise(resolve => setTimeout(resolve, 1600));
    first = false;
    reply({ configOptions: options(params.value === models[77].value ? models[76].value : params.value) });
  }
}
"#;

#[test]
fn asks_opencode_about_a_selected_model_first() {
    local(async {
        let root = temp("late");
        let mut env = with("OPENCODE_EXECUTABLE", &script(&root, "late.mjs", LATE));
        let list = discover_opencode_models(&env, Some(root.path()), true, &[]).await.unwrap();
        assert_eq!(list.models.len(), 81);
        assert_eq!(list.models[76].efforts, ["", "max", "persistent"]);
        assert_eq!(list.models[77].efforts, [""], "the model before was echoed");
        assert_eq!(list.models[78].efforts, ["", "low"]);
        env.set("SLOW", "1");
        let partial = discover_opencode_models(&env, Some(root.path()), true, &[]).await.unwrap();
        assert_eq!(partial.models[76].efforts, [""]);
        let focused = discover_opencode_models(&env, Some(root.path()), false, &["test/model-76".to_owned()]).await.unwrap();
        assert_eq!(focused.models[76].efforts, ["", "max", "persistent"]);
        assert_eq!(focused.models[1].efforts, ["", "low"]);
        assert_eq!(partial.models[76].efforts, [""]);
    });
}

#[test]
fn deletes_the_session_of_a_probe_that_ran_out_of_time() {
    local(async {
        let root = temp("silent");
        let mut env = with("OPENCODE_EXECUTABLE", &script(&root, "silent.mjs", LATE));
        env.set("SILENT", "1");
        env.set("DELETED", root.join("deleted.txt"));
        let started = std::time::Instant::now();
        let catalog = discover_opencode_models(&env, Some(root.path()), true, &[]).await.unwrap();
        assert!((9_900..12_000).contains(&started.elapsed().as_millis()));
        assert_eq!((catalog.models.len(), &*catalog.models[0].efforts, &*catalog.models[1].efforts), (81, &["", "low"][..], &[""][..]));
        assert_eq!(root.read("deleted.txt"), "probe");
    });
}

#[test]
fn reads_opencode_through_its_noise() {
    local(async {
        let root = temp("noisy");
        let source = r#"
process.stderr.write("A".repeat(160 * 1024) + "\n");
if (process.argv[2] === "acp") process.exit(1);
process.stdout.write(Array.from({ length: 400 }, (_, i) => "prov" + i + "/model-" + i).join("\n") + "\n", () => process.exit(0));
"#;
        let env = with("OPENCODE_EXECUTABLE", &script(&root, "noisy.mjs", source));
        let catalog = discover_opencode_models(&env, Some(root.path()), true, &[]).await.unwrap();
        assert_eq!((catalog.status, catalog.models.len(), catalog.models[399].id.as_str()), (CatalogStatus::Ready, 400, "prov399/model-399"));
    });
}

#[test]
fn starts_a_program_once_for_overlapping_readers() {
    local(async {
        let programs = Programs::new(&json!({ "claude": { "payload": { "models": [{ "value": "opus" }] } } }), &Value::Null);
        let read = |reread| discover_cli_models(DiscoveryEngine::Claude, &programs.env, reread, None);
        let (first, second) = (read(false), read(true));
        assert!(first.same(&second));
        assert_eq!(first.await.unwrap().unwrap().models[0].id, "opus");
        read(false).await.unwrap();
        assert_eq!(programs.log().lines().filter(|line| line.contains("args")).count(), 1);
        read(true).await.unwrap();
        CLOCK.set(Some(tb_js::time::now_ms() + 300_001));
        read(false).await.unwrap();
        CLOCK.set(None);
        assert_eq!(programs.log().lines().filter(|line| line.contains("args")).count(), 3);
    });
}
