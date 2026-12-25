//! `tests/deepseek-harness-host.test.ts`
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json as value;
use tb_engine_kit::Platform;
use tb_engine_kit::child::fake::FakeChild;
use tb_js::json::{self, ValueExt};
use tb_js::{Deferred, re};

use super::connectors::{SyncInput, sync_shared_mcp_connector_connections};
use super::home::prepare_on;
use super::*;
use crate::testing::{TempRoot, gone, is_link, mode, put, read, run, text};

const SEARCH_PLUGIN_NAME: &str = "deepseek-harness-web-search-plugin";
const LEGACY_SEARCH_PLUGIN_NAME: &str = "tarocub-deepseek-harness-plugin";

/// Names no installed program: a test that forgot to replace a start must fail
/// to start anything rather than reach a real engine.
const NO_PROGRAM: &str = "/fixture/no/such/dsh";

type Messages = Rc<RefCell<Vec<String>>>;

fn recorder() -> (Messages, Option<OnDiagnostic>) {
    let messages = Messages::default();
    let sink = messages.clone();
    (messages, Some(Rc::new(move |message| sink.borrow_mut().push(message.to_owned()))))
}

/// A shared home with settings, credentials and a web profile.
fn shared_home(root: &TempRoot) -> PathBuf {
    let shared = root.join("shared");
    std::fs::create_dir_all(shared.join("profiles/web")).unwrap();
    put(&shared.join("settings.yaml"), "{}\n");
    put(&shared.join(".credentials.yaml"), "{}\n");
    shared
}

fn options(shared: &Path, root: &TempRoot) -> PrepareDeepSeekHarnessHomeOptions {
    PrepareDeepSeekHarnessHomeOptions { shared_home: text(shared), state_dir: text(&root.join("instance")), ..Default::default() }
}

fn search_mcp(root: &TempRoot) -> Option<DeepSeekHarnessSearchMcp> {
    Some(DeepSeekHarnessSearchMcp { command: "node".into(), args: vec!["search.js".into()], cwd: text(root.path()) })
}

async fn prepare(options: &PrepareDeepSeekHarnessHomeOptions) -> PreparedDeepSeekHarnessHome {
    prepare_deep_seek_harness_home(options.clone()).await.unwrap()
}

fn office_reader(answer: impl Fn(&str) -> Res<String> + 'static) -> Option<ReadOfficeConfig> {
    Some(Rc::new(move |home| {
        let answer = answer(&home);
        Box::pin(async move { answer })
    }))
}

const PLUGIN_PATCH: &str = "- insert:
    - id: mcp-cctb-search
      name: '@deepseek-ai/dsh-mcp-client'
      config:
        serverName: cctb_search
        args:
          - ./dist/search-mcp.js
";

fn claims() -> Value {
    value!({ "version": "0.2.0", "tarocub": { "searchMcp": true, "searchMcpProtocol": 1, "searchMcpEntrypoint": "./dist/search-mcp.js" } })
}

fn install_search_plugin(shared: &Path, name: &str, manifest: &Value, entrypoint: bool, patch: Option<&str>) {
    let package = shared.join("profiles/web/node_modules").join(name);
    let mut full = value!({ "name": name, "dsh": { "bundle": { "patch": "./cordis.patch.yml" } } });
    for (key, value) in manifest.as_object().unwrap() {
        full[key] = value.clone();
    }
    put(&package.join("package.json"), &json::stringify_pretty(&full));
    if entrypoint {
        put(&package.join("dist/search-mcp.js"), "export {};\n");
    }
    if let Some(patch) = patch {
        put(&package.join("cordis.patch.yml"), patch);
    }
}

#[test]
fn adds_mac_office_defaults_only_after_composing_the_private_home() {
    run(async {
        let root = TempRoot::new("office-home");
        let shared = root.join("shared");
        std::fs::create_dir_all(shared.join("profiles/web")).unwrap();
        put(&shared.join(".credentials.yaml"), "fixture: synthetic\n");
        let shared_patch = "- id: office-kit\n  config:\n    timeoutMs: 19000\n";
        put(&shared.join("cordis.patch.yml"), shared_patch);
        let expected_home = text(&root.join("instance/dsh-home"));
        let reads = Rc::new(Cell::new(0));
        let count = reads.clone();
        let options = PrepareDeepSeekHarnessHomeOptions {
            read_office_config: office_reader(move |home| {
                count.set(count.get() + 1);
                assert_eq!(home, expected_home);
                let existing = read(&Path::new(home).join("cordis.patch.yml"));
                assert!(existing.contains(shared_patch.trim()) && !existing.contains("fontDirectories"));
                Ok("- id: office-kit\n  name: '@deepseek-ai/dsh-office-kit'\n  config:\n    timeoutMs: 19000\n    maxReaders: 3\n    outputDirectory: !!js dshHomePath('office-kit', 'custom')\n".into())
            }),
            ..options(&shared, &root)
        };
        let prepared = prepare_on(Platform::Darwin, options.clone()).await.unwrap();
        let patch_path = Path::new(&prepared.patch_path);
        let patch = read(patch_path);
        assert_eq!((reads.get(), prepared.office_tool_timeout_ms), (1, Some(600_000)));
        for part in ["fontDirectories:", "maxReaders: 3", "timeoutMs: 19000", "!!js"] {
            assert!(patch.contains(part), "{part}");
        }
        assert!(!re!("Group Containers|FontCache").test(&patch));
        if !cfg!(windows) {
            assert_eq!(mode(patch_path), 0o600);
        }
        assert_eq!(read(&shared.join("cordis.patch.yml")), shared_patch);
        // Rebuilding the home must not feed our previous override back into the dump.
        prepare_on(Platform::Darwin, options).await.unwrap();
        assert_eq!(read(patch_path).matches("fontDirectories:").count(), 1);
    });
}

#[test]
fn does_not_inspect_or_patch_office_fonts_elsewhere() {
    run(async {
        for platform in [Platform::Win32, Platform::Linux] {
            let root = TempRoot::new("office-other");
            let options =
                PrepareDeepSeekHarnessHomeOptions { read_office_config: office_reader(|_| panic!("must not run")), ..options(&shared_home(&root), &root) };
            let prepared = prepare_on(platform, options).await.unwrap();
            assert_eq!(prepared.office_tool_timeout_ms, None);
            assert!(!read(Path::new(&prepared.patch_path)).contains("fontDirectories"));
        }
    });
}

#[test]
fn retains_existing_settings_and_reports_only_a_sanitized_inspection_failure() {
    run(async {
        let root = TempRoot::new("office-failure");
        let (messages, on_diagnostic) = recorder();
        let options = PrepareDeepSeekHarnessHomeOptions {
            on_diagnostic,
            read_office_config: office_reader(|_| Err(JsError::new("PRIVATE_CONFIG_SENTINEL"))),
            ..options(&shared_home(&root), &root)
        };
        let prepared = prepare_on(Platform::Darwin, options).await.unwrap();
        assert_eq!(prepared.office_tool_timeout_ms, Some(600_000));
        assert_eq!(*messages.borrow(), ["DeepSeek Office font defaults could not be inspected; existing Office settings were retained."]);
        assert!(!re!("fontDirectories|PRIVATE_CONFIG_SENTINEL").test(&read(Path::new(&prepared.patch_path))));
    });
}

