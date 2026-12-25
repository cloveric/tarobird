//! `tests/deepseek-models.test.ts`, `deepseek-catalog-*.test.ts` and the parts
//! of `deepseek-model-settings.test.ts` about reading. The program is
//! `tests/fixtures/deepseek-models.mjs`, a stand-in run with Node.
use std::path::{Path, PathBuf};

use serde_json::json as value;
use tb_config::deepseek_models::parse_deep_seek_model_catalog;
use tb_config::model_catalog::{ModelCatalogOptions, PreparedDeepSeekCatalog, read_model_catalog};
use tb_engine_api::Engine;
use tb_engine_kit::child::kill_pid;
use tb_engine_kit::resolve_engine_executable;
use tb_js::json::parse;
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};

use super::*;
use crate::deepseek_settings_catalog::{DeepSeekSettingsCatalog, sources};
use crate::deepseek_source_settings::deepseek_source_settings;
use crate::testing::{TempRoot, gone, names, put, read, run, run_paused, text};

fn stand_in() -> String {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/fixtures/deepseek-models.mjs");
    text(&std::fs::canonicalize(file).unwrap())
}

fn catalog() -> Value {
    value!({
        "default": { "provider": "alpha", "model": "family/model", "reasoningEffort": "medium" }, "routableProviders": ["alpha", "beta"], "failures": [],
        "groups": [
            { "id": "alpha", "name": "A", "models": [{ "id": "family/model", "name": "Shared", "reasoning": { "efforts": [{ "id": "off" }, { "id": "medium" }], "defaultEffort": "medium" } }] },
            { "id": "beta", "name": "B", "models": [{ "id": "family/model", "name": "Shared" }] },
        ],
    })
}

struct Fixture {
    root: TempRoot,
    shared: PathBuf,
    workspace: String,
    catalog_home: PathBuf,
    env: Env,
}

/// These need the stand-in to start before its deliberately unanswered query times out.
const HANG_DEADLINE_MS: u64 = 1_500;

fn timing(deadline_ms: u64) -> DeepSeekDiscoveryTiming {
    DeepSeekDiscoveryTiming { deadline_ms: Some(deadline_ms), ..Default::default() }
}

impl Fixture {
    /// `None` without Node, which runs the stand-in.
    fn new(name: &str) -> Option<Self> {
        resolve_engine_executable("node", &Env::current(), Platform::current())?;
        let root = TempRoot::new(name);
        let (shared, workspace) = (root.join("shared"), root.join("workspace"));
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(shared.join("profiles/web")).unwrap();
        put(&root.join("catalog.json"), &stringify(&catalog()));
        put(&root.join("mode"), "");
        let mut env = Env::current();
        env.remove("TAROBOT_HOST_DIR");
        for (name, value) in [
            ("TAROBOT_MODEL_DISCOVERY", "1".to_owned()),
            ("DSH_EXECUTABLE", stand_in()),
            ("DSH_HOME", text(&shared)),
            ("DSH_FIXTURE_CATALOG", text(&root.join("catalog.json"))),
            ("DSH_FIXTURE_TRACE", text(&root.join("trace.jsonl"))),
            ("DSH_FIXTURE_MODE_FILE", text(&root.join("mode"))),
        ] {
            env.set(name, value);
        }
        let catalog_home = root.join("host/deepseek-catalog");
        Some(Self { shared, workspace: text(&workspace), catalog_home, env, root })
    }

    /// With a profile, a plugin and configuration.
    fn full(name: &str) -> Option<Self> {
        let fixture = Self::new(name)?;
        let web = fixture.shared.join("profiles/web");
        put(&web.join("cordis.patch.yml"), "shared profile\n");
        put(&web.join("package.json"), "{\"dependencies\":{\"plugin\":\"1.0.0\"}}\n");
        put(&web.join("node_modules/plugin/package.json"), "{\"version\":\"1.0.0\"}\n");
        put(&web.join("node_modules/plugin/index.js"), "export default 1;\n");
        put(&fixture.shared.join(".credentials.yaml"), "shared credentials\n");
        put(&fixture.shared.join("settings.yaml"), "shared: true\n");
        Some(fixture)
    }

    fn mode(&self, mode: &str) {
        put(&self.root.join("mode"), mode);
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        let trace = std::fs::read_to_string(self.root.join("trace.jsonl")).unwrap_or_default();
        trace.lines().map(|line| parse(line).unwrap()).filter(|event| event["kind"] == kind).collect()
    }

