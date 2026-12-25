//! `tests/codex-picker-catalog.test.ts`: the model list of the settings page,
//! read from the fake Codex CLI of the original tests, and the watch that
//! tells when it no longer holds.
#![cfg(unix)]
use std::cell::Cell;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use tb_config::DeepSeekRead;
use tb_config::model_settings::{CodexPickerCatalogRead, ModelRequest, model_settings};
use tb_config::model_sources::ModelSources;
use tb_engine_api::Engine;
use tb_engine_codex::codex_picker_catalog::{CatalogRequest, CodexPickerCatalog};
use tb_engine_codex::name_watch::{NameWatch, Targets};
use tb_engine_kit::Env;
use tb_js::{Value, json, time};

const ACCOUNT_ROW: &str = "fixture-alpha-model";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    bot: PathBuf,
    env: Env,
    invalidated: Rc<Cell<usize>>,
    catalog: CodexPickerCatalog,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.catalog.dispose();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write(file: &Path, text: &str) {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    options.open(file).unwrap().write_all(text.as_bytes()).unwrap();
}

/// The fake CLI is a Node program; nothing else is on its PATH.
fn node() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|directory| directory.join("node")).find(|node| node.is_file())
}

fn new_catalog(bot: &Path, env: &Env, invalidated: &Rc<Cell<usize>>) -> CodexPickerCatalog {
    let (env, invalidated) = (env.clone(), invalidated.clone());
    CodexPickerCatalog::new(bot.to_str().unwrap(), "fixture-only", move || env.clone(), move || invalidated.set(invalidated.get() + 1))
}

impl Fixture {
    fn new(node: &Path) -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!("tb-picker-{}", tb_js::hash::uuid()));
        let (home, bot, bin) = (root.join("codex"), root.join("bot"), root.join("bin"));
        for directory in [&home, &bot.join("workspace"), &bin] {
            std::fs::create_dir_all(directory).unwrap();
        }
        std::os::unix::fs::symlink(node, bin.join("node")).unwrap();
        write(&bot.join("config.json"), r#"{"engine":"codex","model":"gpt-6-luna"}"#);
        write(&home.join("auth.json"), r#"{"OPENAI_API_KEY":"alpha"}"#);
        let probe = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/fixtures/codex-picker-probe.mjs").canonicalize().unwrap();
        let text = |path: &Path| path.to_str().unwrap().to_owned();
        let env: Env = [
            ("PATH", format!("{}:/usr/bin:/bin", text(&bin))),
            ("HOME", text(&root)),
            ("CODEX_HOME", text(&home)),
            ("CODEX_EXECUTABLE", text(&probe)),
            ("TAROBOT_MODEL_DISCOVERY", "1".to_owned()),
        ]
        .into_iter()
        .collect();
        let invalidated = Rc::default();
        let catalog = new_catalog(&bot, &env, &invalidated);
        Self { root, home, bot, env, invalidated, catalog }
    }

    fn restart(&mut self) {
        self.catalog.dispose();
        self.catalog = new_catalog(&self.bot, &self.env, &self.invalidated);
    }

    fn write(&self, file: &str, text: &str) {
        write(&self.home.join(file), text);
    }

    async fn get(&self, request: CatalogRequest) -> Option<CodexPickerCatalogRead> {
        self.catalog.get("owner", request).await
    }

    async fn listed(&self) -> Option<CodexPickerCatalogRead> {
        self.get(CatalogRequest { refresh: true, ..Default::default() }).await
    }

    async fn settings(&self, patch: Option<Value>, verified: &CodexPickerCatalogRead) -> Value {
        let sources = ModelSources {
            pi: Rc::new(|_| unreachable!("not a Codex list")),
            omp: Rc::new(|_| unreachable!("not a Codex list")),
            deepseek: Rc::new(|_| unreachable!("not a Codex list")),
        };
        let request = ModelRequest {
            state_dir: self.bot.to_str().unwrap().to_owned(),
            engine: Engine::Codex,
            active_turns: Rc::new(|| 0),
            patch,
            cancel: None,
            refresh: false,
            verified: Some(verified.clone()),
            deepseek: DeepSeekRead::Interactive,
            selected_opencode_model: None,
            env: Some(self.env.clone()),
        };
        model_settings(&sources, request).await.unwrap()
    }
}

