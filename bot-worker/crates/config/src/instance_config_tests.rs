//! From `tests/instance-config.test.ts`, `tests/engine-config-safety.test.ts`
//! and `tests/settings-commit-abort.test.ts`, next to the recorded cases in
//! `vectors_tests`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::{Effort, Engine, EngineOverride, Locale, SettingsCancellation, SpeedTier};
use tb_engine_kit::error_classification::{FailureCategory, classify_failure};
use tb_js::{AbortController, Deferred, JsError, Map, Res, Value, json, obj};
use tb_protocol::approval_mode::ApprovalMode;

use crate::custom_catalog_max::{codex_catalog_cwd, codex_catalog_file, declared_codex_max_models, declares_codex_max, is_custom_codex_max};
use crate::deepseek_config_source::{DeepSeekConfigSource, resolve_deep_seek_config_home};
use crate::files::{CLOCK, LOG, Step, hooks};
use crate::instance_config::*;
use crate::settings_write::write_settings_json_atomically;
use crate::testing::{Temp, env, local, temp};

fn problem(engine: &str, effort: &str, model: Option<&str>) -> Option<&'static str> {
    engine_effort_validation_error(Engine::from_name(engine).unwrap(), Effort::from_name(effort), model)
}

fn record(value: Value) -> ConfigFile {
    value.as_object().unwrap().clone()
}

struct Fixture {
    root: Temp,
    file: String,
}

fn fixture() -> Fixture {
    let root = temp("instance-config");
    let file = root.join("config.json");
    Fixture { root, file }
}

impl Fixture {
    fn save(&self, content: &str) {
        self.root.write("config.json", content);
    }
    fn saved(&self) -> String {
        self.root.read("config.json")
    }
    async fn load(&self, content: Value) -> InstanceConfig {
        self.save(&content.to_string());
        load_instance_config(self.root.path()).await
    }
    async fn execute(&self) -> Res<ConfigFile> {
        read_validated_config_file(&self.file, ReadOptions::execution()).await
    }
    async fn set(&self, key: &'static str, value: &'static str) -> Res {
        update_instance_config(self.root.path(), move |config| Ok(config.insert(key.to_owned(), value.into()))).await.map(drop)
    }
    fn files(&self, end: &str) -> Vec<String> {
        self.root.names().into_iter().filter(|name| name.ends_with(end)).collect()
    }
}

/// Fixes the clock of this thread until dropped.
struct Clock;
impl Clock {
    fn at(ms: i64) -> Self {
        CLOCK.set(Some(ms));
        Self
    }
}
impl Drop for Clock {
    fn drop(&mut self) {
        CLOCK.set(None);
    }
}

#[test]
fn rejects_unsupported_efforts() {
    for (engine, effort, model, message) in [
        ("claude", "ultra", None, "Claude effort"),
        ("claude", "low", Some("claude-haiku-4-5-20251001"), "does not support effort"),
        ("claude", "high", Some("claude-haiku-4-5"), "does not support effort"),
        ("claude", "high", Some("claude-haiku-4.5"), "does not support effort"),
        ("claude", "high", Some("us.anthropic.claude-haiku-4-5-20251001-v1:0"), "does not support effort"),
        ("claude", "medium", Some("claude-haiku-4-5@20251001"), "does not support effort"),
        ("claude", "low", Some("claude-3-5-haiku-20241022"), "does not support effort"),
        ("claude", "low", Some("claude-3-haiku-20240307"), "does not support effort"),
        ("claude", "low", Some("claude-haiku-3-5"), "does not support effort"),
        ("kimi", "medium", None, "Kimi effort"),
        ("antigravity", "ultra", None, "Antigravity effort"),
        ("codex", "ultra", Some("gpt-5.6-luna"), "selected Codex model"),
        ("codex", "max", Some("gpt-6.2-fixture-sol"), "selected Codex model"),
        ("codex", "ultra", Some("gpt-6.2-fixture-sol"), "selected Codex model"),
        ("opencode", "ultra", None, "OpenCode"),
        ("claude", "persistent", Some("claude-opus-5-5"), "Claude effort"),
        ("kimi", "persistent", None, "Kimi effort"),
        ("antigravity", "persistent", None, "Antigravity effort"),
        ("deepseek", "persistent", None, "DeepSeek"),
        ("pi", "persistent", None, "Pi thinking"),
        ("omp", "persistent", None, "omp thinking"),
    ] {
        assert!(problem(engine, effort, model).unwrap().contains(message), "{engine} {effort} {model:?}");
    }
    for model in ["gpt-6-astra", "gpt-6.2-sol", "gpt-6.2-astra", "gpt-6-luna", "gpt-5.5", "gpt-6.2-fixture-sol"].map(Some).into_iter().chain([None]) {
        assert!(problem("codex", "persistent", model).unwrap().contains("selected Codex model"), "{model:?}");
    }
}

