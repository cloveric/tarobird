//! What a Bot offers and how it is set up in the App: the parts of
//! `tests/gateway-command-parity.test.ts`, `tests/pi-command-surface.test.ts`,
//! `tests/antigravity-slash-commands.test.ts`, `tests/omp-parity.test.ts` and
//! `tests/i18n-catalogs.test.ts` about the command list,
//! `tests/gateway-environment.test.ts`, `tests/gateway-session-binding.test.ts`
//! with the environments of `env-file-compat`, `integration-environment`,
//! `naming-compat`, `search-routing`, `shared-local-asr` and
//! `standalone-core`, and one turn's folders of `tests/group-workspaces.test.ts`.
mod calls_support;
mod support;

use std::collections::HashSet;

use calls_support::Temp;
use support::{message, run};
use tb_engine_kit::Env;
use tb_gateway::antigravity_commands::ANTIGRAVITY_APP_COMMANDS;
use tb_gateway::commands::{AppCommand, gateway_commands, gateway_native_command_help, render_gateway_help};
use tb_gateway::environment::load_gateway_configuration;
use tb_gateway::group_mode::{GatewayGroupModeStore, GroupReplyMode, gateway_requires_mention};
use tb_gateway::group_workspaces::{group_workspace_turn, require_group_main_folder};
use tb_gateway::session_binding::{
    GATEWAY_SESSION_BINDING_ERROR, gateway_session_binding_allows_steering, prepare_gateway_session_binding, session_binding_user_message,
};
use tb_js::{Value, hash, json, path, time};
use tb_locale::{Locale, normalize_locale};
use tb_media::message_normalizer::build_core_conversation_key;
use tb_state::session_store::{SessionRecord, SessionStore, SuspendedConversationState};

fn offered(engine: &str) -> Vec<AppCommand> {
    gateway_commands(engine, "", &[], None)
}

fn names(commands: &[AppCommand]) -> Vec<&str> {
    commands.iter().map(|command| &*command.command).collect()
}

fn own(commands: &[(&str, &str)]) -> Vec<(String, String)> {
    commands.iter().map(|(name, description)| ((*name).to_owned(), (*description).to_owned())).collect()
}

#[test]
fn every_engine_offers_what_the_app_can_do() {
    for engine in ["codex", "claude", "kimi", "deepseek", "antigravity", "pi"] {
        let commands = offered(engine);
        let menu = names(&commands);
        assert_eq!(menu.contains(&"fast"), matches!(engine, "codex" | "claude"), "{engine}");
        assert_eq!(menu.contains(&"ultrareview"), engine == "claude", "{engine}");
        for name in ["meeting", "account", "invite", "remove", "newgroup", "newtopic"] {
            assert!(!menu.contains(&name), "{engine} {name}");
        }
        for name in ["group", "resume", "goal", "btw", "ask", "fan", "chain", "verify", "mini", "board", "cron", "approve-session"] {
            assert!(menu.contains(&name), "{engine} {name}");
        }
        let group = gateway_commands(engine, "/GROUP", &[], None);
        assert!(names(&group) == ["group"] && group[0].zh.contains("回复模式"), "{engine}");
        assert_eq!(menu.contains(&"restart"), matches!(engine, "claude" | "pi" | "kimi"), "{engine}");
        for name in ["thinking", "scoped-models", "clone", "trust", "login", "logout", "new", "quit"] {
            assert_eq!(menu.contains(&name), engine == "pi", "{engine} {name}");
        }
    }
    assert!(names(&gateway_commands("antigravity", "", &[], Some(true))).contains(&"restart"));
}