fn with_fixture<F: Future<Output = ()>>(test: impl FnOnce(Fixture) -> F) {
    let Some(node) = node() else { return eprintln!("skipped: no node") };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        tokio::time::timeout(Duration::from_secs(60), test(Fixture::new(&node))).await.expect("the test hangs");
    });
}

fn choices(read: &CodexPickerCatalogRead) -> Value {
    read.choices.iter().map(|choice| json!({ "id": choice.id, "efforts": choice.efforts })).collect()
}

fn names(read: &CodexPickerCatalogRead, id: &str) -> bool {
    read.choices.iter().any(|choice| choice.id == id)
}

async fn until(is_so: impl Fn() -> bool) {
    for _ in 0..500 {
        if is_so() {
            return;
        }
        time::sleep(10).await;
    }
    panic!("never happened");
}

#[test]
fn an_explicit_max_needs_the_answer_of_the_cli_and_the_file_of_the_user() {
    with_fixture(|f| async move {
        f.write("config.toml", "model_catalog_json = \"owner-models.json\"");
        f.write("probe-mode", "explicit");
        let row =
            |slug: &str, efforts: Value| json!({ "slug": slug, "visibility": "list", "supported_reasoning_levels": [{ "effort": "max" }], "efforts": efforts });
        let models = json!({ "models": [
            row(ACCOUNT_ROW, json!(["low", "high", "max", "ultra", "persistent"])), row("unadvertised", json!(["low"])), row("gpt-5.5", json!(["max"])),
        ] });
        f.write("owner-models.json", &models.to_string());
        let source = f.listed().await.unwrap();
        let expected = json!([
            { "id": "", "efforts": [""] }, { "id": ACCOUNT_ROW, "efforts": ["", "low", "high", "max"] },
            { "id": "unadvertised", "efforts": ["", "low"] }, { "id": "gpt-5.5", "efforts": [""] },
        ]);
        assert_eq!(choices(&source), expected);
        let before = f.settings(None, &source).await;
        let patch = json!({ "revision": before["settings"]["revision"], "model": ACCOUNT_ROW, "effort": "max" });
        assert_eq!(f.settings(Some(patch.clone()), &source).await["settings"]["effort"], "max");
        f.write("owner-models.json", r#"{"models":[]}"#);
        assert!(!(source.current)().await.unwrap());
        assert_eq!(f.settings(Some(patch), &source).await["error"], "model_conflict");
    });
}

#[test]
fn an_explicit_catalog_needs_no_cache_of_the_cli_and_an_edit_ends_it() {
    with_fixture(|f| async move {
        f.write("config.toml", "model_catalog_json = \"owner-models.json\"\n");
        let models = json!({ "models": [
            { "slug": ACCOUNT_ROW, "visibility": "list", "efforts": ["high"] }, { "slug": "gpt-6-luna", "visibility": "hide", "efforts": ["high"] },
        ] });
        f.write("owner-models.json", &models.to_string());
        f.write("probe-mode", "explicit");
        assert!(f.get(CatalogRequest::default()).await.is_none());
        let source = f.listed().await.unwrap();
        assert_eq!(choices(&source), json!([{ "id": "", "efforts": [""] }, { "id": ACCOUNT_ROW, "efforts": ["", "high"] }]));
        assert!((source.current)().await.unwrap());
        assert!(!f.home.join("models_cache.json").exists());
        let settings = f.settings(None, &source).await;
        let patch = json!({ "revision": settings["settings"]["revision"], "model": ACCOUNT_ROW, "effort": "high" });
        let saved = f.settings(Some(patch), &source).await;
        assert_eq!((&saved["settings"]["model"], &saved["settings"]["effort"]), (&json!(ACCOUNT_ROW), &json!("high")));

        f.write("owner-models.json", r#"{"models":[]}"#);
        until(|| f.invalidated.get() > 0).await;
        assert!(!(source.current)().await.unwrap());
        assert!(f.get(CatalogRequest::default()).await.is_none());
    });
}

#[test]
fn an_unchanged_list_is_used_again_after_a_restart_by_the_same_account_only() {
    with_fixture(|mut f| async move {
        let cache = json!({ "fetched_at": time::now_iso(), "models": [ACCOUNT_ROW] }).to_string();
        f.write("models_cache.json", &cache);
        f.write("probe-mode", "cached");
        let result = f.listed().await.unwrap();
        assert!(names(&result, ACCOUNT_ROW));
        assert_eq!(std::fs::read_to_string(f.home.join("models_cache.json")).unwrap(), cache);

        f.restart();
        assert_eq!(f.get(CatalogRequest::default()).await.unwrap().revision, result.revision);
        f.write("auth.json", r#"{"OPENAI_API_KEY":"beta"}"#);
        assert!(f.get(CatalogRequest::default()).await.is_none());
        assert!(!(result.current)().await.unwrap());
        let changed = f.listed().await.unwrap();
        assert!(names(&changed, "fixture-beta-model") && !names(&changed, ACCOUNT_ROW));
    });
}

#[test]
fn a_list_that_failed_or_is_cut_short_is_not_published() {
    for mode in ["error", "partial"] {
        with_fixture(|f| async move {
            f.write("probe-mode", mode);
            assert!(f.listed().await.is_none());
            assert!(f.get(CatalogRequest::default()).await.is_none());
            assert!(!f.bot.join("codex-picker-catalog.json").exists());
        });
    }
}

#[test]
fn an_account_without_an_identity_gets_a_list_for_one_view_and_a_new_check_to_save() {
    with_fixture(|mut f| async move {
        f.write("config.toml", "cli_auth_credentials_store = \"keyring\"\n");
        f.write("probe-mode", "cached");
        let view = |view: &str, refresh, write| CatalogRequest { refresh, write, view: Some(view.to_owned()) };
        let source = f.get(view("fixture-view", true, false)).await.unwrap();
        assert!(names(&source, ACCOUNT_ROW));
        assert!(f.get(CatalogRequest::default()).await.is_none());
        assert!(f.get(view("other-view", false, false)).await.is_none());
        assert!(f.get(view("other-view", false, true)).await.is_none());
        assert!(!f.bot.join("codex-picker-catalog.json").exists());

        let before = f.settings(None, &source).await;
        let verified = f.get(view("fixture-view", false, true)).await.unwrap();
        assert_eq!(verified.revision, source.revision);
        let patch = json!({ "revision": before["settings"]["revision"], "model": ACCOUNT_ROW, "effort": "high" });
        assert_eq!(f.settings(Some(patch), &verified).await["settings"]["model"], ACCOUNT_ROW);
        assert_eq!(std::fs::read_to_string(f.home.join("probe-count")).unwrap().matches("list").count(), 2);

        f.restart();
        assert!(f.get(view("fixture-view", false, false)).await.is_none());
    });
}

/// What `fs.watch` told the original: a write, a replacement and the first
/// appearance of a named file, and nothing about its neighbours.
#[test]
fn the_watch_tells_of_its_files_only() {
    with_fixture(|f| async move {
        let seen: Rc<std::cell::RefCell<Vec<bool>>> = Rc::default();
        let changes = seen.clone();
        let names = ["auth.json", "config.toml"].map(str::to_owned).into();
        let targets = Targets::from([(f.home.to_str().unwrap().to_owned(), names)]);
        let watch = NameWatch::start(&targets, move |renamed| changes.borrow_mut().push(renamed));
        f.write("unrelated.json", "{}");
        time::sleep(150).await;
        assert!(seen.borrow().is_empty());

        f.write("auth.json", r#"{"OPENAI_API_KEY":"written in place"}"#);
        until(|| !seen.borrow().is_empty()).await;
        time::sleep(150).await;
        assert!(!seen.take().contains(&true));

        f.write("auth.next", r#"{"OPENAI_API_KEY":"replaced"}"#);
        std::fs::rename(f.home.join("auth.next"), f.home.join("auth.json")).unwrap();
        until(|| seen.borrow().contains(&true)).await;
        time::sleep(150).await;
        seen.take();
        // The new file is followed as well.
        f.write("auth.json", r#"{"OPENAI_API_KEY":"written again"}"#);
        until(|| !seen.borrow().is_empty()).await;
        time::sleep(150).await;
        seen.take();

        f.write("config.toml", "");
        until(|| seen.borrow().contains(&true)).await;
        time::sleep(150).await;
        seen.take();
        drop(watch);
        time::sleep(20).await;
        f.write("auth.json", "{}");
        time::sleep(150).await;
        assert!(seen.borrow().is_empty());
    });
}