#[test]
fn accepts_supported_efforts() {
    for (engine, effort, model) in [
        ("claude", "max", None),
        ("claude", "low", Some("haiku")),
        ("claude", "xhigh", Some("haiku")),
        ("claude", "max", Some("haiku[1m]")),
        ("claude", "xhigh", Some("claude-haiku-5-5")),
        ("claude", "max", Some("claude-haiku-5-5[1m]")),
        ("claude", "high", Some("claude-haiku-5.5")),
        ("claude", "medium", Some("claude-haiku-5")),
        ("kimi", "high", None),
        ("antigravity", "medium", None),
        ("antigravity", "xhigh", None),
        ("antigravity", "max", None),
        ("deepseek", "max", None),
        ("deepseek", "medium", None),
        ("deepseek", "off", None),
        ("codex", "ultra", Some("gpt-5.6-sol")),
        ("codex", "ultra", Some("gpt-6-astra")),
        ("codex", "persistent", Some("gpt-6.3-astra")),
        ("codex", "persistent", Some(" GPT-6.3-Astra ")),
        ("opencode", "persistent", Some("provider/model")),
    ] {
        assert_eq!(problem(engine, effort, model), None, "{engine} {effort} {model:?}");
    }
    for model in ["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-terra", "gpt-6.3-astra"] {
        assert_eq!((problem("codex", "max", Some(model)), problem("codex", "ultra", Some(model))), (None, None), "{model}");
    }
}