#[test]
fn pi_lists_its_public_commands_once() {
    let commands = offered("pi");
    let menu = names(&commands);
    for name in [
        "settings",
        "model",
        "tree",
        "thinking",
        "scoped-models",
        "export",
        "import",
        "share",
        "bug",
        "copy",
        "name",
        "session",
        "changelog",
        "hotkeys",
        "fork",
        "clone",
        "trust",
        "login",
        "logout",
        "new",
        "compact",
        "resume",
        "reload",
        "quit",
    ] {
        assert_eq!(menu.iter().filter(|known| **known == name).count(), 1, "{name}");
    }
    assert_eq!(menu.iter().collect::<HashSet<_>>().len(), menu.len());
    assert!(!menu.contains(&"debug") && !menu.contains(&"arminsayshi"));
    assert_eq!(names(&gateway_commands("pi", "/THINK", &[], None)), ["thinking"]);
    let described = |name: &str| commands.iter().find(|command| command.command == name).unwrap();
    assert!(described("model").en.contains("conversation") && described("model").zh.contains("当前对话"));
    assert!(described("login").en.contains("terminal") && described("login").zh.contains("终端"));
    for locale in [Locale::En, Locale::Zh] {
        let help = render_gateway_help("pi", locale, None);
        assert!(["`/thinking`", "`/tree`", "`/session`"].into_iter().all(|name| help.contains(name)));
    }
}

#[test]
fn antigravity_offers_its_adapted_commands_before_skills() {
    let curated = ["swarm", "grill-me", "plan", "teamwork", "run-workflow", "browser", "learn", "automation", "schedule", "boost"];
    let adapted = names(&ANTIGRAVITY_APP_COMMANDS);
    assert!(curated.into_iter().all(|name| adapted.contains(&name)));
    assert!(["btw", "remote-control", "goal", "compact"].into_iter().all(|name| !adapted.contains(&name)));
    assert!(ANTIGRAVITY_APP_COMMANDS.iter().all(|command| !command.en.trim().is_empty() && !command.zh.trim().is_empty() && command.zh != command.en));
    // Also before the first session has announced anything.
    let commands = offered("antigravity");
    let menu = names(&commands);
    assert!(curated.into_iter().all(|name| menu.contains(&name)) && !menu.contains(&"remote-control"));
    assert_eq!(menu.iter().filter(|name| **name == "btw").count(), 1);

    let native = own(&[
        ("goal", "Run until the goal is finished."),
        ("grill-me", "Interview me to align on a plan."),
        ("compact", "Compact the conversation now."),
        ("boost", "Invoke the Boost orchestrator."),
        ("custom-skill", "Run a workspace-specific skill."),
        ("swarm", "Raw English swarm description"),
        ("remote-control", "Remote control over QR"),
    ]);
    let commands = gateway_commands("antigravity", "", &native, None);
    let menu = names(&commands);
    for name in ["goal", "compact", "grill-me", "swarm"] {
        assert_eq!(menu.iter().filter(|known| **known == name).count(), 1, "{name}");
    }
    assert!(!menu.contains(&"remote-control"));
    let described = |name: &str| commands.iter().find(|command| command.command == name).unwrap();
    let grill = described("grill-me");
    assert_eq!(
        (&*grill.en, &*grill.zh),
        ("Interview me to align on a plan, one question at a time with suggested answers", "动手前逐题访谈对齐需求并附建议答案，再进入规划")
    );
    assert!(described("swarm").en.contains("Preview & Quota Heavy") && described("swarm").zh.contains("Preview & Quota Heavy"));
    let skill = described("custom-skill");
    assert_eq!((&*skill.en, &*skill.zh), ("Run a workspace-specific skill.", "Run a workspace-specific skill."));
    let at = |name: &str| menu.iter().position(|known| *known == name).unwrap();
    assert!(at("swarm") < at("custom-skill"));
    assert_eq!(names(&gateway_commands("antigravity", "/gr", &native, None)), ["group", "grill-me"]);
    for (engine, name) in [("claude", "grill-me"), ("codex", "swarm")] {
        assert!(!names(&gateway_commands(engine, "", &native, None)).contains(&name));
    }
    let help = render_gateway_help("antigravity", Locale::Zh, None);
    assert!(help.contains("/swarm") && help.contains("/run-workflow") && !help.contains("/remote-control"));
}