    fn starts(&self) -> Vec<Value> {
        self.events("start")
    }

    async fn read(&self, fresh: bool, timing: DeepSeekDiscoveryTiming) -> DeepSeekModelCatalog {
        discover_deep_seek_models(&self.env, Some(&self.workspace), fresh, timing).await
    }

    /// A new read in the kept home, waited for until its cleanup is over.
    async fn read_kept(&self) -> DeepSeekModelCatalog {
        reset_deep_seek_model_discovery_for_test();
        let result = self.read(false, DeepSeekDiscoveryTiming { catalog_home: Some(text(&self.catalog_home)), ..Default::default() }).await;
        self.settled().await;
        result
    }

    async fn settled(&self) {
        until("the cleanup", || gone(&self.catalog_home.join("catalog.mutex.lock"))).await;
    }

    /// Nothing of this test may outlive it.
    async fn finish(self) {
        until("the end of every child", || self.starts().iter().all(|start| !alive(start))).await;
        self.settled().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn alive(start: &Value) -> bool {
    kill_pid(start["pid"].as_u64().unwrap() as u32, None).is_ok()
}

async fn until(what: &str, test: impl Fn() -> bool) {
    for _ in 0..1_000 {
        if test() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what} did not happen");
}

macro_rules! fixture {
    ($make:expr) => {
        match $make {
            Some(fixture) => fixture,
            None => return,
        }
    };
}

#[test]
fn queries_only_the_public_catalog_on_a_private_copy_and_joins_concurrent_reads() {
    run(async {
        let f = fixture!(Fixture::full("models"));
        let patch = f.shared.join("profiles/web/cordis.patch.yml");
        // As the settings read it.
        let sources = sources();
        let read_catalog = async |env: &Env, cwd: Option<&str>| {
            read_model_catalog(&sources, Engine::Deepseek, env, cwd, false, ModelCatalogOptions::default()).await.unwrap().to_value()
        };
        let (first, second) = tokio::join!(read_catalog(&f.env, Some(&f.workspace)), read_catalog(&f.env, Some(&f.workspace)));
        assert_eq!((first["status"].as_str(), &first), (Some("ready"), &second));
        assert_eq!(
            first["choices"].as_array().unwrap()[..2],
            [
                value!({ "id": "", "label": "alpha / Shared", "provider": "alpha", "modelId": "family/model", "efforts": ["", "off", "medium"] }),
                value!({ "id": "alpha/family/model", "label": "Shared", "provider": "alpha", "modelId": "family/model", "efforts": ["", "off", "medium"] }),
            ]
        );
        let starts = f.starts();
        assert_eq!(starts.len(), 1);
        assert_eq!(f.events("request").iter().map(|event| event["method"].clone()).collect::<Vec<_>>(), ["session/modelCatalog"]);
        assert_ne!(starts[0]["home"], value!(text(&f.shared)));
        assert_eq!(starts[0]["cwd"], value!(f.workspace));
        assert_eq!((read(&patch), read(&f.shared.join(".credentials.yaml"))), ("shared profile\n".into(), "shared credentials\n".into()));
        let mut env = f.env.clone();
        env.set("DSH_EXECUTABLE", text(&f.root.join("missing")));
        assert_eq!(discover_deep_seek_models(&env, Some(&f.workspace), false, Default::default()).await, unavailable());
        env.set("TAROBOT_MODEL_DISCOVERY", "0");
        let off = read_catalog(&env, None).await;
        assert_eq!(off, value!({ "choices": [{ "id": "", "efforts": [""] }], "status": "unavailable", "answered": false }));
        // The temporary home goes with everything in it.
        let home = PathBuf::from(starts[0]["home"].as_str().unwrap());
        until("the end of the home", || gone(home.parent().unwrap())).await;
        f.finish().await;
    });
}

#[test]
fn a_reload_right_after_a_timeout_reads_again_once_the_old_child_is_gone() {
    run(async {
        for fresh in [false, true] {
            reset_deep_seek_model_discovery_for_test();
            let f = fixture!(Fixture::new("reread"));
            f.mode("hang");
            assert_eq!(f.read(false, timing(HANG_DEADLINE_MS)).await, timed_out());
            f.mode("");
            // Immediately, while the timed-out child may still be stopping: no reuse of the failure, no overlap.
            assert_eq!(f.read(fresh, Default::default()).await.status, CatalogStatus::Ready);
            let starts = f.starts();
            assert_eq!((starts.len(), &starts[1]["earlierHomesPresent"], alive(&starts[0])), (2, &value!(0), false));
            f.finish().await;
        }
    });
}

#[test]
fn concurrent_reloads_after_a_failure_join_one_new_read() {
    run(async {
        let f = fixture!(Fixture::new("join"));
        f.mode("hang");
        f.read(false, timing(HANG_DEADLINE_MS)).await;
        f.mode("delay-200");
        let results = tokio::join!(f.read(false, Default::default()), f.read(true, Default::default()), f.read(false, Default::default()));
        assert_eq!([results.0.status, results.1.status, results.2.status], [CatalogStatus::Ready; 3]);
        assert_eq!(f.starts().len(), 2);
        f.finish().await;
    });
}

#[test]
fn an_explicit_refresh_joins_an_unanswered_read_but_never_reuses_an_answer() {
    run(async {
        let f = fixture!(Fixture::new("refresh"));
        f.mode("delay-300");
        let later = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            f.read(true, Default::default()).await
        };
        let (passive, refresh) = tokio::join!(f.read(false, Default::default()), later);
        assert_eq!((passive.status, &passive), (CatalogStatus::Ready, &refresh));
        assert_eq!(f.starts().len(), 1);
        f.read(false, Default::default()).await;
        assert_eq!(f.starts().len(), 1);
        f.read(true, Default::default()).await;
        assert_eq!(f.starts().len(), 2);
        f.finish().await;
    });
}

#[test]
fn does_not_start_another_child_while_the_old_one_is_still_exiting() {
    run(async {
        let f = fixture!(Fixture::new("exiting"));
        f.mode("hang slow-exit");
        f.read(false, timing(HANG_DEADLINE_MS)).await;
        f.mode("");
        // The old child ignores SIGTERM until the kill grace ends; a 20 ms wait cannot see it reclaimed.
        let short = DeepSeekDiscoveryTiming { reclaim_wait_ms: Some(20), ..Default::default() };
        assert_eq!(f.read(true, short).await, timed_out());
        assert_eq!(f.starts().len(), 1);
        let mut status = CatalogStatus::Unavailable;
        for _ in 0..80 {
            status = f.read(true, Default::default()).await.status;
            if status == CatalogStatus::Ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(status, CatalogStatus::Ready);
        let starts = f.starts();
        assert_eq!((starts.len(), &starts[1]["earlierHomesPresent"]), (2, &value!(0)));
        f.finish().await;
    });
}

#[test]
fn a_refresh_and_a_reload_after_a_failure_have_the_longer_budget() {
    run(async {
        let f = fixture!(Fixture::new("budget"));
        f.mode("delay-1200");
        let timing = DeepSeekDiscoveryTiming { deadline_ms: Some(500), refresh_deadline_ms: Some(6_000), ..Default::default() };
        assert_eq!(f.read(false, timing.clone()).await.status, CatalogStatus::Unavailable);
        assert_eq!(f.read(false, timing.clone()).await.status, CatalogStatus::Ready);
        reset_deep_seek_model_discovery_for_test();
        assert_eq!(f.read(true, timing).await.status, CatalogStatus::Ready);
        f.finish().await;
    });
}

#[test]
fn interactive_reads_have_one_deadline_and_a_separate_preparation_on_windows() {
    for platform in [Platform::Darwin, Platform::Linux, Platform::Win32] {
        let timing = deep_seek_interactive_catalog_timing(platform);
        assert_eq!((timing.deadline_ms, timing.refresh_deadline_ms), (Some(30_000), Some(30_000)));
        let preparation = platform.is_windows().then_some(60_000);
        assert_eq!((timing.preparation_deadline_ms, timing.reclaim_wait_ms), (preparation, preparation));
    }
}

#[test]
fn a_cold_launch_keeps_its_query_budget_after_waiting_for_the_mirror() {
    run(async {
        let f = fixture!(Fixture::new("mirror-lock"));
        f.mode("delay-600");
        std::fs::create_dir_all(&f.catalog_home).unwrap();
        let timing = DeepSeekDiscoveryTiming {
            catalog_home: Some(text(&f.catalog_home)),
            preparation_deadline_ms: Some(8_000),
            refresh_deadline_ms: Some(2_500),
            ..Default::default()
        };
        let lock = text(&f.catalog_home.join("catalog"));
        let held = with_file_mutex(
            &lock,
            || async {
                tokio::time::sleep(Duration::from_millis(2_600)).await;
                Ok(())
            },
            FileMutexOptions::default(),
        );
        let (read, held) = tokio::join!(f.read(true, timing), held);
        held.unwrap();
        assert_eq!(read.status, CatalogStatus::Ready);
        assert_eq!(f.starts().len(), 1);
        f.finish().await;
    });
}

#[test]
fn keeps_web_and_desktop_catalogs_separate_and_refuses_an_uninitialized_desktop_home() {
    run(async {
        let f = fixture!(Fixture::new("sources"));
        let (web, fallback, other) = (f.root.join("web-home"), f.root.join(".dsh"), f.root.join("desktop-home"));
        for (home, source, provider) in [(&web, "web", "web"), (&fallback, "desktop", "desktop"), (&other, "desktop", "custom")] {
            let profile = home.join("profiles").join(source);
            put(&profile.join("package.json"), r#"{"dsh":{"profile":{"bundles":["@deepseek-ai/dsh-base","@deepseek-ai/dsh-web-app"]}}}"#);
            put(&profile.join("cordis.patch.yml"), provider);
            let catalog = value!({ "default": { "provider": provider, "model": "fixture" }, "routableProviders": [provider], "failures": [],
                "groups": [{ "id": provider, "models": [{ "id": "fixture", "name": "fixture" }] }] });
            put(&profile.join("catalog.fixture.json"), &stringify(&catalog));
        }
        let mut env = f.env.clone();
        let root = text(f.root.path());
        for (name, value) in [("HOME", root.clone()), ("USERPROFILE", root.clone()), ("DSH_HOME", text(&web))] {
            env.set(name, value);
        }
        env.remove("TAROBOT_DSH_DESKTOP_HOME");
        env.remove("DSH_FIXTURE_CATALOG");
        let read = async |env: &Env, source: DeepSeekConfigSource| {
            let timing = DeepSeekDiscoveryTiming { source: Some(source), catalog_home: Some(text(&f.catalog_home)), ..Default::default() };
            discover_deep_seek_models(env, Some(&root), false, timing).await
        };
        let providers = |catalog: DeepSeekModelCatalog| catalog.models.into_iter().map(|model| model.provider).collect::<Vec<_>>();
        let (a, b) = tokio::join!(read(&env, DeepSeekConfigSource::Web), read(&env, DeepSeekConfigSource::Desktop));
        assert_eq!((providers(a), providers(b)), (vec!["web".to_owned()], vec!["desktop".to_owned()]));
        let mut custom = env.clone();
        custom.set("TAROBOT_DSH_DESKTOP_HOME", text(&other));
        assert_eq!(providers(read(&custom, DeepSeekConfigSource::Desktop).await), ["custom"]);
        put(&web.join("profiles/desktop/package.json"), "{}");
        custom.set("TAROBOT_DSH_DESKTOP_HOME", text(&web));
        let refused = read(&custom, DeepSeekConfigSource::Desktop).await;
        assert_eq!(refused, DeepSeekModelCatalog { source_unavailable: true, ..unavailable() });
        let starts = f.starts();
        let mut patches: Vec<_> = starts.iter().map(|start| start["patchSeen"].as_str().unwrap()).collect();
        patches.sort_unstable();
        assert_eq!(patches, ["custom", "desktop", "web"]);
        let homes: std::collections::HashSet<_> = starts.iter().map(|start| start["home"].as_str().unwrap()).collect();
        assert_eq!(homes.len(), 3);
        assert_eq!(crate::testing::read(&fallback.join("profiles/desktop/cordis.patch.yml")), "desktop");
        f.finish().await;
    });
}

#[test]
fn upgrades_a_joined_background_timeout_once_for_concurrent_settings_readers() {
    run(async {
        let f = fixture!(Fixture::new("upgrade"));
        f.mode("delay-1500");
        let settings = DeepSeekDiscoveryTiming { deadline_ms: Some(8_000), refresh_deadline_ms: Some(8_000), interactive: true, ..Default::default() };
        let later = async |fresh: bool| {
            until("the start", || f.starts().len() == 1).await;
            f.read(fresh, settings.clone()).await
        };
        let (short, model, effort) = tokio::join!(f.read(false, timing(1_000)), later(false), later(true));
        assert_eq!(short.failure_reason, Some(DeepSeekCatalogFailure::Timeout));
        assert_eq!((model.status, &model), (CatalogStatus::Ready, &effort));
        assert_eq!(f.starts().len(), 2);
        f.finish().await;
    });
}

/// The file only a complete mirror writes.
fn mirrored(f: &Fixture) -> f64 {
    let mark = f.catalog_home.join("home/.tarobird-catalog-mirror.json");
    crate::disk::lstat(&text(&mark)).unwrap().mtime_ms
}

#[test]
fn keeps_one_private_home_mirrors_packages_once_and_leaves_no_credentials() {
    run(async {
        let f = fixture!(Fixture::full("kept"));
        let (home, web) = (f.catalog_home.join("home"), f.shared.join("profiles/web"));
        assert_eq!(f.read_kept().await.status, CatalogStatus::Ready);
        let plugin = home.join("profiles/web/node_modules/plugin/index.js");
        assert_eq!(read(&plugin), "export default 1;\n");
        // Copied for the read, removed once its child has exited, with everything
        // else but the package mirror: configuration and what dsh wrote at boot.
        assert_eq!(names(&home), [".tarobird-catalog-mirror.json", "profiles"]);
        assert_eq!(names(&home.join("profiles/web")), [".tarobird-profile-mirror.json", "node_modules"]);
        // The shared home is only read.
        assert_eq!(read(&web.join("cordis.patch.yml")), "shared profile\n");
        assert_eq!(read(&f.shared.join(".credentials.yaml")), "shared credentials\n");
        let first = mirrored(&f);
        let mark = parse(&read(&home.join(".tarobird-catalog-mirror.json"))).unwrap();
        assert_eq!(mark, value!({ "signature": shared_packages_signature(&text(&f.shared), DeepSeekConfigSource::Web).await.unwrap() }));

        // Unchanged packages: only root files are refreshed. The patch the last read's
        // dsh rewrote is the shared one again at boot, and credentials are present for it.
        assert_eq!(f.read_kept().await.status, CatalogStatus::Ready);
        put(&web.join("cordis.patch.yml"), "shared profile v2\n");
        f.read_kept().await;
        assert_eq!(mirrored(&f), first);
        let starts = f.starts();
        assert!(starts.iter().all(|start| start["home"] == value!(text(&home)) && start["credentialsSeen"] == true));
        let seen: Vec<_> = starts.iter().map(|start| start["patchSeen"].as_str().unwrap()).collect();
        assert_eq!(seen, ["shared profile\n", "shared profile\n", "shared profile v2\n"]);

        // An added package, or an updated one, is mirrored.
        put(&web.join("node_modules/plugin2/package.json"), "{}\n");
        f.read_kept().await;
        let second = mirrored(&f);
        assert_ne!(second, first);
        assert_eq!(read(&home.join("profiles/web/node_modules/plugin2/package.json")), "{}\n");
        put(&web.join("node_modules/plugin/package.json"), "{\"version\":\"1.0.1\"}\n");
        put(&web.join("node_modules/plugin/index.js"), "export default 2;\n");
        f.read_kept().await;
        assert_ne!(mirrored(&f), second);
        assert_eq!(read(&plugin), "export default 2;\n");
        f.finish().await;
    });
}

#[test]
fn answers_before_its_child_has_finished_exiting() {
    run(async {
        let f = fixture!(Fixture::full("slow-exit"));
        f.mode("slow-exit");
        let timing = DeepSeekDiscoveryTiming { catalog_home: Some(text(&f.catalog_home)), ..Default::default() };
        assert_eq!(f.read(false, timing).await.status, CatalogStatus::Ready);
        // The child ignores SIGTERM; it is still being stopped when the answer arrives.
        assert!(alive(&f.starts()[0]));
        f.finish().await;
    });
}

#[test]
fn reads_one_at_a_time_in_the_shared_home_with_a_budget_each() {
    run(async {
        let f = fixture!(Fixture::full("one-at-a-time"));
        let other = text(&f.root.join("other"));
        std::fs::create_dir_all(&other).unwrap();
        f.mode("delay-1200");
        let timing = DeepSeekDiscoveryTiming { interactive: true, catalog_home: Some(text(&f.catalog_home)), ..timing(5_000) };
        let (a, b) = tokio::join!(f.read(false, timing.clone()), discover_deep_seek_models(&f.env, Some(&other), false, timing));
        assert_eq!([a.status, b.status], [CatalogStatus::Ready; 2]);
        let starts = f.starts();
        assert_eq!(starts.iter().map(|start| start["overlapped"].clone()).collect::<Vec<_>>(), [false, false]);
        let mut places: Vec<_> = starts.iter().map(|start| start["cwd"].as_str().unwrap()).collect();
        places.sort_unstable();
        assert_eq!(places, [&other, &f.workspace]);
        f.finish().await;
    });
}

#[cfg(unix)]
#[test]
fn keeps_a_linked_directory_and_drops_the_packages_of_another_home() {
    run(async {
        let mut f = fixture!(Fixture::full("links"));
        // A plugin the owner develops elsewhere and linked into the profile's root.
        let dev = f.root.join("dev-plugin");
        put(&dev.join("index.js"), "export default 2;\n");
        std::os::unix::fs::symlink(&dev, f.shared.join("profiles/web/dev-plugin")).unwrap();
        let link = f.catalog_home.join("home/profiles/web/dev-plugin");
        for _ in 0..2 {
            assert_eq!(f.read_kept().await.status, CatalogStatus::Ready);
            // The second read only refreshes root files; the link must still be there for dsh to load.
            assert_eq!(std::fs::canonicalize(&link).unwrap(), dev);
        }
        let packages = f.catalog_home.join("home/profiles/web/node_modules");
        assert!(packages.join("plugin").is_dir());

        let bare = f.root.join("bare");
        std::fs::create_dir_all(&bare).unwrap();
        f.env.set("DSH_HOME", text(&bare));
        assert_eq!(f.read_kept().await.status, CatalogStatus::Ready);
        // dsh would load the plugins of the home read before; this home has none.
        assert!(gone(&packages));
        // Reading the first home again mirrors it again.
        f.env.set("DSH_HOME", text(&f.shared));
        assert_eq!(f.read_kept().await.status, CatalogStatus::Ready);
        assert!(packages.join("plugin/package.json").is_file());
        f.finish().await;
    });
}

#[test]
fn removes_abandoned_temporary_homes_and_only_those() {
    let root = TempRoot::new("abandoned");
    let old = std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60);
    let names = ["tarobird-dsh-catalog-aaaaaa", "tarobird-dsh-catalog-bbbbbb", "tarobird-other-cccccc"];
    let [abandoned, recent, unrelated] = names.map(|name| root.join(name));
    for directory in [&abandoned, &recent, &unrelated] {
        put(&directory.join("home/.credentials.yaml"), "copy\n");
        if directory != &recent {
            std::fs::File::open(directory).unwrap().set_modified(old).unwrap();
        }
    }
    home::remove_abandoned_homes(&text(root.path()));
    assert!(gone(&abandoned) && recent.is_dir() && unrelated.is_dir());
}

#[test]
fn reads_only_a_small_file_that_does_not_change() {
    run(async {
        let root = TempRoot::new("bounds");
        let file = root.join("settings.yaml");
        put(&file, "synthetic config");
        let name = text(&file);
        assert_eq!(read_deep_seek_catalog_config(&name).await.unwrap(), b"synthetic config");
        assert!(read_deep_seek_catalog_config(&text(root.path())).await.is_err());
        assert!(read_deep_seek_catalog_config(&text(&root.join("missing"))).await.unwrap_err().has_code("ENOENT"));
        // It grows after the first look.
        let grown = home::read_config(&name, || std::fs::write(&file, vec![0; 3 * 1024 * 1024]).unwrap()).unwrap_err();
        assert_eq!(grown.message, "catalog_config_unavailable");
        assert_eq!(read_deep_seek_catalog_config(&name).await.unwrap_err().message(), "catalog_config_unavailable");
    });
}

async fn holds(prepared: &PreparedDeepSeekCatalog, workspace: &str, source: Option<DeepSeekConfigSource>) -> bool {
    (prepared.current)(workspace, source).await.unwrap()
}

fn prepared_fixture(name: &str) -> Option<(Fixture, DeepSeekSettingsCatalog, String)> {
    let f = Fixture::new(name)?;
    let models = |second: &str| value!({ "default": { "provider": "a", "model": "first" }, "routableProviders": ["a"], "failures": [], "groups": [{ "id": "a", "models": [{ "id": "first" }, { "id": second }] }] });
    put(&f.root.join("catalog.json"), &stringify(&models("second")));
    put(&f.root.join("config.json"), &stringify(&value!({ "engine": "deepseek", "workspacePath": f.workspace })));
    let catalog = DeepSeekSettingsCatalog::new(text(f.root.path()), f.env.clone());
    let workspace = f.workspace.clone();
    Some((f, catalog, workspace))
}

#[test]
fn a_prepared_catalog_holds_until_the_models_or_the_profile_change() {
    run(async {
        let (f, reads, workspace) = fixture!(prepared_fixture("prepared"));
        let refresh = value!({ "refresh": true });
        let first = reads.get(&reads.prepare(&refresh).await.unwrap()).unwrap();
        assert_eq!(first.catalog.status, Some(CatalogStatus::Ready));
        let second = reads.get(&reads.prepare(&refresh).await.unwrap()).unwrap();
        // An equal answer of a later refresh keeps the first one usable.
        assert!(holds(&first, &workspace, None).await && holds(&second, &workspace, Some(DeepSeekConfigSource::Web)).await);
        assert!(!holds(&first, "/elsewhere", None).await && !holds(&first, &workspace, Some(DeepSeekConfigSource::Desktop)).await);

        let source = f.root.join("catalog.json");
        put(&source, &read(&source).replace("second", "other"));
        let third = reads.get(&reads.prepare(&refresh).await.unwrap()).unwrap();
        assert!(!holds(&second, &workspace, None).await && holds(&third, &workspace, None).await);
        put(&f.shared.join("settings.yaml"), "{}");
        assert!(!holds(&third, &workspace, None).await);

        assert_eq!(f.starts().len(), 3);
        // Without a refresh the last answer is used, unless another model is asked for.
        put(&f.shared.join("settings.yaml"), "{ }");
        for (input, starts) in [
            (value!({ "refresh": true }), 4),
            (value!({ "refresh": false, "short": true }), 4),
            (value!({ "refresh": false, "model": " ", "effort": "" }), 4),
            (value!({ "refresh": false, "model": "a/other" }), 5),
        ] {
            reads.prepare(&input).await.unwrap();
            assert_eq!(f.starts().len(), starts, "{input}");
        }
        assert!(reads.prepare(&value!({ "refresh": true, "other": 1 })).await.is_err());
        f.finish().await;
    });
}

/// `tests/deepseek-model-transport.test.ts`
#[test]
fn bounds_a_short_waiter_without_touching_the_shared_read_it_joined() {
    run_paused(async {
        let root = TempRoot::new("short-waiter");
        put(&root.join("config.json"), r#"{"engine":"deepseek"}"#);
        let state = text(root.path());
        let mut env = Env::new();
        for (name, value) in [("DSH_HOME", text(&root.join("dsh"))), ("DSH_EXECUTABLE", "/fixture/no/such/dsh".to_owned())] {
            env.set(name, value);
        }
        // An interactive read that has not answered yet.
        let key = context(&env, Some(&path::join(&[&state, "workspace"])), DeepSeekConfigSource::Web, None).await.unwrap().key;
        let entry = Rc::new(Entry {
            query_budget: DEEPSEEK_CATALOG_QUERY_MS,
            answer: Deferred::new(),
            answered: Cell::new(false),
            status: Cell::new(None),
            expires: Cell::new(0),
            verified: RefCell::default(),
            reclaimed: Deferred::new(),
        });
        CACHE.with_borrow_mut(|cache| cache.insert(key, entry.clone()));

        let reads = DeepSeekSettingsCatalog::new(state, env);
        let (start, long, short) = (tokio::time::Instant::now(), value!({ "refresh": true }), value!({ "refresh": true, "short": true }));
        let user = async {
            let id = reads.prepare(&short).await.unwrap();
            assert_eq!(start.elapsed().as_millis() as u64 / 10, DEEPSEEK_CATALOG_REFRESH_DEADLINE_MS / 10);
            assert_eq!(
                reads.get(&id).unwrap().catalog.to_value(),
                value!({ "choices": [{ "id": "", "efforts": [""] }], "status": "unavailable", "answered": false, "failureReason": "timeout" })
            );
            entry.answer.resolve(parse_deep_seek_model_catalog(&catalog()));
            id
        };
        let (long, id) = tokio::join!(reads.prepare(&long), user);
        assert_eq!(reads.get(&long.unwrap()).unwrap().catalog.status, Some(CatalogStatus::Ready));
        assert_eq!(reads.get(&id).unwrap().catalog.status, Some(CatalogStatus::Unavailable));
        // An unavailable list stays valid for its own Bot; both go after half a minute.
        assert!(holds(&reads.get(&id).unwrap(), &text(&root.join("workspace")), None).await);
        tokio::time::sleep(Duration::from_millis(30_001)).await;
        assert!(reads.get(&id).is_none());
        reset_deep_seek_model_discovery_for_test();
    });
}

#[test]
fn renews_a_nearly_expired_answer_without_extending_its_life() {
    run(async {
        let (f, reads, workspace) = fixture!(prepared_fixture("expiry"));
        let initial = reads.get(&reads.prepare(&value!({ "refresh": true })).await.unwrap()).unwrap();
        CLOCK_AHEAD.set(29_500);
        let renewed = reads.get(&reads.prepare(&value!({ "refresh": false })).await.unwrap()).unwrap();
        assert_eq!(f.starts().len(), 2);
        CLOCK_AHEAD.set(40_000);
        assert!(!holds(&initial, &workspace, None).await && holds(&renewed, &workspace, None).await);
        CLOCK_AHEAD.set(70_000);
        assert!(!holds(&renewed, &workspace, None).await);
        CLOCK_AHEAD.set(0);
        f.finish().await;
    });
}

#[test]
fn a_change_of_source_is_checked_and_starts_from_its_defaults() {
    run(async {
        let root = TempRoot::new("source-settings");
        let (state, web, desktop) = (root.join("bot"), root.join("web"), root.join("desktop"));
        let (file, state_dir) = (state.join("config.json"), text(&state));
        let mut env = Env::new();
        for (name, value) in [("HOME", text(&root.join("none"))), ("DSH_HOME", text(&web)), ("TAROBOT_DSH_DESKTOP_HOME", text(&desktop))] {
            env.set(name, value);
        }
        let config = value!({ "engine": "deepseek", "model": "a/m", "effort": "high", "customField": "keep" });
        put(&file, &stringify(&config));
        std::fs::create_dir_all(web.join("profiles")).unwrap();
        let get = async || deepseek_source_settings(&state_dir, &env, None).await.unwrap();
        let set = async |source: &str, revision: &Value| {
            deepseek_source_settings(&state_dir, &env, Some(&value!({ "source": source, "revision": revision }))).await.unwrap()
        };

        let before = get().await;
        let revision = before["settings"]["revision"].clone();
        assert_eq!(revision, value!(hash::sha256_hex("[\"web\",null]")));
        assert_eq!(before, value!({ "ok": true, "settings": { "source": "web", "revision": revision, "available": true } }));
        assert_eq!(set("desktop", &revision).await, value!({ "ok": false, "error": "deepseek_desktop_source_unavailable" }));
        assert_eq!(set("web", &revision).await, before);
        assert_eq!(parse(&read(&file)).unwrap(), config);

        put(&desktop.join("profiles/desktop/package.json"), r#"{"dsh":{"profile":{"bundles":["x"]}}}"#);
        assert_eq!(set("desktop", &value!("0".repeat(64))).await, value!({ "ok": false, "error": "deepseek_source_conflict" }));
        let changed = set("desktop", &revision).await;
        assert_eq!((&changed["settings"]["source"], &changed["settings"]["available"]), (&value!("desktop"), &value!(true)));
        assert_ne!(changed["settings"]["revision"], revision);
        assert_eq!(get().await, changed);
        let written = parse(&read(&file)).unwrap();
        let keys: Vec<_> = written.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["engine", "customField", "deepseekConfigSource", "_deepseekSourceRevision", "_clientEffortRevision"]);
        assert_eq!(written["_deepseekSourceRevision"], written["_clientEffortRevision"]);

        assert!(deepseek_source_settings(&state_dir, &env, Some(&value!({ "source": "web" }))).await.is_err());
        put(&file, r#"{"engine":"codex"}"#);
        assert_eq!(get().await, value!({ "ok": false, "error": "deepseek_source_wrong_engine" }));
        put(&file, "{");
        assert_eq!(get().await, value!({ "ok": false, "error": "deepseek_source_config_unreadable" }));
    });
}