#[test]
fn validates_a_requested_effort_and_keeps_the_bots_own_only_where_supported() {
    type Choice = (Option<String>, Option<String>);
    let choice = |model: Option<&str>, effort: Option<&str>| (model.map(str::to_owned), effort.map(str::to_owned));
    let resolve = |engine, configured: &Choice, model: Option<&str>, effort: Option<Effort>| {
        resolve_engine_override(engine, configured.clone(), Some(&EngineOverride { model: model.map(str::to_owned), effort, ..EngineOverride::default() }))
    };
    let own = choice(Some("claude-opus-5-5[1m]"), Some("xhigh"));
    let claude = |model, effort| resolve(Engine::Claude, &own, model, effort).unwrap();
    assert_eq!(resolve_engine_override(Engine::Claude, own.clone(), None).unwrap(), own);
    assert_eq!(claude(Some(""), None), own);
    assert_eq!(claude(None, Some(Effort::Low)), choice(own.0.as_deref(), Some("low")));
    assert_eq!(claude(Some("claude-sonnet-4-6"), None), choice(Some("claude-sonnet-4-6"), None));
    assert_eq!(claude(Some("haiku"), Some(Effort::Low)), choice(Some("haiku"), Some("low")));
    assert_eq!(claude(Some("claude-haiku-5-5"), Some(Effort::Xhigh)), choice(Some("claude-haiku-5-5"), Some("xhigh")));
    assert_eq!(claude(Some("haiku"), None), choice(Some("haiku"), Some("xhigh")));
    let error = resolve(Engine::Claude, &own, Some("claude-haiku-4-5-20251001[1M]"), Some(Effort::Low)).unwrap_err();
    assert_eq!(error.message(), "Invalid model selection: claude-haiku-4-5-20251001 does not support effort");
    assert_eq!(classify_failure(error.message()), FailureCategory::EngineSettings);
    let error = resolve(Engine::Kimi, &Choice::default(), None, Some(Effort::Xhigh)).unwrap_err();
    assert_eq!(error.message(), r#"Invalid model selection: kimi-default has no "xhigh" effort (available: low, high, max)"#);
    assert_eq!(classify_failure(error.message()), FailureCategory::EngineSettings);
}

#[test]
fn joins_a_spaced_context_suffix_for_claude_only() {
    let normalize = |engine, model| normalize_model_command_input(engine, model);
    assert_eq!(normalize(Some(Engine::Claude), " opus  [1M] "), "opus[1m]");
    assert_eq!(normalize(Some(Engine::Claude), "opus[1m]"), "opus[1m]");
    assert_eq!(normalize(Some(Engine::Codex), " gpt [1m] "), "gpt [1m]");
    assert_eq!(normalize(None, " x "), "x");
}

#[test]
fn drops_an_effort_the_engine_does_not_offer() {
    local(async {
        let fixture = fixture();
        for (content, model, effort) in [
            (
                json!({ "engine": "deepseek", "model": "deepseek-official/deepseek-v4-flash", "effort": "high" }),
                Some("deepseek-official/deepseek-v4-flash"),
                Some(Effort::High),
            ),
            (json!({ "engine": "kimi", "model": "kimi-k2.5", "effort": "xhigh" }), Some("kimi-k2.5"), None),
            (json!({ "engine": "antigravity", "model": "gemini-3.7-flash-high", "effort": "xhigh" }), Some("gemini-3.7-flash-high"), Some(Effort::Xhigh)),
            (json!({ "engine": "antigravity", "effort": "ultra" }), None, None),
            (json!({ "engine": "codex", "model": "gpt-5.6-terra", "effort": "ultra" }), Some("gpt-5.6-terra"), Some(Effort::Ultra)),
            (json!({ "engine": "codex", "effort": "max" }), None, None),
        ] {
            let config = fixture.load(content.clone()).await;
            assert_eq!(config.engine.as_str(), content["engine"]);
            assert_eq!((config.model.as_deref(), config.effort), (model, effort), "{content}");
        }
    });
}

#[test]
fn runs_on_defaults_when_the_file_is_missing_or_unusable() {
    local(async {
        let fixture = fixture();
        let defaults = InstanceConfig::default();
        assert_eq!(load_instance_config(fixture.root.path()).await, defaults);
        assert_eq!((defaults.engine, defaults.locale, defaults.verbosity, defaults.group_mode.enabled), (Engine::Codex, Locale::En, 1, true));
        assert_eq!(defaults.timezone, tb_state::cron_timezone::resolve_default_cron_timezone());
        for content in ["{bad json\n", "null\n", "[]", "3"] {
            fixture.save(content);
            assert_eq!(load_instance_config(fixture.root.path()).await, defaults, "{content}");
        }
        assert_eq!(fixture.load(json!({ "codexServiceTier": "standard" })).await, defaults);
    });
}

#[test]
fn keeps_valid_fields_and_drops_only_the_invalid_ones() {
    local(async {
        let fixture = fixture();
        let config = fixture
            .load(json!({
                "engine": "claude",
                "claudeChrome": true,
                "locale": "zh",
                "budgetUsd": "5",
                "model": "opus[1m]",
                "groupMode": { "enabled": true, "allowedChatIds": [-100123], "listenAllChatIds": [] },
                "customFutureField": { "keep": true },
            }))
            .await;
        // One poisoned field must not flip the engine to codex or empty the allowlist.
        assert_eq!((config.engine, config.claude_chrome, config.locale, config.model.as_deref()), (Engine::Claude, true, Locale::Zh, Some("opus[1m]")));
        assert_eq!((config.group_mode.allowed_chat_ids, config.budget_usd), (vec![-100123], None));

        fixture.save(&json!({ "engine": "antigravity", "verbosity": "loud", "timezone": "Asia/Shanghai", "customFutureField": { "keep": true } }).to_string());
        let salvaged = read_validated_config_file(&fixture.file, ReadOptions::default()).await.unwrap();
        assert_eq!(Value::Object(salvaged), json!({ "engine": "antigravity", "timezone": "Asia/Shanghai", "customFutureField": { "keep": true } }));
        let config = load_instance_config(fixture.root.path()).await;
        assert_eq!((config.engine, config.timezone.as_str(), config.verbosity), (Engine::Antigravity, "Asia/Shanghai", 1));
    });
}

#[test]
fn normalizes_persisted_values() {
    local(async {
        let config = fixture()
            .load(json!({
                "engine": "claude",
                "claudeChrome": true,
                "locale": "zh",
                "verbosity": 2,
                "budgetUsd": 10,
                "effort": "high",
                "model": " claude-sonnet ",
                "codexServiceTier": "fast",
                "timezone": "Asia/Shanghai",
                "resume": { "sessionId": "session-1", "dirName": "project-dir", "workspacePath": "/tmp/workspace" },
                "workspacePath": " /tmp/current-workspace ",
                "workspaceProfiles": [
                    { "name": "demo", "path": "/tmp/demo", "updatedAt": "2026-01-01T00:00:00.000Z" },
                    { "name": "demo", "path": "/tmp/demo-new", "updatedAt": "2026-01-02T00:00:00.000Z" },
                    { "name": "", "path": "/tmp/ignored" },
                ],
                "groupMode": { "enabled": false, "allowedChatIds": [-100123, -100123, 42.5], "listenAllChatIds": [-100123, -100123, 42.5] },
            }))
            .await;
        let resume =
            ResumeState { session_id: "session-1".into(), dir_name: "project-dir".into(), workspace_path: "/tmp/workspace".into(), symlink_path: None };
        let expected = InstanceConfig {
            engine: Engine::Claude,
            claude_chrome: true,
            locale: Locale::Zh,
            verbosity: 2,
            budget_usd: Some(10.0),
            effort: Some(Effort::High),
            model: Some("claude-sonnet".into()),
            codex_service_tier: Some(SpeedTier::Fast),
            timezone: "Asia/Shanghai".into(),
            resume: Some(resume),
            workspace_path: Some("/tmp/current-workspace".into()),
            workspace_profiles: vec![WorkspaceProfile { name: "demo".into(), path: "/tmp/demo-new".into(), updated_at: "2026-01-02T00:00:00.000Z".into() }],
            group_mode: GroupModeConfig { enabled: false, allowed_chat_ids: vec![-100123], listen_all_chat_ids: vec![] },
            ..InstanceConfig::default()
        };
        assert_eq!(config, expected);
        assert_eq!(resolve_instance_workspace_path(&config), Some("/tmp/current-workspace"));
        assert_eq!(resolve_instance_workspace_path(&InstanceConfig { workspace_path: None, ..config }), Some("/tmp/workspace"));
    });
}

#[test]
fn reads_old_names_and_writes_canonical_ones_without_dropping_other_settings() {
    local(async {
        let fixture = fixture();
        let old = r#"{"engine":"claude","approvalMode":"normal","larkElementStream":false,"larkSteerEnabled":true,"larkSteerWindowSeconds":30,"steerEnabled":false,"steerWindowSeconds":0,"custom":{"keep":true}}"#;
        fixture.save(old);
        let config = load_instance_config(fixture.root.path()).await;
        assert_eq!(
            (config.engine, config.element_stream, config.steer_enabled, config.steer_window_seconds),
            (Engine::Claude, Some(false), Some(false), Some(0))
        );
        assert_eq!(fixture.saved(), old);
        update_instance_config(fixture.root.path(), |config| {
            assert_eq!(config["steerWindowSeconds"], 0);
            config.insert("verbosity".into(), 1.into());
            Ok(())
        })
        .await
        .unwrap();
        let expected = json!({ "engine": "claude", "approvalMode": "normal", "steerEnabled": false, "steerWindowSeconds": 0, "custom": { "keep": true }, "elementStream": false, "verbosity": 1 });
        assert_eq!(fixture.saved(), tb_js::json::stringify_pretty(&expected) + "\n");
    });
}

#[cfg(unix)]
#[test]
fn keeps_the_file_and_its_backup_private() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &str| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    local(async {
        let fixture = fixture();
        fixture.save(r#"{"engine":"codex"}"#);
        std::fs::set_permissions(&fixture.file, std::fs::Permissions::from_mode(0o644)).unwrap();
        fixture.set("locale", "zh").await.unwrap();
        assert_eq!(mode(&fixture.file), 0o600);

        fixture.save("{broken");
        std::fs::set_permissions(&fixture.file, std::fs::Permissions::from_mode(0o400)).unwrap();
        fixture.set("engine", "codex").await.unwrap();
        let backup = fixture.root.join(&fixture.files(".bak")[0]);
        assert_eq!((std::fs::read_to_string(&backup).unwrap().as_str(), mode(&backup)), ("{broken", 0o600));
        assert_eq!(tb_js::json::parse(&fixture.saved()).unwrap(), json!({ "approvalMode": "normal", "engine": "codex" }));
    });
}

#[test]
fn execution_refuses_unusable_permissions_without_showing_the_file() {
    local(async {
        let fixture = fixture();
        for content in [
            None,
            Some("{broken-private-secret"),
            Some("null"),
            Some("[]"),
            Some(r#"{"approvalMode":"typo"}"#),
            Some(r#"{"approvalMode":null}"#),
            Some(r#"{"claudePermissionMode":"bad"}"#),
            Some(r#"{"kimiAutoNeverAskAcknowledged":"true"}"#),
            Some(r#"{"codexRuntime":"bad"}"#),
            Some(r#"{"engine":"unknown"}"#),
            Some(r#"{"engine":"pi","role":"dispatcher"}"#),
        ] {
            match content {
                Some(content) => fixture.save(content),
                None => assert!(!std::path::Path::new(&fixture.file).exists()),
            }
            let error = fixture.execute().await.unwrap_err();
            assert!(error.is("EngineConfigError"), "{content:?}");
            assert!(!error.message().contains("private-secret"));
            assert_eq!(classify_failure(error.message()), FailureCategory::EngineSettings);
            // Repair is read on the next turn without clearing the session or restart.
            fixture.save(r#"{"approvalMode":"normal"}"#);
            assert_eq!(fixture.execute().await.unwrap()["approvalMode"], "normal");
        }
        fixture.save(r#"{"budgetUsd":"bad"}"#);
        let error = read_validated_config_file(&fixture.file, ReadOptions { require_valid_budget: true, ..ReadOptions::execution() }).await.unwrap_err();
        assert_eq!(error.get_str("setting").as_deref(), Some("budget"));
        fixture.save("{}");
        assert!(fixture.execute().await.unwrap().is_empty());
        fixture.save(r#"{"engine":"claude","approvalMode":"normal","budgetUsd":"bad","effort":"ultra"}"#);
        assert_eq!(Value::Object(fixture.execute().await.unwrap()), json!({ "engine": "claude", "approvalMode": "normal" }));
    });
}

#[test]
fn repairing_a_damaged_file_asks_for_approval_again() {
    local(async {
        for content in [r#"{"approvalMode":"normal", broken"#, "null", "[]"] {
            let fixture = fixture();
            fixture.save(content);
            fixture.set("model", "repaired-model").await.unwrap();
            assert_eq!(Value::Object(fixture.execute().await.unwrap()), json!({ "approvalMode": "normal", "model": "repaired-model" }));
            let backups = fixture.files(".bak");
            assert_eq!(backups.len(), 1);
            assert_eq!(std::fs::read_to_string(fixture.root.join(&backups[0])).unwrap(), content);
            // Choosing wider access explicitly after recovery remains possible.
            assert_eq!(update_instance_approval_mode(fixture.root.path(), ApprovalMode::Bypass).await.unwrap(), Engine::Codex);
            assert_eq!(fixture.execute().await.unwrap()["approvalMode"], "bypass");
        }
    });
}

#[test]
fn acknowledges_kimi_auto_only_for_kimi_bypass() {
    local(async {
        let fixture = fixture();
        fixture.save(r#"{"claudePermissionMode":"auto","engine":"kimi"}"#);
        assert_eq!(update_instance_approval_mode(fixture.root.path(), ApprovalMode::Bypass).await.unwrap(), Engine::Kimi);
        assert_eq!(tb_js::json::parse(&fixture.saved()).unwrap(), json!({ "engine": "kimi", "approvalMode": "bypass", "kimiAutoNeverAskAcknowledged": true }));
        update_instance_approval_mode(fixture.root.path(), ApprovalMode::FullAuto).await.unwrap();
        assert_eq!(tb_js::json::parse(&fixture.saved()).unwrap(), json!({ "engine": "kimi", "approvalMode": "full-auto" }));
    });
}

/// Counts calls, and fails the way a broken updater does when asked to.
fn counted(calls: &Rc<Cell<u32>>, failure: Option<&'static str>) -> impl FnOnce(&mut ConfigFile) -> Res + use<> {
    let calls = calls.clone();
    move |config| {
        calls.set(calls.get() + 1);
        config.insert("model".into(), "updated".into());
        failure.map_or(Ok(()), |message| Err(JsError::new(message)))
    }
}

#[test]
fn leaves_a_damaged_file_alone_when_its_backup_cannot_be_made() {
    local(async {
        let calls = Rc::new(Cell::new(0));
        for content in ["{broken", "null"] {
            let fixture = fixture();
            fixture.save(content);
            let backup = format!("{}.corrupt.123.bak", fixture.file);
            std::fs::create_dir(&backup).unwrap();
            let _clock = Clock::at(123);
            update_instance_config(fixture.root.path(), counted(&calls, None)).await.unwrap_err();
            assert_eq!((calls.get(), fixture.saved().as_str()), (0, content));
            // An older backup is never overwritten.
            std::fs::remove_dir(&backup).unwrap();
            std::fs::write(&backup, "preserve this older backup").unwrap();
            let error = update_instance_config(fixture.root.path(), counted(&calls, None)).await.unwrap_err();
            assert_eq!((error.code(), calls.get(), fixture.saved().as_str()), (Some("EEXIST"), 0, content));
            assert_eq!(std::fs::read_to_string(&backup).unwrap(), "preserve this older backup");
        }
    });
}

#[test]
fn a_failed_recovery_changes_nothing_and_can_be_retried() {
    local(async {
        let calls = Rc::new(Cell::new(0));
        for content in ["{broken", "null"] {
            let fixture = fixture();
            fixture.save(content);
            let _clock = Clock::at(123);
            let error = update_instance_config(fixture.root.path(), counted(&calls, Some("fixture update failure"))).await.unwrap_err();
            assert_eq!((error.message(), fixture.saved().as_str()), ("fixture update failure", content));
            assert!(fixture.execute().await.unwrap_err().is("EngineConfigError"));
            CLOCK.set(Some(124));
            fixture.set("model", "retry-model").await.unwrap();
            assert_eq!(Value::Object(fixture.execute().await.unwrap()), json!({ "approvalMode": "normal", "model": "retry-model" }));
        }
    });
}

fn select(before: Value, engine: &str) -> (bool, Value) {
    let mut config = record(before);
    let selection = apply_engine_selection(&mut config, Engine::from_name(engine).unwrap()).unwrap();
    (selection.cleared_model, Value::Object(config))
}

#[test]
fn selecting_an_engine_clears_and_fills_in_what_does_not_carry_over() {
    for (before, engine, cleared, after) in [
        (json!({ "engine": "claude", "model": "opus[1m]", "effort": "xhigh" }), "deepseek", true, json!({ "engine": "deepseek", "approvalMode": "bypass" })),
        (json!({ "engine": "claude", "model": "opus[1m]", "effort": "xhigh" }), "kimi", true, json!({ "engine": "kimi", "approvalMode": "full-auto" })),
        // Another engine's unacknowledged bypass does not become Kimi auto.
        (json!({ "engine": "claude", "approvalMode": "bypass" }), "kimi", false, json!({ "engine": "kimi", "approvalMode": "full-auto" })),
        (
            json!({ "engine": "kimi", "effort": "max", "model": "kimi-k2.5" }),
            "kimi",
            false,
            json!({ "engine": "kimi", "effort": "max", "model": "kimi-k2.5", "approvalMode": "full-auto" }),
        ),
        (json!({}), "kimi", false, json!({ "engine": "kimi", "approvalMode": "full-auto" })),
        (json!({}), "claude", false, json!({ "engine": "claude", "model": "opus", "effort": "xhigh", "approvalMode": "bypass" })),
        (
            json!({ "engine": "codex", "model": "gpt-5.4", "effort": "medium", "codexServiceTier": "fast" }),
            "claude",
            true,
            json!({ "engine": "claude", "effort": "xhigh", "model": "opus", "approvalMode": "bypass" }),
        ),
        (
            json!({ "engine": "claude", "model": "sonnet[1m]" }),
            "claude",
            false,
            json!({ "engine": "claude", "model": "sonnet[1m]", "effort": "xhigh", "approvalMode": "bypass" }),
        ),
        // The Codex model deliberately keeps following the engine's own default.
        (json!({}), "codex", false, json!({ "engine": "codex", "effort": "xhigh", "approvalMode": "bypass" })),
        (
            json!({ "engine": "claude", "model": "opus[1m]", "effort": "max" }),
            "codex",
            true,
            json!({ "engine": "codex", "effort": "xhigh", "approvalMode": "bypass" }),
        ),
        (json!({ "engine": "codex", "effort": "medium" }), "codex", false, json!({ "engine": "codex", "effort": "medium", "approvalMode": "bypass" })),
        (
            json!({ "engine": "codex", "model": "gpt-5.4", "codexServiceTier": "fast" }),
            "antigravity",
            true,
            json!({ "engine": "antigravity", "approvalMode": "bypass" }),
        ),
        (
            json!({ "engine": "antigravity", "effort": "high" }),
            "antigravity",
            false,
            json!({ "engine": "antigravity", "effort": "high", "approvalMode": "bypass" }),
        ),
        (json!({ "engine": "antigravity", "effort": "ultra" }), "antigravity", false, json!({ "engine": "antigravity", "approvalMode": "bypass" })),
        (json!({ "engine": "codex", "approvalMode": "normal" }), "antigravity", false, json!({ "engine": "antigravity", "approvalMode": "normal" })),
        (
            json!({ "engine": "claude", "approvalMode": "full-auto", "effort": "high", "claudeFastMode": true }),
            "pi",
            false,
            json!({ "engine": "pi", "approvalMode": "normal" }),
        ),
        (json!({ "customAgentId": "x" }), "custom-acp", false, json!({ "customAgentId": "x", "engine": "custom-acp", "approvalMode": "normal" })),
        (json!({ "customAgentId": "x", "engine": "custom-acp" }), "omp", false, json!({ "engine": "omp", "approvalMode": "bypass" })),
    ] {
        let label = format!("{before} -> {engine}");
        let (was_cleared, selected) = select(before, engine);
        assert_eq!((was_cleared, selected.to_string()), (cleared, after.to_string()), "{label}");
    }
}

#[test]
fn selecting_an_engine_never_widens_damaged_permissions() {
    for engine in ["codex", "claude", "kimi", "deepseek", "antigravity", "pi"] {
        for previous in [Some(engine), None, Some(if engine == "kimi" { "codex" } else { "kimi" })] {
            for mode in [Value::Null, json!("typo"), json!("normal")] {
                let (_, selected) = select(obj! { "engine" ?: previous, "approvalMode": mode }, engine);
                assert_eq!((&selected["engine"], &selected["approvalMode"]), (&json!(engine), &json!("normal")));
            }
        }
    }
    for (engine, message) in [
        (Engine::Pi, "Pi is available for ordinary Bots, not Superagent Bots."),
        (Engine::Omp, "omp is available for ordinary Bots, not Superagent Bots."),
        (Engine::CustomAcp, "Custom ACP agents are available for ordinary Bots, not Superagent Bots."),
    ] {
        let mut config = record(json!({ "role": "dispatcher", "engine": "claude" }));
        assert_eq!(apply_engine_selection(&mut config, engine).unwrap_err().message(), message);
        assert_eq!(config["engine"], "claude");
    }
}

#[test]
fn an_unreadable_file_is_neither_salvaged_nor_replaced() {
    local(async {
        let root = temp("unreadable");
        std::fs::create_dir(root.join("config.json")).unwrap();
        assert_eq!(load_instance_config(root.path()).await, InstanceConfig::default());
        assert!(LOG.take()[0].starts_with(&format!("Failed to read {}, falling back to defaults: EISDIR", root.join("config.json"))));
        assert!(read_validated_config_file(&root.join("config.json"), ReadOptions::execution()).await.unwrap_err().is("EngineConfigError"));
        let called = Rc::new(Cell::new(false));
        let seen = called.clone();
        let error = update_instance_config(root.path(), move |_| Ok(seen.replace(true))).await.unwrap_err();
        assert_eq!((error.code(), called.get()), (Some("EISDIR"), false));
        assert_eq!(root.names(), ["config.json"]);
    });
}

#[test]
fn keeps_every_field_across_concurrent_updates() {
    local(async {
        let root = temp("concurrent");
        let updates: Vec<_> =
            (0..20).map(|index| update_instance_config(root.path(), move |config| Ok(config.insert(format!("field{index}"), index.into())))).collect();
        for update in updates {
            update.await.unwrap();
        }
        let saved = read_validated_config_file(&root.join("config.json"), ReadOptions::execution()).await.unwrap();
        // They ran in the order in which they were called.
        assert_eq!(saved.values().map(|value| value.as_i64().unwrap()).collect::<Vec<_>>(), (0..20).collect::<Vec<_>>());
        assert_eq!(root.names(), ["config.json"]);
    });
}

#[test]
fn nothing_is_replaced_when_a_file_cannot_be_flushed() {
    local(async {
        for (suffix, runs) in [(".tmp", true), (".bak", false)] {
            let root = temp("flush");
            root.write("config.json", "{broken");
            let _hook = hooks::install(move |step, path| {
                Box::pin(async move { if step == Step::BeforeSync && path.ends_with(suffix) { Err(JsError::new("fixture fsync failure")) } else { Ok(()) } })
            });
            let called = Rc::new(Cell::new(false));
            let seen = called.clone();
            let error = update_instance_config(root.path(), move |_| Ok(seen.replace(true))).await.unwrap_err();
            assert_eq!((error.message(), called.get()), ("fixture fsync failure", runs));
            assert_eq!(root.read("config.json"), "{broken");
            assert!(root.names().iter().all(|name| !name.ends_with(".tmp")));
        }
    });
}

#[test]
fn backs_up_before_it_replaces() {
    local(async {
        let root = temp("order");
        root.write("config.json", "{broken");
        let steps = Rc::new(RefCell::new(Vec::new()));
        let seen = steps.clone();
        let _hook = hooks::install(move |step, path| {
            let kind = if path.ends_with(".bak") {
                "backup"
            } else if path.ends_with(".tmp") {
                "temporary"
            } else {
                "directory"
            };
            seen.borrow_mut().push((step, kind));
            Box::pin(async { Ok(()) })
        });
        update_instance_config(root.path(), |_| Ok(())).await.unwrap();
        let mut expected = vec![(Step::Copied, "backup"), (Step::BeforeSync, "backup"), (Step::Synced, "backup")];
        if cfg!(not(windows)) {
            expected.extend([(Step::BeforeSync, "directory"), (Step::Synced, "directory")]);
        }
        expected.extend([(Step::Written, "temporary"), (Step::BeforeSync, "temporary"), (Step::Synced, "temporary"), (Step::BeforeRename, "temporary")]);
        assert_eq!(*steps.borrow(), expected);
    });
}

#[test]
fn settings_can_be_given_up_until_the_rename() {
    local(async {
        for held in [Step::Written, Step::BeforeSync, Step::Synced] {
            let root = temp("abort");
            let path = root.write("config.json", "old");
            let (reached, release) = (Deferred::<()>::new(), Deferred::<()>::new());
            let (signal, wait) = (reached.clone(), release.promise());
            let _hook = hooks::install(move |step, _| {
                let (signal, wait) = (signal.clone(), wait.clone());
                Box::pin(async move {
                    if step == held {
                        signal.resolve(());
                        wait.await?;
                    }
                    Ok(())
                })
            });
            let controller = AbortController::new();
            let cancel = SettingsCancellation { signal: Some(controller.signal()), ..SettingsCancellation::default() };
            let target = path.clone();
            let write = tb_js::Promise::start(async move { write_settings_json_atomically(&target, &Map::new(), Some(&cancel), None).await });
            reached.promise().await.unwrap();
            controller.abort_with(JsError::new("gateway_disconnected"));
            release.resolve(());
            assert_eq!(write.await.unwrap_err().message(), "gateway_disconnected");
            assert_eq!((root.read("config.json").as_str(), root.names().len()), ("old", 1));
        }
    });
}

#[test]
fn settings_report_the_phase_that_cannot_be_undone() {
    local(async {
        let root = temp("commit");
        let path = root.join("config.json");
        let phases = Rc::new(RefCell::new(Vec::new()));
        let start = {
            let phases = phases.clone();
            Rc::new(move || {
                phases.borrow_mut().push("start");
                let phases = phases.clone();
                Box::new(move || phases.borrow_mut().push("end")) as Box<dyn FnOnce()>
            })
        };
        let cancel = SettingsCancellation { on_commit_start: Some(start), deadline_at: Some(1000), signal: None };
        let clock = Clock::at(999);
        let refused = write_settings_json_atomically(&path, &Map::new(), Some(&cancel), Some(&|| Err(JsError::new("conflict")))).await;
        assert_eq!(refused.unwrap_err().message(), "conflict");
        assert!(phases.borrow().is_empty() && root.names().is_empty());
        write_settings_json_atomically(&path, &record(json!({ "a": 1 })), Some(&cancel), Some(&|| Ok(()))).await.unwrap();
        assert_eq!(*phases.borrow(), ["start", "end"]);
        assert_eq!(root.read("config.json"), "{\n  \"a\": 1\n}\n");
        drop(clock);
        let _clock = Clock::at(1000);
        let late = write_settings_json_atomically(&path, &Map::new(), Some(&cancel), None).await.unwrap_err();
        assert_eq!(late.message(), "gateway_call_timeout");
        assert_eq!(root.names(), ["config.json"]);
        // A failed replacement also ends the phase and leaves nothing behind.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let cancel = SettingsCancellation { deadline_at: None, ..cancel };
        assert!(write_settings_json_atomically(&path, &Map::new(), Some(&cancel), None).await.is_err());
        assert_eq!((phases.borrow().len(), root.names().len()), (4, 1));
    });
}

const MODELS: &str = r#"{"models":[
    {"slug":"own-model","visibility":"list","supported_reasoning_levels":[{"effort":"high"},{"effort":"max"}]},
    {"slug":"hidden-model","visibility":"hide","supported_reasoning_levels":[{"effort":"max"}]},
    {"slug":"twice","visibility":"list","supported_reasoning_levels":[{"effort":"max"}]}, {"slug":"twice","visibility":"list","supported_reasoning_levels":[{"effort":"max"}]},
    {"slug":"low-model","visibility":"list","supported_reasoning_levels":[null,{"effort":"low"}]},
    {"slug":"gpt-5.5","visibility":"list","supported_reasoning_levels":[{"effort":"max"}]}, {"slug":"with space","visibility":"list","supported_reasoning_levels":[{"effort":"max"}]}, null, 3]}"#;

#[test]
fn only_the_users_own_catalog_adds_a_model_with_max() {
    local(async {
        let root = temp("catalog");
        let home = root.join("codex");
        let env = env(&[("CODEX_HOME", &format!(" {home} "))]);
        assert_eq!(codex_catalog_file(&env).await, None);
        root.write("codex/config.toml", "model_catalog_json = \"owner-models.json\"\n[profiles.x]\nmodel_catalog_json = \"other.json\"\n");
        assert_eq!(codex_catalog_file(&env).await, Some(root.join("codex/owner-models.json")));
        assert!(declared_codex_max_models(&env).await.is_empty());
        root.write("codex/owner-models.json", MODELS);
        assert_eq!(declared_codex_max_models(&env).await.into_iter().collect::<Vec<_>>(), ["own-model"]);
        assert!(declares_codex_max(Some("own-model"), Some("max"), Some(&env)).await);
        assert!(!declares_codex_max(Some("own-model"), Some("ultra"), Some(&env)).await);
        assert!(
            !is_custom_codex_max(Some("gpt-5.5"), Some("max"))
                && !is_custom_codex_max(Some(&"x".repeat(129)), Some("max"))
                && !is_custom_codex_max(None, Some("max"))
        );

        // A saved choice of that model survives a reload while the catalog names it.
        root.write("config.json", r#"{"engine":"codex","model":"own-model","effort":"max"}"#);
        let options = ReadOptions { codex_env: Some(&env), ..ReadOptions::execution() };
        let path = root.join("config.json");
        let read = || read_validated_config_file(&path, options);
        assert_eq!(read().await.unwrap()["effort"], "max");
        for damaged in ["{\"models\":[", "", "{\"models\":{}}"] {
            root.write("codex/owner-models.json", damaged);
            assert!(!read().await.unwrap().contains_key("effort"));
        }
        root.write("codex/config.toml", "model_catalog_json = \" \"");
        assert_eq!(codex_catalog_file(&env).await, None);
        root.write("codex/config.toml", "model_catalog_json = [");
        assert_eq!(codex_catalog_file(&env).await, None);

        assert_eq!(codex_catalog_cwd(Some(root.path())).await.as_deref(), Some(root.path()));
        assert_eq!(codex_catalog_cwd(Some(&root.join("config.json"))).await, None);
        assert_eq!((codex_catalog_cwd(Some("src")).await, codex_catalog_cwd(Some("")).await, codex_catalog_cwd(None).await), (None, None, None));
    });
}

#[test]
fn the_desktop_source_needs_the_profile_desktop_made() {
    local(async {
        let root = temp("desktop");
        let web = root.join("web");
        let env_with = |entries: &[(&str, &str)]| env(&[&[("HOME", root.path()), ("USERPROFILE", root.path())], entries].concat());
        let env = env_with(&[("DSH_HOME", &web)]);
        assert_eq!(resolve_deep_seek_config_home(&env, DeepSeekConfigSource::Web).await.unwrap(), web);
        let desktop = |env| async move { resolve_deep_seek_config_home(&env, DeepSeekConfigSource::Desktop).await };
        assert!(desktop(env.clone()).await.unwrap_err().is("DeepSeekDesktopSourceError"));
        let manifest = r#"{"dsh":{"profile":{"bundles":["core"]}}}"#;
        // The usual home also counts when this Bot has its own.
        root.write(".dsh/profiles/desktop/package.json", manifest);
        assert_eq!(desktop(env.clone()).await.unwrap(), root.join(".dsh"));
        root.write("web/profiles/desktop/package.json", manifest);
        assert_eq!(desktop(env.clone()).await.unwrap(), web);
        for bad in [
            r#"{"dsh":{"profile":{"bundles":[]}}}"#,
            r#"{"dsh":{"profile":{"bundles":["a",""]}}}"#,
            "{",
            "null",
            &format!("{manifest}{}", " ".repeat(256 * 1024)),
        ] {
            root.write("web/profiles/desktop/package.json", bad);
            assert_eq!(desktop(env.clone()).await.unwrap(), root.join(".dsh"));
        }
        // An explicit home is the only candidate.
        root.write("own/profiles/desktop/package.json", manifest);
        let quoted = format!(" \"{}\" ", root.join("own"));
        assert_eq!(desktop(env_with(&[("TAROBOT_DSH_DESKTOP_HOME", &quoted)])).await.unwrap(), root.join("own"));
        for wrong in ["relative", &root.join("none")] {
            assert!(desktop(env_with(&[("TAROBOT_DSH_DESKTOP_HOME", wrong)])).await.is_err());
        }
    });
}