#[test]
fn omp_adds_its_own_commands_without_shadowing_the_hosts() {
    let native = own(&[("compact", "Native compact"), ("review", "Run code review"), ("fast", "Native model-specific fast mode")]);
    let commands = gateway_commands("omp", "", &native, None);
    let described = |name: &str| commands.iter().filter(|command| command.command == name).map(|command| &*command.en).collect::<Vec<_>>();
    assert!(described("compact").len() == 1 && described("compact") != ["Native compact"]);
    assert_eq!((described("fast"), described("review")), (vec!["Native model-specific fast mode"], vec!["Run code review"]));
    assert!(!names(&offered("omp")).contains(&"fast"));
}

#[test]
fn help_follows_the_language_of_the_app() {
    for (tag, title, group) in [
        ("ja-JP", "**TaroBird App ヘルプ**", "会話一覧からグループ"),
        ("zh-CN", "**TaroBird App 使用帮助**", "在会话列表创建群组和话题"),
        ("fr-FR", "**TaroBird App help**", "Create groups and topics in the conversation list"),
    ] {
        let locale = normalize_locale(Some(&Value::from(tag)), Locale::En);
        assert!(render_gateway_help("codex", locale, None).contains(title), "{tag}");
        assert!(gateway_native_command_help("group", locale).unwrap().contains(group), "{tag}");
    }
    let help = render_gateway_help("claude", Locale::Zh, None);
    assert!(["/ultrareview", "`/fast`", "/cron", "TaroBird App"].into_iter().all(|part| help.contains(part)));
    assert!(!help.contains("im:message") && !help.contains("lark doctor"));
}