#[cfg(unix)]
#[test]
fn isolates_mutable_settings_and_the_profile_while_linking_shared_credentials() {
    run(async {
        let root = TempRoot::new("home");
        let shared = root.join("shared");
        let instructions = root.join("agent.md");
        put(&shared.join("profiles/web/package.json"), "{}\n");
        put(&shared.join("settings.yaml"), "theme: dark\n");
        put(&shared.join(".credentials.yaml"), "secret: never-copy-me\n");
        put(&instructions, "Persistent bot instructions\n");
        let mut options = PrepareDeepSeekHarnessHomeOptions {
            instructions_path: Some(text(&instructions)),
            app_plugin_path: Some("/Applications/Taro Cub/deepseek-app-plugin.js".into()),
            ..options(&shared, &root)
        };
        let prepared = prepare(&options).await;
        let home = Path::new(&prepared.home);

        assert_eq!(home, root.join("instance/dsh-home"));
        let patch = read(Path::new(&prepared.patch_path));
        assert!(patch.contains("\n- insert:\n    - id: tarocub-native-app-tools\n      name: \"/Applications/Taro Cub/deepseek-app-plugin.js\"\n"));
        assert!(gone(&shared.join("cordis.patch.yml")));
        assert!(is_link(&home.join(".credentials.yaml")) && is_link(&home.join("AGENTS.md")));
        assert!(!is_link(&home.join("settings.yaml")));
        assert_eq!(read(&home.join("settings.yaml")), "theme: dark\n");
        assert!(home.join("profiles/web").symlink_metadata().unwrap().is_dir());
        assert!(home.join("profiles/web/package.json").symlink_metadata().unwrap().is_file());
        assert_eq!(home.join(".credentials.yaml").read_link().unwrap(), shared.join(".credentials.yaml"));
        assert_eq!(home.join("AGENTS.md").read_link().unwrap(), instructions);

        put(&home.join("settings.yaml"), "model: bot-only\n");
        put(&shared.join("settings.yaml"), "theme: light\n");
        prepare(&options).await;
        assert_eq!(read(&home.join("settings.yaml")), "theme: light\n");
        assert_eq!(read(&shared.join("settings.yaml")), "theme: light\n");

        // Without instructions a link from an earlier start goes away.
        options.instructions_path = None;
        prepare(&options).await;
        assert!(gone(&home.join("AGENTS.md")) && instructions.exists());
    });
}