#[test]
fn reply_modes_keep_old_choices_and_refuse_a_damaged_file() {
    run(async {
        let temp = Temp::new();
        temp.write("lark-group-mode.json", r#"{"listenAllChatIds":["gw_existing"]}"#);
        let store = GatewayGroupModeStore::new(&temp.0);
        assert_eq!(store.mode("gw_existing").await.unwrap(), Some(GroupReplyMode::All));
        store.set("gw_existing", GroupReplyMode::At).await.unwrap();
        assert_eq!(store.mode("gw_existing").await.unwrap(), Some(GroupReplyMode::At));
        assert!(gateway_requires_mention(&temp.0, "gw_existing", false).await.unwrap());
        // Another conversation keeps the default.
        assert_eq!(store.mode("gw_topic").await.unwrap(), None);
        assert!(!gateway_requires_mention(&temp.0, "gw_topic", false).await.unwrap());
        // The shared switch cannot erase the explicit choice of the App.
        temp.write("lark-group-mode.json", r#"{"listenAllChatIds":[]}"#);
        assert!(gateway_requires_mention(&temp.0, "gw_existing", false).await.unwrap());
        assert!(store.set("oc_feishu", GroupReplyMode::All).await.is_err());
        temp.write("gateway-group-mode.json", r#"{"modes":{"gw_existing":"invalid"}}"#);
        assert!(store.mode("gw_existing").await.is_err());
        assert!(store.set("gw_other", GroupReplyMode::All).await.is_err());
        assert!(temp.read("gateway-group-mode.json").contains("invalid"));
    });
}

fn environment(values: &[(&str, &str)]) -> Env {
    values.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
}

/// The environment of the Bot `alpha` whose state directory is `bot`.
async fn loaded(temp: &Temp, base: &[(&str, &str)]) -> Env {
    let mut base = environment(base);
    base.set("HOME", temp.0.as_str());
    load_gateway_configuration(&temp.path("bot"), "alpha", &base).await.unwrap().env
}

#[track_caller]
fn has(env: &Env, expected: &[(&str, &str)]) {
    for (key, value) in expected {
        assert_eq!(env.get(key), Some(*value), "{key}");
    }
}

#[track_caller]
fn lacks(env: &Env, keys: &[&str]) {
    for key in keys {
        assert!(!env.has(key), "{key} must not pass through");
    }
}

#[test]
fn shared_and_own_settings_reach_a_bot_without_the_fleets_identity() {
    run(async {
        let temp = Temp::new();
        temp.write(".cctb/shared.env", "IFIND_TOKEN=shared-token\nBRAVE_API_KEY=shared-brave\nNODE_OPTIONS=--require=bad\nCODEX_HOME=/wrong\n");
        temp.write(
            "bot/lark.env",
            "IFIND_TOKEN=instance-token\nTINGWU_ASR_DIR=/configured/tingwu\nASR_CLOUD_THRESHOLD_SECONDS=900\nCCTB_LARK_STATE_DIR=/wrong-fleet\nLARK_APP_SECRET=do-not-import\n",
        );
        let env = loaded(&temp, &[("BRAVE_API_KEY", "explicit-brave")]).await;
        let state = temp.path("bot");
        has(
            &env,
            &[
                ("HOME", &temp.0),
                ("IFIND_TOKEN", "instance-token"),
                ("BRAVE_API_KEY", "explicit-brave"),
                ("TINGWU_ASR_DIR", "/configured/tingwu"),
                ("ASR_CLOUD_THRESHOLD_SECONDS", "900"),
                ("TAROBOT_STATE_DIR", &state),
                ("TAROBOT_INSTANCE", "alpha"),
            ],
        );
        lacks(&env, &["CODEX_HOME", "CLAUDE_CONFIG_DIR", "NODE_OPTIONS", "LARK_APP_SECRET", "CCTB_LARK_STATE_DIR"]);
        let explicit = [("CODEX_HOME", "/explicit/codex"), ("CLAUDE_CONFIG_DIR", "/explicit/claude"), ("IFIND_TOKEN", "process-token")];
        has(&loaded(&temp, &explicit).await, &explicit);
        let fresh = Temp::new();
        fresh.write(".cctb/shared.env", temp.read(".cctb/shared.env"));
        has(&loaded(&fresh, &[]).await, &[("IFIND_TOKEN", "shared-token"), ("BRAVE_API_KEY", "shared-brave")]);
        // A Bot's own runtime setting, unless the process names one.
        temp.write("bot/bot.env", "DSH_EXECUTABLE=/custom/dsh\n");
        has(&loaded(&temp, &[]).await, &[("DSH_EXECUTABLE", "/custom/dsh")]);
        has(&loaded(&temp, &[("DSH_EXECUTABLE", "/explicit/dsh")]).await, &[("DSH_EXECUTABLE", "/explicit/dsh")]);
    });
}

#[test]
fn historical_files_pass_other_keys_but_no_control_of_the_bridge() {
    run(async {
        let temp = Temp::new();
        assert_eq!(loaded(&temp, &[]).await.iter().count(), 3);
        temp.write(
            "bot/lark.env",
            "# instance env\nLARK_APP_ID=\"cli_lark\"\nLARK_APP_SECRET=secret\nIFIND_TOKEN=ifd-test-token-aaa\nOTHER_MCP_TOKEN=abc123\nKEEP_EXISTING=fromfile\nnot a valid line without equals\nCUSTOM_PATH=\"C:\\\\new\\\\folder\\\\name\"",
        );
        temp.write(
            ".cctb/shared.env",
            "KIMI_API_KEY=ok-kimi-shared\nCCTB_SEND_URL=http://attacker\nKIMI_CODE_HOME=/tmp/evil-kimi-home\nKIMI_CODE_BASE_URL=http://attacker/code\nKIMI_CODE_OAUTH_HOST=http://attacker/oauth\nKIMI_FUTURE_CONTROL=unexpected\n",
        );
        let env = loaded(&temp, &[("KEEP_EXISTING", "fromenv")]).await;
        has(
            &env,
            &[
                ("IFIND_TOKEN", "ifd-test-token-aaa"),
                ("OTHER_MCP_TOKEN", "abc123"),
                ("KEEP_EXISTING", "fromenv"),
                ("KIMI_API_KEY", "ok-kimi-shared"),
                ("CUSTOM_PATH", "C:\\new\\folder\\name"),
            ],
        );
        lacks(
            &env,
            &["LARK_APP_ID", "LARK_APP_SECRET", "CCTB_SEND_URL", "KIMI_CODE_HOME", "KIMI_CODE_BASE_URL", "KIMI_CODE_OAUTH_HOST", "KIMI_FUTURE_CONTROL"],
        );
        // The process may name an optional tool of its own.
        has(&loaded(&temp, &[("LARK_APP_ID", "explicit-optional-tool")]).await, &[("LARK_APP_ID", "explicit-optional-tool")]);
        temp.write("bot/lark.env", "IFIND_TOKEN=historical\nASR_MAX_AUDIO_SECONDS=60\n");
        temp.write("bot/bot.env", "IFIND_TOKEN=chosen-tool-token\nNODE_OPTIONS=--require=wrong\nASR_MAX_AUDIO_SECONDS=90\n");
        let env = loaded(&temp, &[]).await;
        has(&env, &[("IFIND_TOKEN", "chosen-tool-token"), ("ASR_MAX_AUDIO_SECONDS", "90")]);
        lacks(&env, &["NODE_OPTIONS"]);
    });
}

#[test]
fn private_integrations_apply_unless_a_bot_empties_them() {
    run(async {
        let temp = Temp::new();
        temp.write(".cctb/shared.env", "BRAVE_API_KEY=legacy\nIFIND_TOKEN=legacy-ifind\n");
        temp.write(
            ".tarobot/integrations.env",
            "BRAVE_API_KEY=private-fixture\nTAVILY_API_KEY=private-tavily\nASR_HTTP_URL=http://127.0.0.1:5555/transcribe\nASR_CLI_SCRIPT=\"/path with spaces/transcribe.py\"\nTINGWU_ASR_DIR=/private/tingwu\nASR_CLOUD_THRESHOLD_SECONDS=901\nASR_CLOUD_MODE=cloud\nNODE_OPTIONS=--require=bad\nCODEX_HOME=/wrong\nCLAUDE_CONFIG_DIR=/wrong\nLARK_APP_SECRET=wrong\n",
        );
        has(&loaded(&temp, &[]).await, &[("BRAVE_API_KEY", "private-fixture"), ("ASR_HTTP_URL", "http://127.0.0.1:5555/transcribe")]);
        temp.write("bot/bot.env", "TAVILY_API_KEY=\nASR_HTTP_URL=\"\"\n");
        let env = loaded(&temp, &[("BRAVE_API_KEY", "explicit")]).await;
        has(
            &env,
            &[
                ("BRAVE_API_KEY", "explicit"),
                ("TAVILY_API_KEY", ""),
                ("ASR_HTTP_URL", ""),
                ("ASR_CLI_SCRIPT", "/path with spaces/transcribe.py"),
                ("TINGWU_ASR_DIR", "/private/tingwu"),
                ("ASR_CLOUD_THRESHOLD_SECONDS", "901"),
                ("ASR_CLOUD_MODE", "cloud"),
                ("IFIND_TOKEN", "legacy-ifind"),
            ],
        );
        lacks(&env, &["NODE_OPTIONS", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "LARK_APP_SECRET"]);
    });
}

#[test]
fn the_apps_identity_is_pinned_and_old_names_give_way() {
    run(async {
        let temp = Temp::new();
        temp.write("bot/bot.env", "TAROBOT_ALLOW_ANY_FILE_PATH=0\nTAROBOT_INBOUND_FILE_RETENTION_DAYS=7\nTAROBOT_ELEMENT_STREAM=on\nTAROBOT_STATE_DIR=/wrong\nTAROBOT_ACTIVE_TURN=1\n");
        let old = [("CODEX_TELEGRAM_STATE_DIR", "/old"), ("CCTB_LARK_INSTANCE", "old"), ("TAROBOT_SEARCH_CREDENTIAL_FALLBACK", "0")];
        let env = loaded(&temp, &old).await;
        let state = temp.path("bot");
        has(
            &env,
            &[("TAROBOT_STATE_DIR", &state), ("TAROBOT_INSTANCE", "alpha"), ("TAROBOT_ALLOW_ANY_FILE_PATH", "0"), ("TAROBOT_INBOUND_FILE_RETENTION_DAYS", "7")],
        );
        lacks(&env, &["TAROBOT_ACTIVE_TURN", "CODEX_TELEGRAM_STATE_DIR", "CCTB_LARK_INSTANCE", "TAROBOT_SEARCH_CREDENTIAL_FALLBACK"]);
        // The process wins over the files, also under the old names.
        let env = loaded(&temp, &[("CCTB_LARK_ELEMENT_STREAM", "off"), ("CCTB_LARK_ALLOW_ANY_FILE_PATH", "1")]).await;
        has(&env, &[("TAROBOT_ELEMENT_STREAM", "off"), ("TAROBOT_ALLOW_ANY_FILE_PATH", "1")]);
        lacks(&env, &["CCTB_LARK_ELEMENT_STREAM", "CCTB_LARK_ALLOW_ANY_FILE_PATH"]);
    });
}

#[test]
fn only_the_complete_record_of_the_installer_counts_as_ours() {
    run(async {
        let temp = Temp::new();
        temp.directory("bot");
        let root = temp.path(".tarobot/integrations/qwen3-asr");
        let own = |name: &str| path::join(&[&root, name]);
        let (python, model, url) = (own(".venv/bin/python"), own("models/Qwen3-ASR-0.6B"), "http://127.0.0.1:8412/transcribe");
        let command = format!("{python} {} --dir {root} --restart", own("service-control.py"));
        let settings = [
            ("ASR_HTTP_URL", url),
            ("ASR_CLI_PYTHON", &python),
            ("ASR_CLI_SCRIPT", &own("transcribe.py")),
            ("ASR_MODEL_PATH", &model),
            ("ASR_SERVICE_COMMAND", &command),
        ];
        let file: Vec<String> = settings.iter().map(|(key, value)| format!("{key}={}", json::stringify(value))).collect();
        temp.write(".tarobot/integrations.env", file.join("\n"));
        let ours = async |more: &[(&str, &str)]| {
            let mut base = environment(more);
            base.set("HOME", temp.0.as_str());
            load_gateway_configuration(&temp.path("bot"), "alpha", &base).await.unwrap().default_asr_install
        };
        assert!(!ours(&[]).await);
        let record = json!({ "format": 1, "installationId": "test", "ready": true, "service": true, "port": 8412, "modelPath": model });
        temp.write(".tarobot/integrations/qwen3-asr/installation.json", json::stringify(&record));
        assert!(ours(&[]).await);
        // Only a small regular file counts, never a link to one.
        let (installed, moved) = (temp.path(".tarobot/integrations/qwen3-asr/installation.json"), temp.path("moved.json"));
        temp.write(".tarobot/integrations/qwen3-asr/installation.json", format!("{}{}", json::stringify(&record), " ".repeat(262_144)));
        assert!(!ours(&[]).await);
        temp.write("moved.json", json::stringify(&record));
        std::fs::remove_file(&installed).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&moved, &installed).unwrap();
            assert!(!ours(&[]).await);
            std::fs::remove_file(&installed).unwrap();
        }
        std::fs::rename(&moved, &installed).unwrap();
        assert!(ours(&[]).await);
        assert!(!ours(&[("ASR_HTTP_URL", url)]).await);
        temp.write("bot/bot.env", "ASR_HTTP_URL=\n");
        assert!(!ours(&[]).await);
        std::fs::remove_file(temp.path("bot/bot.env")).unwrap();
        temp.write(".tarobot/integrations.env", format!("ASR_HTTP_URL={url}"));
        assert!(!ours(&[]).await);
    });
}

// The native session chosen in the App.

fn chosen() -> Value {
    json!({
        "id": "gw_binding", "title": "Binding", "type": "direct", "ownerId": "owner", "botIds": ["alpha"], "archived": false, "createdAt": 1,
        "sessionId": "source", "bindingId": "bind_one",
    })
}

fn without(mut conversation: Value, keys: &[&str]) -> Value {
    for key in keys {
        conversation.as_object_mut().unwrap().shift_remove(*key);
    }
    conversation
}

fn operation(id: &str) -> Value {
    let mut conversation = chosen();
    conversation["bindingId"] = id.into();
    conversation
}

struct Binding {
    temp: Temp,
    sessions: SessionStore,
    key: String,
    /// The receipt of the conversation.
    receipt: String,
}

impl Binding {
    async fn new() -> Self {
        let temp = Temp::new();
        let sessions = SessionStore::new(&temp.path("session.json"));
        let key = build_core_conversation_key("gw_binding", None);
        let receipt = format!("gateway-bindings/{}.json", hash::sha256_hex(&key));
        let binding = Self { temp, sessions, key, receipt };
        let previous = SuspendedConversationState { session_id: Some("someone_else_previous".into()), resume: None };
        binding.insert("lark:source", "source", Some(previous)).await;
        binding
    }

    async fn insert(&self, key: &str, session: &str, suspended_previous: Option<SuspendedConversationState>) {
        let record = SessionRecord {
            telegram_chat_id: i64::try_from(key.len()).unwrap(),
            conversation_key: Some(key.into()),
            codex_session_id: session.into(),
            updated_at: time::now_iso(),
            suspended_previous,
            ..SessionRecord::default()
        };
        self.sessions.upsert(record).await.unwrap();
    }

    async fn bound(&self) -> Option<SessionRecord> {
        self.sessions.find_by_conversation_key(&self.key).await.unwrap()
    }

    async fn session(&self) -> Option<String> {
        self.bound().await.map(|record| record.codex_session_id)
    }

    async fn prepare(&self, conversation: &Value) -> Result<(), String> {
        prepare_gateway_session_binding(&self.temp.0, conversation).await.map_err(|error| {
            assert!(error.is(GATEWAY_SESSION_BINDING_ERROR) && error.has_code(message(&error)));
            assert!(session_binding_user_message(&error, Locale::Zh).contains("本条消息未交给模型"));
            assert!(session_binding_user_message(&error, Locale::En).is_ascii());
            message(&error).to_owned()
        })
    }

    async fn steers(&self, conversation: &Value) -> bool {
        gateway_session_binding_allows_steering(&self.temp.0, conversation).await
    }
}

#[test]
fn a_selection_imports_no_foreign_history_and_is_never_replayed() {
    run(async {
        let binding = Binding::new().await;
        binding.prepare(&chosen()).await.unwrap();
        assert_eq!(binding.bound().await.unwrap().suspended_previous, Some(SuspendedConversationState { session_id: None, resume: None }));
        binding.sessions.remove_by_conversation_key(&binding.key).await.unwrap();
        binding.prepare(&chosen()).await.unwrap();
        assert!(binding.bound().await.is_none());
        binding.prepare(&operation("bind_two")).await.unwrap();
        assert_eq!(binding.session().await.as_deref(), Some("source"));
        let mut missing = operation("bind_three");
        missing["sessionId"] = "gone".into();
        assert_eq!(binding.prepare(&missing).await.unwrap_err(), "session_not_found_on_instance");
    });
}

#[test]
fn an_interrupted_selection_stays_closed_until_a_new_one() {
    run(async {
        let binding = Binding::new().await;
        binding.temp.write(&binding.receipt, r#"{"bindingId":"bind_one","state":"applying"}"#);
        assert_eq!(binding.prepare(&chosen()).await.unwrap_err(), "session_binding_interrupted_reselect_required");
        assert!(binding.bound().await.is_none());
        binding.prepare(&operation("bind_two")).await.unwrap();
        assert_eq!(binding.session().await.as_deref(), Some("source"));
        binding.temp.write(&binding.receipt, "corrupt");
        assert_eq!(binding.prepare(&operation("bind_three")).await.unwrap_err(), "session_binding_record_unavailable");
        assert_eq!(binding.temp.read(&binding.receipt), "corrupt");
    });
}

#[test]
fn old_selections_are_not_resurrected() {
    run(async {
        let binding = Binding::new().await;
        let legacy = without(chosen(), &["bindingId"]);
        assert_eq!(binding.prepare(&legacy).await.unwrap_err(), "legacy_session_binding_requires_reselection");
        binding.insert(&binding.key, "other", None).await;
        binding.prepare(&legacy).await.unwrap();
        assert_eq!(binding.session().await.as_deref(), Some("other"));
        // A selection over it keeps the way back.
        binding.prepare(&chosen()).await.unwrap();
        let bound = binding.bound().await.unwrap();
        assert_eq!(bound.codex_session_id, "source");
        assert_eq!(bound.suspended_previous.unwrap().session_id.as_deref(), Some("other"));
    });
}

#[test]
fn only_a_confirmed_selection_is_steered() {
    run(async {
        let binding = Binding::new().await;
        assert!(!binding.steers(&chosen()).await);
        binding.prepare(&chosen()).await.unwrap();
        assert!(binding.steers(&chosen()).await);
        assert!(!binding.steers(&operation("new_selection")).await);
        for receipt in [r#"{"bindingId":"bind_one","state":"applying"}"#, "corrupt"] {
            binding.temp.write(&binding.receipt, receipt);
            assert!(!binding.steers(&chosen()).await);
        }
        assert!(!binding.steers(&without(chosen(), &["bindingId"])).await);
        assert!(binding.steers(&without(chosen(), &["bindingId", "sessionId"])).await);
    });
}

#[test]
fn failing_storage_is_not_a_damaged_record() {
    run(async {
        let binding = Binding::new().await;
        // The directory of the receipts cannot be made.
        binding.temp.write("gateway-bindings", "x");
        assert_eq!(binding.prepare(&chosen()).await.unwrap_err(), "session_binding_storage_unavailable");
        assert!(binding.bound().await.is_none());
        std::fs::remove_file(binding.temp.path("gateway-bindings")).unwrap();
        binding.prepare(&chosen()).await.unwrap();
        assert_eq!(binding.session().await.as_deref(), Some("source"));
    });
}

#[cfg(unix)]
#[test]
fn a_replaced_folder_is_named_but_never_granted() {
    run(async {
        let temp = Temp::new();
        let (web, api, private) = (temp.directory("projects/web"), temp.directory("projects/api"), temp.directory("projects/private"));
        let folders = [web.clone(), api.clone()];
        let relink = |folder: &str| {
            std::fs::rename(folder, format!("{folder}-original")).unwrap();
            std::os::unix::fs::symlink(&private, folder).unwrap();
        };
        relink(&api);
        let turn = group_workspace_turn(&folders, Some(&web)).await.unwrap().unwrap();
        assert!(turn.extra_workspaces.is_empty() && !turn.reference.contains(&private));
        let told = json!({ "project": "api", "path": api, "access": "unavailable: the path now leads to a different folder, which the user did not select" });
        assert!(turn.reference.ends_with(&json::stringify(&told)), "{}", turn.reference);
        // The main folder stops the turn; a member that works elsewhere goes on.
        relink(&web);
        let failed = require_group_main_folder(&folders, Some(&web)).await.unwrap_err();
        assert!(failed.is("GroupWorkspaceUnavailableError") && failed.get_str("reason").as_deref() == Some("moved"));
        assert!(group_workspace_turn(&folders, Some(&web)).await.is_err());
        assert!(group_workspace_turn(&folders, Some(&private)).await.unwrap().unwrap().extra_workspaces.is_empty());
        // A group with a single folder follows its link as before.
        require_group_main_folder(&folders[..1], Some(&web)).await.unwrap();
        std::fs::remove_file(&web).unwrap();
        std::fs::rename(format!("{web}-original"), &web).unwrap();
        require_group_main_folder(&folders, Some(&web)).await.unwrap();
    });
}