#[test]
fn switches_configuration_homes_while_retaining_only_the_bots_sessions_and_attachments() {
    run(async {
        let root = TempRoot::new("private-sources");
        let (web, desktop) = (root.join("web"), root.join("desktop"));
        for (home, source) in [(&web, "web"), (&desktop, "desktop")] {
            let profile = home.join("profiles").join(source);
            put(&profile.join(format!("node_modules/{source}-plugin/index.js")), &format!("// {source} plugin"));
            put(&profile.join("package.json"), r#"{"dsh":{"profile":{"bundles":["@deepseek-ai/dsh-web-app"]}}}"#);
            put(&profile.join("cordis.patch.yml"), &format!("# {source} provider\n[]\n"));
            put(&home.join(".credentials.yaml"), &format!("{source} credentials"));
            put(&home.join("sessions/native-only"), source);
        }
        let from_web = options(&web, &root);
        let from_desktop = PrepareDeepSeekHarnessHomeOptions { source: Some(DeepSeekConfigSource::Desktop), ..options(&desktop, &root) };
        let legacy = PathBuf::from(prepare(&from_web).await.home);
        put(&legacy.join("sessions/existing"), "bot history");
        put(&legacy.join("attachments/existing"), "bot attachment");
        put(&legacy.join("storages/provider-cache"), "web cache");

        let switched = PathBuf::from(prepare(&from_desktop).await.home);
        assert_eq!(read(&switched.join("sessions/existing")), "bot history");
        assert_eq!(read(&switched.join("attachments/existing")), "bot attachment");
        assert!(gone(&switched.join("sessions/native-only")) && gone(&switched.join("storages/provider-cache")));
        let runtime_profile = switched.join("profiles/web");
        assert!(read(&runtime_profile.join("cordis.patch.yml")).contains("desktop provider"));
        assert_eq!(read(&runtime_profile.join("node_modules/desktop-plugin/index.js")), "// desktop plugin");
        assert!(gone(&runtime_profile.join("node_modules/web-plugin")));
        put(&switched.join("sessions/new"), "desktop turn");
        put(&switched.join(".credentials.yaml"), "private change");
        assert_eq!(read(&desktop.join(".credentials.yaml")), "desktop credentials");
        assert_eq!(read(&legacy.join("sessions/new")), "desktop turn");

        assert_eq!(PathBuf::from(prepare(&from_desktop).await.home), switched);
        assert_eq!(read(&switched.join(".credentials.yaml")), "desktop credentials");
        let other = PrepareDeepSeekHarnessHomeOptions { state_dir: text(&root.join("other-bot")), ..from_desktop.clone() };
        let second = PathBuf::from(prepare(&other).await.home);
        assert!(gone(&second.join("sessions/new")));
        // The name of the desktop home is part of what another worker finds.
        assert_eq!(second.file_name(), switched.file_name());
        let digest = tb_js::hash::sha256_hex(text(&desktop));
        assert_eq!(second.file_name().unwrap().to_str().unwrap(), format!("dsh-desktop-home-{}", &digest[..16]));
    });
}

#[cfg(unix)]
#[test]
fn keeps_a_running_web_homes_link_current_across_a_shared_credential_replacement() {
    run(async {
        let root = TempRoot::new("credential-replacement");
        let shared = shared_home(&root);
        let shared_credentials = shared.join(".credentials.yaml");
        put(&shared_credentials, "original fixture\n");
        let options = options(&shared, &root);
        let home = PathBuf::from(prepare(&options).await.home);
        let bot_credentials = home.join(".credentials.yaml");

        put(&shared.join("replacement.yaml"), "shared replacement fixture\n");
        std::fs::rename(shared.join("replacement.yaml"), &shared_credentials).unwrap();
        assert_eq!(read(&bot_credentials), "shared replacement fixture\n");

        put(&home.join("replacement.yaml"), "bot replacement fixture\n");
        std::fs::rename(home.join("replacement.yaml"), &bot_credentials).unwrap();
        assert_eq!(read(&shared_credentials), "shared replacement fixture\n");
        prepare(&options).await;
        assert_eq!(bot_credentials.read_link().unwrap(), shared_credentials);
        assert_eq!(read(&bot_credentials), "shared replacement fixture\n");
    });
}

#[test]
fn starts_without_a_shared_settings_file() {
    run(async {
        for platform in [Platform::current(), Platform::Win32] {
            let root = TempRoot::new("no-settings");
            let shared = shared_home(&root);
            std::fs::remove_file(shared.join("settings.yaml")).unwrap();
            put(&shared.join("settings.yaml.imported"), "theme: dark\n");
            let options = options(&shared, &root);
            let home = PathBuf::from(prepare_on(platform, options.clone()).await.unwrap().home);
            assert!(home.join("profiles/web").is_dir());
            // Windows gets a copy, everything else a link.
            assert_eq!(is_link(&home.join(".credentials.yaml")), !platform.is_windows());
            assert_eq!(read(&home.join(".credentials.yaml")), "{}\n");
            assert!(gone(&home.join("settings.yaml")) && gone(&shared.join("settings.yaml")));

            // A private copy from a generation when the shared file existed is not kept.
            put(&home.join("settings.yaml"), "model: stale\n");
            prepare_on(platform, options).await.unwrap();
            assert!(gone(&home.join("settings.yaml")));
        }
    });
}

#[test]
fn still_requires_the_shared_home_and_credentials() {
    run(async {
        let root = TempRoot::new("no-credentials");
        let shared = root.join("shared");
        let error = prepare_deep_seek_harness_home(options(&shared, &root)).await.unwrap_err();
        assert_eq!(error.message(), "DeepSeek Harness web configuration is missing on this Host");
        std::fs::create_dir_all(shared.join("profiles/web")).unwrap();
        let error = prepare_deep_seek_harness_home(options(&shared, &root)).await.unwrap_err();
        assert_eq!(error.message(), format!("DeepSeek Harness shared file is missing: {}", text(&shared.join(".credentials.yaml"))));
        let inside = PrepareDeepSeekHarnessHomeOptions { state_dir: text(&shared), ..options(&shared, &root) };
        let error = prepare_deep_seek_harness_home(inside).await.unwrap_err();
        assert_eq!(error.message(), "DeepSeek Harness private home must be separate from the shared DSH_HOME");
    });
}

#[cfg(unix)]
#[test]
fn migrates_the_old_shared_settings_symlink_without_writing_through_it() {
    run(async {
        let root = TempRoot::new("settings-migration");
        let shared = shared_home(&root);
        put(&shared.join("settings.yaml"), "theme: shared\n");
        let private = root.join("instance/dsh-home/settings.yaml");
        std::fs::create_dir_all(private.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(shared.join("settings.yaml"), &private).unwrap();
        prepare(&options(&shared, &root)).await;
        assert!(!is_link(&private));
        assert_eq!((read(&private), read(&shared.join("settings.yaml"))), ("theme: shared\n".into(), "theme: shared\n".into()));
    });
}

const LOCAL_PATCHES: &str = "# TaroCub keeps full-auto sandboxed while bypass remains explicitly unconfined.
- id: permission
  config:
    presets:
      read-only:
        sandbox: read-only
        approval: ask
      workspace-write:
        sandbox: workspace-write
        approval: ask
      full-auto:
        sandbox: workspace-write
        approval: never
      danger-full-access:
        sandbox: danger-full-access
        approval: never

- id: web-runtime
  config:
    openBrowser: false
    printUrl: true
    surfaceContext: false
";

#[test]
fn adds_permissions_and_a_headless_surface_after_the_shared_patch() {
    run(async {
        let root = TempRoot::new("patches");
        let shared = shared_home(&root);
        let shared_patch = shared.join("cordis.patch.yml");
        let options = options(&shared, &root);
        let connection =
            "- id: connection\n  config:\n    trustedHosts: []\n    maxRequestBodyBytes: 67108864\n- id: web-runtime\n  config:\n    surfaceContext: true\n";
        let cases = [
            ("", ""),
            ("# no shared patches\n[]\n", ""),
            ("\r\n[]  # none\r\n", ""),
            ("- id: session-title\n  config:\n    fallbackMaxWords: 7\n\n \n", "- id: session-title\n  config:\n    fallbackMaxWords: 7\n"),
            (connection, connection),
        ];
        for (contents, kept) in cases {
            put(&shared_patch, contents);
            for _ in 0..2 {
                let prepared = prepare(&options).await;
                assert_eq!(read(Path::new(&prepared.patch_path)), format!("{kept}{LOCAL_PATCHES}"));
                assert_eq!(read(&shared_patch), contents);
            }
        }
    });
}

#[test]
fn adds_the_search_mcp_without_provider_secrets() {
    run(async {
        let root = TempRoot::new("search-mcp");
        let search_mcp = DeepSeekHarnessSearchMcp {
            command: "/Applications/Taro Cub/node".into(),
            args: vec!["/Applications/Taro Cub/search-mcp-server.js".into()],
            cwd: "/Users/example/workspace".into(),
        };
        let options = PrepareDeepSeekHarnessHomeOptions { search_mcp: Some(search_mcp), ..options(&shared_home(&root), &root) };
        let prepared = prepare(&options).await;
        let patch = read(Path::new(&prepared.patch_path));
        assert_eq!(prepared.search_mcp_owner, DeepSeekHarnessSearchMcpOwner::Bridge);
        assert!(re!(r"^- insert:\s+?- id: mcp-cctb-search-bridge", "m").test(&patch));
        for part in [
            "name: '@deepseek-ai/dsh-mcp-client'",
            "serverName: cctb_search",
            "command: \"/Applications/Taro Cub/node\"",
            "args: [\"/Applications/Taro Cub/search-mcp-server.js\"]",
            "BRAVE_API_KEY: !!js process.env.BRAVE_API_KEY || ''",
            "TAVILY_API_KEY: !!js process.env.TAVILY_API_KEY || ''",
        ] {
            assert!(patch.contains(part), "{part}");
        }
        if !cfg!(windows) {
            assert!(patch.contains("cwd: \"/Users/example/workspace\""));
        }
    });
}

/// Who owns the search tools with this plugin installed, and what was said.
async fn search_owner(name: &str, manifest: &Value, entrypoint: bool, patch: Option<&str>) -> (DeepSeekHarnessSearchMcpOwner, Vec<String>) {
    let root = TempRoot::new("search-plugin");
    let shared = shared_home(&root);
    install_search_plugin(&shared, name, manifest, entrypoint, patch);
    let (messages, on_diagnostic) = recorder();
    let options = PrepareDeepSeekHarnessHomeOptions { search_mcp: search_mcp(&root), on_diagnostic, ..options(&shared, &root) };
    let prepared = prepare(&options).await;
    let written = read(Path::new(&prepared.patch_path));
    let bridged = prepared.search_mcp_owner == DeepSeekHarnessSearchMcpOwner::Bridge;
    assert_eq!(written.contains("id: mcp-cctb-search-bridge"), bridged);
    assert!(!re!(r"^\s+- id: mcp-cctb-search$", "m").test(&written));
    let messages = messages.borrow().clone();
    (prepared.search_mcp_owner, messages)
}

#[test]
fn uses_a_valid_plugin_and_falls_back_from_every_other() {
    use DeepSeekHarnessSearchMcpOwner::{Bridge, Plugin};
    run(async {
        let patch = Some(PLUGIN_PATCH);
        for name in [SEARCH_PLUGIN_NAME, LEGACY_SEARCH_PLUGIN_NAME] {
            assert_eq!(search_owner(name, &claims(), true, patch).await, (Plugin, vec![]));
        }
        assert_eq!(search_owner(SEARCH_PLUGIN_NAME, &value!({ "version": "0.1.278" }), true, patch).await, (Bridge, vec![]));

        let claiming = |changes: Value| {
            let mut manifest = claims();
            for (key, value) in changes.as_object().unwrap() {
                match manifest[key].as_object_mut() {
                    Some(object) => object.extend(value.as_object().unwrap().clone()),
                    None => manifest[key] = value.clone(),
                }
            }
            manifest
        };
        let unrelated = "- insert:\n    - id: unrelated-plugin\n      name: unrelated\n";
        // The right words, but scattered across unrelated components.
        let scattered = "- insert:
    - id: mcp-cctb-search
      name: unrelated-client
    - id: unrelated-component
      name: '@deepseek-ai/dsh-mcp-client'
      config:
        serverName: cctb_search
        args:
          - ./dist/search-mcp.js
";
        let unregistered = "patch does not register the declared MCP client; using bridge fallback.";
        let cases = [
            (claims(), false, patch, "entrypoint is missing; using bridge fallback: ENOENT: no such file or directory, lstat"),
            (claims(), true, None, "patch is missing; using bridge fallback: ENOENT: no such file or directory, lstat"),
            (claims(), true, Some(unrelated), unregistered),
            (claims(), true, Some(scattered), unregistered),
            (claiming(value!({ "dsh": { "bundle": { "patch": "../cordis.patch.yml" } } })), true, patch, "patch escapes its package; using bridge fallback."),
            (claiming(value!({ "dsh": {} })), true, patch, "patch is missing from dsh.bundle; using bridge fallback."),
            (claiming(value!({ "tarocub": { "searchMcpProtocol": 2 } })), true, patch, "protocol 2 is unsupported; using bridge fallback."),
            (
                claiming(value!({ "tarocub": { "searchMcpProtocol": [1, null, {}] } })),
                true,
                patch,
                "protocol 1,,[object Object] is unsupported; using bridge fallback.",
            ),
            (claiming(value!({ "tarocub": { "searchMcpEntrypoint": " " } })), true, patch, "entrypoint is missing; using bridge fallback."),
            (claiming(value!({ "tarocub": { "searchMcpEntrypoint": "../x.js" } })), true, patch, "entrypoint escapes its package; using bridge fallback."),
        ];
        for (manifest, entrypoint, patch, reason) in cases {
            let (owner, messages) = search_owner(SEARCH_PLUGIN_NAME, &manifest, entrypoint, patch).await;
            assert_eq!((owner, messages.len()), (Bridge, 1), "{reason}");
            assert!(messages[0].starts_with(&format!("DeepSeek Harness Search MCP plugin {reason}")), "{messages:?}");
        }
    });
}

#[derive(Default)]
struct FakeProtocol {
    requests: RefCell<Vec<(String, Value)>>,
    handlers: RefCell<Option<ProtocolHandlers>>,
    closed: Cell<bool>,
    /// Holds `connect` until it is resolved.
    barrier: Option<Deferred<()>>,
}

#[async_trait(?Send)]
impl DeepSeekHarnessProtocol for FakeProtocol {
    async fn connect(&self, handlers: ProtocolHandlers) -> Res {
        self.handlers.replace(Some(handlers));
        match &self.barrier {
            Some(barrier) => barrier.promise().await,
            None => Ok(()),
        }
    }
    async fn request(&self, method: &str, payload: Value, _: Option<&AbortSignal>) -> Res<Value> {
        self.requests.borrow_mut().push((method.to_owned(), payload));
        Ok(value!({ "accepted": true }))
    }
    async fn history(&self, payload: Value, signal: Option<&AbortSignal>) -> Res<HistoryPage> {
        Ok(HistoryPage::from_value(self.request("session.history", payload, signal).await?))
    }
    async fn respond(&self, _: &str, _: Value, _: Option<&AbortSignal>) -> Res<Receipt> {
        Ok(Receipt::accepted())
    }
    async fn respond_error(&self, _: &str, _: &ReplyError, _: Option<&AbortSignal>) -> Res<Receipt> {
        Ok(Receipt::accepted())
    }
    async fn close(&self) {
        self.closed.set(true);
    }
}

/// A host whose children and protocols are played by the test.
struct Stage {
    root: TempRoot,
    children: Rc<RefCell<Vec<FakeChild>>>,
    spawns: Rc<RefCell<Vec<(String, Vec<String>, SpawnOptions)>>>,
    protocols: Rc<RefCell<Vec<Rc<FakeProtocol>>>>,
    urls: Rc<RefCell<Vec<String>>>,
    messages: Messages,
    options: DeepSeekHarnessHostOptions,
}

impl Stage {
    fn new(name: &str) -> Self {
        Self::with(name, |_| {}, None)
    }

    fn with(name: &str, born: impl Fn(usize) + 'static, barrier: Option<Deferred<()>>) -> Self {
        let root = TempRoot::new(name);
        let shared = shared_home(&root);
        let children: Rc<RefCell<Vec<FakeChild>>> = Rc::default();
        let spawns: Rc<RefCell<Vec<_>>> = Rc::default();
        let protocols: Rc<RefCell<Vec<Rc<FakeProtocol>>>> = Rc::default();
        let urls: Rc<RefCell<Vec<String>>> = Rc::default();
        let (messages, on_diagnostic) = recorder();
        let mut options = DeepSeekHarnessHostOptions::new(NO_PROGRAM, SharedHome::At(text(&shared)), text(&root.join("instance")), "/workspace");
        let (started, seen) = (children.clone(), spawns.clone());
        options.spawn_dsh = Some(Rc::new(move |executable, args, options| {
            // No real process belongs to this one, so it has no process number.
            let child = FakeChild::new(0);
            child.exit_when_killed();
            seen.borrow_mut().push((executable.to_owned(), args.to_vec(), options));
            started.borrow_mut().push(child.clone());
            let count = started.borrow().len();
            born(count);
            Ok(child.child)
        }));
        let (made, addresses) = (protocols.clone(), urls.clone());
        options.protocol_factory = Some(Rc::new(move |url| {
            let protocol = Rc::new(FakeProtocol { barrier: barrier.clone(), ..FakeProtocol::default() });
            addresses.borrow_mut().push(url.to_owned());
            made.borrow_mut().push(protocol.clone());
            Ok(protocol)
        }));
        options.child_env = Some([("HOME", "/Users/test")].into_iter().fold(Env::new(), |mut env, (key, value)| {
            env.set(key, value);
            env
        }));
        // Never ask an installed program.
        options.read_office_config = office_reader(|_| Ok("[]".into()));
        options.startup_timeout_ms = 1_000;
        options.on_diagnostic = on_diagnostic;
        Self { root, children, spawns, protocols, urls, messages, options }
    }

    fn host(&self) -> DeepSeekHarnessHost {
        DeepSeekHarnessHost::new(self.options.clone())
    }

    async fn spawned(&self, count: usize) -> FakeChild {
        until("a spawn", || self.children.borrow().len() >= count).await;
        self.children.borrow()[count - 1].clone()
    }

    fn protocol(&self, index: usize) -> Rc<FakeProtocol> {
        self.protocols.borrow()[index].clone()
    }

    /// Connects a host to its first child.
    async fn connected(&self, handlers: ProtocolHandlers) -> DeepSeekHarnessHost {
        let host = self.host();
        let connecting = start(&host, handlers);
        print(&self.spawned(1).await, "dsh web: http://127.0.0.1:43123\n");
        connecting.await.unwrap();
        host
    }
}

async fn until(what: &str, test: impl Fn() -> bool) {
    for _ in 0..2_000 {
        if test() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("{what} did not happen");
}

fn print(child: &FakeChild, text: &str) {
    drop(child.stdout().write(text.to_owned()));
}

fn quiet() -> ProtocolHandlers {
    let ignore: crate::deepseek_harness_protocol::FrameHandler = Rc::new(|_| Promise::resolved(()));
    ProtocolHandlers { on_mux_frame: ignore.clone(), on_host_frame: ignore, on_disconnect: None, on_reconnect: None }
}

type Reconnects = Rc<RefCell<Vec<ReconnectReason>>>;

/// Handlers that answer the reconnects in turn, then with success.
fn reconnecting(answers: Vec<Promise<()>>) -> (Reconnects, Rc<Cell<usize>>, ProtocolHandlers) {
    let (reasons, disconnects) = (Reconnects::default(), Rc::new(Cell::new(0)));
    let (seen, count) = (reasons.clone(), disconnects.clone());
    let answers = RefCell::new(answers.into_iter());
    let handlers = ProtocolHandlers {
        on_disconnect: Some(Rc::new(move |_| {
            count.set(count.get() + 1);
            Promise::resolved(())
        })),
        on_reconnect: Some(Rc::new(move |reason| {
            seen.borrow_mut().push(reason);
            answers.borrow_mut().next().unwrap_or_else(|| Promise::resolved(()))
        })),
        ..quiet()
    };
    (reasons, disconnects, handlers)
}

fn start(host: &DeepSeekHarnessHost, handlers: ProtocolHandlers) -> Promise<()> {
    let host = host.clone();
    Promise::start(async move { host.connect(handlers).await })
}

fn list(host: &DeepSeekHarnessHost) -> Promise<Value> {
    let host = host.clone();
    Promise::start(async move { host.request("session.list", value!({}), None).await })
}

#[test]
fn surfaces_contained_protocol_failures_without_the_frame() {
    let (messages, on_diagnostic) = recorder();
    let options = create_deep_seek_harness_protocol_options(on_diagnostic);
    options.on_malformed_frame.unwrap()(&JsError::new("invalid server request at /?token=do-not-log&x"));
    options.on_handler_error.unwrap()(&JsError::new("projection\n consumer   failed "));
    assert_eq!(
        *messages.borrow(),
        [
            "DeepSeek Harness ignored a malformed downlink frame: invalid server request at /?token=[REDACTED]&x",
            "DeepSeek Harness downlink handler failed: projection consumer failed",
        ]
    );
}

#[test]
fn owns_a_private_random_port_process_and_delegates_protocol_traffic() {
    run(async {
        let mut stage = Stage::new("process");
        install_search_plugin(&stage.root.join("shared"), SEARCH_PLUGIN_NAME, &claims(), true, Some(PLUGIN_PATCH));
        stage.options.executable = format!(" \"{NO_PROGRAM}\" ");
        let host = stage.host();
        let connecting = start(&host, quiet());
        let child = stage.spawned(1).await;
        print(&child, "booting\ndsh web: http://127.0.0.1:");
        print(&child, "43123\n");
        connecting.await.unwrap();

        {
            let spawns = stage.spawns.borrow();
            let (executable, args, options) = &spawns[0];
            assert_eq!(executable, NO_PROGRAM);
            assert_eq!(args, &["web", "--no-open", "--host", "127.0.0.1", "--port", "0"]);
            assert_eq!(options.cwd.as_deref(), Some("/workspace"));
            assert_eq!(options.stdio, [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe, Stdio::Pipe, Stdio::Pipe]);
            let home = text(&stage.root.join("instance/dsh-home"));
            let env: Vec<_> = options.env.as_ref().unwrap().iter().collect();
            let expected = [
                ("HOME", "/Users/test"),
                ("DSH_HOME", &home),
                ("DSH_PERMISSION_MODE", "workspace-write"),
                ("TAROCUB_SEARCH_MCP_OWNER", "plugin"),
                ("TAROCUB_DSH_APP_PIPES", "1"),
            ];
            assert_eq!(env, expected);
        }
        assert_eq!(*stage.urls.borrow(), ["http://127.0.0.1:43123"]);
        assert!(!host.holds_desktop_installation() && !host.desktop_is_idle().await.unwrap());

        let answer = host.request("session.cancel", value!({ "sessionId": "session-1" }), None).await.unwrap();
        assert_eq!(answer, value!({ "accepted": true }));
        assert_eq!(*stage.protocol(0).requests.borrow(), [("session.cancel".to_owned(), value!({ "sessionId": "session-1" }))]);
        // Output after the start is still read.
        assert!(child.stdout().write(vec![b'x'; 1 << 20]).await.is_ok());

        host.close().await;
        assert!(stage.protocol(0).closed.get());
        assert_eq!(child.signals(), [Signal::SIGTERM]);
        let error = host.request("session.list", value!({}), None).await.unwrap_err();
        assert_eq!(error.message(), "DeepSeek Harness host is closed");
    });
}

#[test]
fn accepts_only_a_plain_loopback_address_and_never_repeats_a_launch_token() {
    run(async {
        for (printed, expected) in [
            ("http://127.0.0.1:43125/?token=temporary-launch-token-123", Ok("http://127.0.0.1:43125/?token=temporary-launch-token-123")),
            ("http://127.0.0.1:43125", Ok("http://127.0.0.1:43125")),
            ("http://localhost:43125/?token=do-not-log", Err("unsafe startup URL: http://localhost:43125/?token=[REDACTED]")),
            ("https://127.0.0.1:43125/", Err("unsafe startup URL: https://127.0.0.1:43125/")),
            ("http://127.0.0.1/", Err("unsafe startup URL: http://127.0.0.1/")),
            ("http://127.0.0.1:43125/x", Err("unsafe startup URL: http://127.0.0.1:43125/x")),
            ("http://127.0.0.1:43125/?other=1", Err("unsafe startup URL: http://127.0.0.1:43125/?other=1")),
            ("http://127.0.0.1:43125/?token=a&token=b", Err("unsafe startup URL: http://127.0.0.1:43125/?token=[REDACTED]&token=[REDACTED]")),
            ("http://127.0.0.1:43125/?token=", Err("unsafe startup URL: http://127.0.0.1:43125/?token=")),
            ("http://127.0.0.1:99999/", Err("invalid startup URL")),
        ] {
            let fake = FakeChild::new(0);
            let child = fake.child.clone();
            let waiting = Promise::start(async move { wait_for_startup_url(&child, 1_000).await });
            print(&fake, &format!("dsh web: {printed}"));
            tokio::time::sleep(Duration::from_millis(2)).await;
            assert!(!waiting.is_settled(), "an address without an end may go on");
            print(&fake, "\n");
            match (waiting.await, expected) {
                (Ok(url), Ok(expected)) => assert_eq!(url, expected),
                (Err(error), Err(expected)) => assert_eq!(error.message().replacen("DeepSeek Harness published an ", "", 1), expected),
                (url, expected) => panic!("{url:?} instead of {expected:?}"),
            }
        }
    });
}

#[test]
fn rejects_a_start_that_ends_fails_or_takes_too_long() {
    run(async {
        let stage = Stage::new("start-fail");
        let host = stage.host();
        let connecting = start(&host, quiet());
        let child = stage.spawned(1).await;
        drop(child.stderr().write("configuration\nfailed\n"));
        child.exit(Some(2), None);
        let error = connecting.await.unwrap_err();
        assert_eq!(error.message(), "DeepSeek Harness exited before startup (code=2, signal=none): configuration failed");

        // The next caller starts another one.
        let request = list(&host);
        let child = stage.spawned(2).await;
        child.fail(JsError::new("spawn dsh ENOENT"));
        let error = request.await.unwrap_err();
        assert_eq!(error.message(), "DeepSeek Harness failed to start: spawn dsh ENOENT");
        assert_eq!(error.cause().unwrap().message(), "spawn dsh ENOENT");
        host.close().await;

        let fake = FakeChild::new(0);
        print(&fake, "still booting\n");
        let error = wait_for_startup_url(&fake.child, 20).await.unwrap_err();
        assert_eq!(error.message(), "DeepSeek Harness startup timed out after 20ms: still booting");
        assert!(error.is(STARTUP_TIMEOUT_ERROR) && error.get("timeoutMs") == Some(value!(20)));
    });
}

#[test]
fn rejects_startup_when_the_host_closes_during_protocol_connection() {
    run(async {
        let barrier = Deferred::new();
        let stage = Stage::with("close-during-connect", |_| {}, Some(barrier.clone()));
        let host = stage.host();
        let connecting = start(&host, quiet());
        print(&stage.spawned(1).await, "dsh web: http://127.0.0.1:43124\n");
        until("the connection", || stage.protocols.borrow().first().is_some_and(|protocol| protocol.handlers.borrow().is_some())).await;
        host.close().await;
        barrier.resolve(());
        assert_eq!(connecting.await.unwrap_err().message(), "DeepSeek Harness host closed during startup");
    });
}

#[test]
fn restarts_after_a_crash_and_only_then_reports_the_reconnect() {
    run(async {
        // A process that ends, and one whose pipe fails.
        for fails in [false, true] {
            let mut stage = Stage::new("restart");
            stage.options.restart_delay_ms = 1;
            let (reasons, disconnects, handlers) = reconnecting(vec![]);
            let host = stage.connected(handlers).await;
            let first = stage.spawned(1).await;
            if fails {
                first.fail(JsError::new("runtime pipe failed"))
            } else {
                first.exit(Some(1), None)
            }
            let second = stage.spawned(2).await;
            assert_eq!((disconnects.get(), reasons.borrow().len()), (1, 0));
            print(&second, "dsh web: http://127.0.0.1:43124\n");
            until("the reconnect", || !reasons.borrow().is_empty()).await;
            assert_eq!(*reasons.borrow(), [ReconnectReason::HostRestart]);

            host.request("session.list", value!({}), None).await.unwrap();
            assert!(stage.protocol(0).closed.get());
            assert_eq!(*stage.protocol(1).requests.borrow(), [("session.list".to_owned(), value!({}))]);
            let expected =
                if fails { "DeepSeek Harness runtime error: runtime pipe failed" } else { "DeepSeek Harness exited unexpectedly (code=1, signal=none)" };
            assert_eq!(*stage.messages.borrow(), [expected]);
            host.close().await;
        }
    });
}

#[test]
fn backs_off_exponentially_when_the_replacement_keeps_failing() {
    // A permanently failing spawn used to retry every restartDelayMs forever.
    run(async {
        let children: Rc<RefCell<Option<Rc<RefCell<Vec<FakeChild>>>>>> = Rc::default();
        let list = children.clone();
        let mut stage = Stage::with(
            "backoff",
            move |count| {
                // Every replacement dies immediately.
                let child = list.borrow().as_ref().map(|children| children.borrow()[count - 1].clone());
                if let Some(child) = child.filter(|_| count > 1) {
                    set_timeout(0, move || child.exit(Some(1), None)).forget();
                }
            },
            None,
        );
        children.replace(Some(stage.children.clone()));
        (stage.options.restart_delay_ms, stage.options.shutdown_timeout_ms) = (10, 0);
        let (_, _, handlers) = reconnecting(vec![]);
        let host = stage.connected(handlers).await;
        stage.spawned(1).await.exit(Some(1), None);
        until("three attempts", || stage.messages.borrow().iter().filter(|line| line.contains("restart failed")).count() == 3).await;
        host.close().await;
        let failures = |(index, line): (usize, &String)| {
            let expected = format!(
                "DeepSeek Harness restart failed (attempt {}, next in {}ms): DeepSeek Harness exited before startup (code=1, signal=none)",
                index + 1,
                20 << index
            );
            assert_eq!(*line, expected);
        };
        stage.messages.borrow()[1..4].iter().enumerate().for_each(failures);
        let count = stage.children.borrow().len();
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(stage.children.borrow().len(), count, "a closed host starts nothing");
    });
}

#[test]
fn reports_a_restart_when_a_request_starts_the_replacement_before_the_timer() {
    run(async {
        let mut stage = Stage::new("request-restart");
        stage.options.restart_delay_ms = 60_000;
        let (reasons, _, handlers) = reconnecting(vec![]);
        let host = stage.connected(handlers).await;
        stage.spawned(1).await.exit(Some(1), None);
        until("the crash", || !stage.messages.borrow().is_empty()).await;
        let (request, second) = (list(&host), list(&host));
        print(&stage.spawned(2).await, "dsh web: http://127.0.0.1:43124\n");
        assert_eq!(request.await.unwrap(), value!({ "accepted": true }));
        second.await.unwrap();
        assert_eq!(stage.children.borrow().len(), 2);
        assert_eq!(*reasons.borrow(), [ReconnectReason::HostRestart]);
        host.close().await;
    });
}

#[test]
fn discards_a_replacement_when_reconnect_recovery_fails() {
    run(async {
        let mut stage = Stage::new("recovery-fail");
        stage.options.restart_delay_ms = 60_000;
        let (reasons, _, handlers) = reconnecting(vec![Promise::rejected(JsError::new("history recovery failed"))]);
        let host = stage.connected(handlers).await;
        stage.spawned(1).await.exit(Some(1), None);
        until("the crash", || !stage.messages.borrow().is_empty()).await;
        let failed = list(&host);
        print(&stage.spawned(2).await, "dsh web: http://127.0.0.1:43124\n");
        assert_eq!(failed.await.unwrap_err().message(), "history recovery failed");
        assert!(stage.protocol(1).closed.get());

        let retried = list(&host);
        print(&stage.spawned(3).await, "dsh web: http://127.0.0.1:43125\n");
        assert_eq!(retried.await.unwrap(), value!({ "accepted": true }));
        assert_eq!(reasons.borrow().len(), 2);
        host.close().await;
    });
}

#[test]
fn preserves_restart_identity_when_the_replacement_crashes_during_recovery() {
    run(async {
        let mut stage = Stage::new("recovery-crash");
        stage.options.restart_delay_ms = 60_000;
        let recovery = Deferred::new();
        let (reasons, _, handlers) = reconnecting(vec![recovery.promise()]);
        let host = stage.connected(handlers).await;
        stage.spawned(1).await.exit(Some(1), None);
        until("the crash", || !stage.messages.borrow().is_empty()).await;
        let interrupted = list(&host);
        let second = stage.spawned(2).await;
        print(&second, "dsh web: http://127.0.0.1:43124\n");
        until("the recovery", || reasons.borrow().len() == 1).await;
        second.exit(Some(1), None);
        until("the second crash", || stage.protocol(1).closed.get()).await;
        recovery.resolve(());
        assert_eq!(interrupted.await.unwrap_err().message(), "DeepSeek Harness exited during reconnect recovery");

        let recovered = list(&host);
        print(&stage.spawned(3).await, "dsh web: http://127.0.0.1:43125\n");
        recovered.await.unwrap();
        assert_eq!(*reasons.borrow(), [ReconnectReason::HostRestart, ReconnectReason::HostRestart]);
        host.close().await;
    });
}

#[cfg(unix)]
#[test]
fn stops_a_real_private_hosts_descendants_even_if_they_ignore_sigterm() {
    real_descendant_ends(false);
}

#[cfg(unix)]
#[test]
fn a_command_ends_with_a_real_private_host_that_was_killed() {
    real_descendant_ends(true);
}

#[cfg(unix)]
fn real_descendant_ends(killed: bool) {
    use tb_engine_kit::child::{kill_pid, spawn};
    if tb_engine_kit::resolve_engine_executable("node", &Env::current(), Platform::current()).is_none() {
        return;
    }
    run(async {
        let mut stage = Stage::new("process-tree");
        let pid_file = stage.root.join("child.pid");
        let child_script = "process.on('SIGTERM', () => {}); process.stdout.write('ready\\n'); setInterval(() => {}, 1000)";
        let script = format!(
            "const {{ spawn }} = require('node:child_process'); const {{ writeFileSync }} = require('node:fs');
            const child = spawn(process.execPath, ['-e', {}], {{ stdio: ['ignore', 'pipe', 'ignore'] }});
            child.stdout.once('data', () => {{ writeFileSync({}, String(child.pid)); console.log('dsh web: http://127.0.0.1:43123'); }});
            setInterval(() => {{}}, 1000);",
            json::stringify(&value!(child_script)),
            json::stringify(&value!(text(&pid_file))),
        );
        let root = text(stage.root.path());
        let engine = Rc::new(Cell::new(None));
        let started = engine.clone();
        stage.options.spawn_dsh = Some(Rc::new(move |_, _, _| {
            let options = SpawnOptions { cwd: Some(root.clone()), stdio: vec![Stdio::Ignore, Stdio::Pipe, Stdio::Pipe], ..SpawnOptions::default() };
            let child = spawn("node", &["-e", &script], options)?;
            started.set(child.pid());
            Ok(child)
        }));
        stage.options.restart_delay_ms = 60_000;
        (stage.options.startup_timeout_ms, stage.options.shutdown_timeout_ms) = (10_000, 100);
        let host = stage.host();
        host.connect(quiet()).await.unwrap();
        let descendant: u32 = read(&pid_file).parse().unwrap();
        assert!(descendant > 1);
        if killed {
            host.command_runs("session:job", true);
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            kill_pid(engine.get().unwrap(), Some(Signal::SIGKILL)).unwrap();
            // It ignores the SIGTERM it gets first.
            tokio::time::sleep(Duration::from_secs(2)).await;
        } else {
            host.close().await;
        }
        until("the end of the descendant", || kill_pid(descendant, None).is_err()).await;
        host.close().await;
    });
}

// MCP connector storage

fn source_home(root: &TempRoot, source: &str, connectors: Option<Value>) -> PathBuf {
    let shared = root.join(&format!("shared-{source}"));
    let profile = shared.join("profiles").join(source);
    put(&profile.join("package.json"), r#"{"dsh":{"profile":{"bundles":["@deepseek-ai/dsh-web-app"]}}}"#);
    put(&profile.join("cordis.patch.yml"), "[]\n");
    put(&shared.join(".credentials.yaml"), "fixture: synthetic\n");
    put(&shared.join("storages/provider-cache"), &format!("{source}-private-cache"));
    if let Some(connectors) = connectors {
        put(&connector_file(&shared), &format!("{}\n", json::stringify_pretty(&connectors)));
    }
    shared
}

fn connector_file(home: &Path) -> PathBuf {
    home.join("storages/mcp_connector.json")
}

fn from(source: DeepSeekConfigSource, shared: &Path, root: &TempRoot) -> PrepareDeepSeekHarnessHomeOptions {
    PrepareDeepSeekHarnessHomeOptions { source: Some(source), ..options(shared, root) }
}

fn parsed(file: &Path) -> Value {
    json::parse(&read(file)).unwrap()
}

fn connection_names(file: &Path) -> Vec<String> {
    let mut names: Vec<_> = parsed(file)["tables"]["connections"].as_object().unwrap().keys().cloned().collect();
    names.sort();
    names
}

fn server(argument: &str) -> Value {
    value!({ "transport": "stdio", "command": "node", "args": [argument], "enabled": true })
}

fn unit() -> Value {
    value!({ "name": "mcp_connector", "version": 1 })
}

#[test]
fn projects_only_the_unit_header_and_connections_into_the_private_file() {
    run(async {
        for linked in [false, cfg!(unix)] {
            let root = TempRoot::new("mcp-unit");
            let shared = source_home(
                &root,
                "web",
                Some(value!({
                    "unit": { "name": "mcp_connector", "version": 1, "extra": "fixture-header-value" },
                    "global": { "value": "fixture-global-value" },
                    "metadata": "fixture-root-value",
                    "tables": { "connections": { "fixture": server("fixture.js") }, "oauth_tokens": { "fixture": "fixture-other-table-value" } },
                })),
            );
            let before = read(&connector_file(&shared));
            let private = connector_file(&root.join("instance/dsh-home"));
            #[cfg(unix)]
            if linked {
                std::fs::create_dir_all(private.parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(connector_file(&shared), &private).unwrap();
            }
            let (messages, on_diagnostic) = recorder();
            prepare(&PrepareDeepSeekHarnessHomeOptions { on_diagnostic, ..options(&shared, &root) }).await;
            let expected = value!({ "unit": unit(), "tables": { "connections": { "fixture": server("fixture.js") } } });
            assert_eq!(read(&private), format!("{}\n", json::stringify_pretty(&expected)), "linked: {linked}");
            assert!(!is_link(&private));
            assert_eq!(read(&connector_file(&shared)), before);
            assert!(messages.borrow().is_empty());
        }
    });
}

#[test]
fn repairs_an_old_headerless_private_file_and_preserves_private_data() {
    run(async {
        let root = TempRoot::new("mcp-repair");
        let shared = source_home(&root, "desktop", Some(value!({ "unit": unit(), "global": null, "tables": { "connections": {} } })));
        let options = from(DeepSeekConfigSource::Desktop, &shared, &root);
        let home = PathBuf::from(prepare(&options).await.home);
        let private = connector_file(&home);
        let mut legacy =
            value!({ "global": { "local": true }, "tables": { "connections": { "bot": server("fixture.js") }, "private_table": { "fixture": "local-only" } } });
        put(&private, &json::stringify(&legacy));
        let before = read(&connector_file(&shared));

        prepare(&options).await;
        legacy["unit"] = unit();
        assert_eq!(read(&private), format!("{}\n", json::stringify_pretty(&legacy)));
        let stored = crate::testing::tree(&home.join("storages"));
        prepare(&options).await;
        assert_eq!(crate::testing::tree(&home.join("storages")), stored, "an unchanged file is not written again");
        assert_eq!(read(&connector_file(&shared)), before);
    });
}

#[test]
fn retains_a_header_while_carrying_only_bot_owned_connections_between_sources() {
    run(async {
        let root = TempRoot::new("mcp-bot-unit");
        let web = from(DeepSeekConfigSource::Web, &source_home(&root, "web", None), &root);
        let desktop = from(DeepSeekConfigSource::Desktop, &source_home(&root, "desktop", None), &root);
        let web_file = connector_file(Path::new(&prepare(&web).await.home));
        let mut web_data = value!({ "unit": unit(), "global": null, "tables": { "connections": { "bot": server("fixture.js") }, "private_table": { "fixture": "local-only" } } });
        put(&web_file, &json::stringify(&web_data));

        let desktop_file = connector_file(Path::new(&prepare(&desktop).await.home));
        let mut desktop_data = value!({ "unit": unit(), "tables": { "connections": { "bot": server("fixture.js") } } });
        assert_eq!(parsed(&desktop_file), desktop_data);
        assert_eq!(read(&web_file), json::stringify(&web_data));
        prepare(&desktop).await;
        assert_eq!(parsed(&desktop_file), desktop_data);

        desktop_data["tables"]["connections"]["bot"] = server("edited.js");
        put(&desktop_file, &json::stringify(&desktop_data));
        prepare(&web).await;
        web_data["tables"]["connections"] = desktop_data["tables"]["connections"].clone();
        assert_eq!(parsed(&web_file), web_data);

        web_data["unit"]["version"] = value!(2);
        let (desktop_before, newer_web) = (read(&desktop_file), json::stringify(&web_data));
        let marker = root.join("instance/dsh-mcp-last-home.json");
        assert_eq!(read(&marker), "{\"homeName\":\"dsh-home\"}\n");
        put(&web_file, &newer_web);
        prepare(&desktop).await;
        assert_eq!((read(&desktop_file), read(&web_file)), (desktop_before, newer_web));
        assert_eq!(read(&marker), "{\"homeName\":\"dsh-home\"}\n");
        assert!(gone(&connector_file(&root.join("shared-web"))) && gone(&connector_file(&root.join("shared-desktop"))));
    });
}

#[test]
fn leaves_a_private_file_of_another_version_or_unit_byte_identical() {
    run(async {
        let headers = [
            value!({ "unit": { "name": "mcp_connector", "version": 2 } }),
            value!({ "version": 2 }),
            value!({ "unit": { "name": "foreign", "version": 1 } }),
            value!({ "unit": { "name": "mcp_connector", "version": -1 } }),
            value!({ "unit": null }),
        ];
        for mut original in headers {
            let root = TempRoot::new("mcp-conflict");
            let shared =
                source_home(&root, "web", Some(value!({ "unit": unit(), "global": null, "tables": { "connections": { "shared": server("fixture.js") } } })));
            let private = connector_file(&root.join("instance/dsh-home"));
            original["tables"] = value!({ "connections": { "bot": server("fixture.js") } });
            let original = json::stringify(&original);
            put(&private, &original);
            prepare(&options(&shared, &root)).await;
            assert_eq!(read(&private), original);
        }
    });
}

#[test]
fn tracks_shared_updates_and_deletions_and_keeps_bot_owned_entries() {
    run(async {
        let root = TempRoot::new("mcp-sync");
        let shared = source_home(
            &root,
            "desktop",
            Some(value!({
                "version": 1,
                "tables": {
                    "connections": {
                        "playwright": { "transport": "stdio", "command": "npx", "args": ["-y", "@playwright/mcp@latest"], "enabled": true, "env": { "SYNTHETIC_TOKEN": "fixture-tok-1" } },
                        "chrome-devtools": server("devtools"),
                    },
                    "oauth_tokens": { "synthetic": "never-copy-other-tables" },
                },
            })),
        );
        let options = from(DeepSeekConfigSource::Desktop, &shared, &root);
        let home = PathBuf::from(prepare(&options).await.home);
        let file = connector_file(&home);
        let mut bot = parsed(&file);
        assert_eq!(bot["version"], value!(1));
        assert_eq!(connection_names(&file), ["chrome-devtools", "playwright"]);
        assert!(bot["tables"].prop("oauth_tokens").is_none());
        assert_eq!(bot["tables"]["connections"]["playwright"]["env"]["SYNTHETIC_TOKEN"], value!("fixture-tok-1"));
        assert_eq!(read(&home.join(".tarobot-shared-mcp-keys.json")), "[\"chrome-devtools\",\"playwright\"]\n");
        if cfg!(unix) {
            assert_eq!((mode(&file), mode(&home.join("storages"))), (0o600, 0o700));
        }
        assert!(gone(&home.join("storages/provider-cache")));

        // Bot adds its own connection and locally edits a shared key; the shared
        // file updates one entry and deletes the other.
        bot["tables"]["connections"]["bot-local"] = server("local.js");
        bot["tables"]["connections"]["playwright"] = server("bot-override");
        put(&file, &format!("{}\n", json::stringify_pretty(&bot)));
        put(&connector_file(&shared), &json::stringify(&value!({ "version": 1, "tables": { "connections": { "playwright": server("next") } } })));
        prepare(&options).await;
        assert_eq!(connection_names(&file), ["bot-local", "playwright"]);
        assert_eq!(parsed(&file)["tables"]["connections"]["playwright"], server("next"));
        assert_eq!(parsed(&file)["tables"]["connections"]["bot-local"], server("local.js"));

        let stored = crate::testing::tree(&home.join("storages"));
        prepare(&options).await;
        assert_eq!(crate::testing::tree(&home.join("storages")), stored);
    });
}

#[test]
fn carries_bot_owned_connections_across_source_switches() {
    run(async {
        let root = TempRoot::new("mcp-switch");
        let shared = |source: &str| {
            let key = format!("{source}-shared");
            source_home(&root, source, Some(value!({ "tables": { "connections": { key: server("shared") } } })))
        };
        let web = from(DeepSeekConfigSource::Web, &shared("web"), &root);
        let desktop = from(DeepSeekConfigSource::Desktop, &shared("desktop"), &root);
        let web_home = PathBuf::from(prepare(&web).await.home);
        let web_file = connector_file(&web_home);
        assert_eq!(connection_names(&web_file), ["web-shared"]);
        let edit = |file: &Path, change: &dyn Fn(&mut tb_js::Map<String, Value>)| {
            let mut data = parsed(file);
            change(data["tables"]["connections"].as_object_mut().unwrap());
            put(file, &format!("{}\n", json::stringify_pretty(&data)));
        };
        edit(&web_file, &|connections| drop(connections.insert("bot-custom".into(), server("custom.js"))));
        put(&web_home.join("storages/provider-cache"), "web-cache");

        let desktop_home = PathBuf::from(prepare(&desktop).await.home);
        let desktop_file = connector_file(&desktop_home);
        assert_eq!(connection_names(&desktop_file), ["bot-custom", "desktop-shared"]);
        assert!(gone(&desktop_home.join("storages/provider-cache")));

        edit(&desktop_file, &|connections| drop(connections.insert("bot-desktop-added".into(), server("added.js"))));
        prepare(&web).await;
        assert_eq!(connection_names(&web_file), ["bot-custom", "bot-desktop-added", "web-shared"]);

        // A connection the Bot deletes on web must not come back from the older
        // copy in either home.
        edit(&web_file, &|connections| {
            connections.shift_remove("bot-custom");
            connections.insert("bot-desktop-added".into(), server("edited-on-web.js"));
        });
        prepare(&desktop).await;
        assert_eq!(connection_names(&desktop_file), ["bot-desktop-added", "desktop-shared"]);
        assert_eq!(parsed(&desktop_file)["tables"]["connections"]["bot-desktop-added"], server("edited-on-web.js"));
        prepare(&web).await;
        assert_eq!(connection_names(&web_file), ["bot-desktop-added", "web-shared"]);
    });
}

#[test]
fn carries_web_connections_into_desktop_when_the_switch_was_before_the_sync() {
    run(async {
        let root = TempRoot::new("mcp-legacy-switch");
        let shared = source_home(&root, "desktop", Some(value!({ "tables": { "connections": { "desktop-shared": server("desktop-mcp") } } })));
        let legacy = value!({ "tables": { "connections": { "bot-custom": server("custom.js") } } });
        put(&connector_file(&root.join("instance/dsh-home")), &json::stringify(&legacy));
        let options = from(DeepSeekConfigSource::Desktop, &shared, &root);
        let file = connector_file(Path::new(&prepare(&options).await.home));
        assert_eq!(connection_names(&file), ["bot-custom", "desktop-shared"]);

        // The marker now exists, so a connection the Bot deletes is not carried back.
        let mut data = parsed(&file);
        data["tables"]["connections"].as_object_mut().unwrap().shift_remove("bot-custom");
        put(&file, &json::stringify(&data));
        prepare(&options).await;
        assert_eq!(connection_names(&file), ["desktop-shared"]);

        // Shared entries are tracked from the first sync, so a later deletion removes them.
        put(&connector_file(&shared), "{\"tables\":{\"connections\":{}}}\n");
        prepare(&options).await;
        assert!(connection_names(&file).is_empty());
        assert!(gone(&file.parent().unwrap().parent().unwrap().join(".tarobot-shared-mcp-keys.json")));
    });
}

#[cfg(unix)]
#[test]
fn does_not_treat_a_legacy_linked_file_as_bot_owned() {
    run(async {
        let root = TempRoot::new("mcp-legacy-link");
        let web = source_home(&root, "web", Some(value!({ "tables": { "connections": { "web-only-shared": server("web-mcp") } } })));
        let desktop = source_home(&root, "desktop", Some(value!({ "tables": { "connections": { "desktop-shared": server("desktop-mcp") } } })));
        let link = connector_file(&root.join("instance/dsh-home"));
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(connector_file(&web), &link).unwrap();
        let prepared = prepare(&from(DeepSeekConfigSource::Desktop, &desktop, &root)).await;
        assert_eq!(connection_names(&connector_file(Path::new(&prepared.home))), ["desktop-shared"]);
    });
}

#[test]
fn fails_quietly_when_the_shared_file_is_malformed() {
    run(async {
        let root = TempRoot::new("mcp-corrupt");
        let shared = source_home(&root, "desktop", None);
        put(&connector_file(&shared), "{ broken SECRET_HEADER_VALUE");
        let (messages, on_diagnostic) = recorder();
        let options = PrepareDeepSeekHarnessHomeOptions { on_diagnostic, ..from(DeepSeekConfigSource::Desktop, &shared, &root) };
        let prepared = prepare(&options).await;
        assert!(gone(&connector_file(Path::new(&prepared.home))));
        assert!(messages.borrow().is_empty());
    });
}

/// `JSON.stringify` of an object lists number-like keys first, in order.
#[test]
fn writes_keys_in_the_order_javascript_does() {
    let root = TempRoot::new("mcp-order");
    let (shared, home) = (root.join("shared"), root.join("state/dsh-home"));
    put(&connector_file(&shared), r#"{"version":1,"tables":{"connections":{"b":{"z":1,"2":2,"1":1},"10":{},"9":{},"a":{}}}}"#);
    std::fs::create_dir_all(&home).unwrap();
    let state = root.join("state");
    let (shared, home, state) = (text(&shared), text(&home), text(&state));
    sync_shared_mcp_connector_connections(&SyncInput { shared_home: &shared, home: &home, state_dir: &state }).unwrap();
    let written = read(&connector_file(Path::new(&home)));
    let compact = re!(r"\s", "g").replace_all(&written, "");
    assert_eq!(compact, r#"{"version":1,"tables":{"connections":{"9":{},"10":{},"b":{"1":1,"2":2,"z":1},"a":{}}}}"#);
    assert_eq!(read(&Path::new(&home).join(".tarobot-shared-mcp-keys.json")), "[\"10\",\"9\",\"a\",\"b\"]\n");
}
