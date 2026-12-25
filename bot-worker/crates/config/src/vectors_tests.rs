//! Replays what `bot-worker/vectors/config.ts` recorded from the original.
use std::collections::HashSet;

use tb_engine_api::{Effort, Engine, EngineOverride};
use tb_engine_kit::env::{Env, Platform};
use tb_engine_kit::executable_scan::{FileInfo, Files};
use tb_js::json::{ValueExt, stringify};
use tb_js::{JsError, Map, Res, Value, json, obj};
use tb_protocol::approval_mode::ApprovalMode;

use crate::config_text::as_javascript;
use crate::files::LOG;
use crate::instance_config::*;
use crate::testing::{local, plain, temp};

fn vectors(section: &str) -> Vec<Value> {
    let text = include_str!("../../../vectors/config.json");
    let all = tb_js::json::parse(text).unwrap();
    all.arr_prop(section).unwrap().clone()
}

fn js_text(value: Value) -> String {
    stringify(&as_javascript(&value))
}

fn opt(value: &Value) -> Option<&str> {
    value.as_str()
}

/// `ConstructorName: message`, as the generator writes it.
fn describe(error: &JsError) -> String {
    format!("{}: {}", error.name(), error.message())
}

fn take_log(path: &str) -> Value {
    json!(LOG.take().into_iter().map(|line| line.replace(path, "$P")).collect::<Vec<_>>())
}

/// The configuration in the shape of the original's object.
fn describe_config(config: &InstanceConfig) -> Map<String, Value> {
    let resume = config.resume.as_ref().map(|resume| {
        obj! { "sessionId": resume.session_id, "dirName": resume.dir_name, "workspacePath": resume.workspace_path, "symlinkPath" ?: resume.symlink_path.clone() }
    });
    let profiles: Vec<Value> =
        config.workspace_profiles.iter().map(|profile| json!({ "name": profile.name, "path": profile.path, "updatedAt": profile.updated_at })).collect();
    let group = &config.group_mode;
    let value = obj! {
        "engine": config.engine.as_str(), "customAgentId" ?: config.custom_agent_id.clone(), "role" ?: config.is_dispatcher.then_some("dispatcher"),
        "claudeChrome": config.claude_chrome, "antigravityRuntime" ?: config.antigravity_acp.then_some("acp"),
        "antigravityLegacyNormal" ?: config.antigravity_legacy_normal.then_some(true), "deepseekConfigSource" ?: config.deepseek_config_source.map(|source| source.as_str()),
        "locale": config.locale.as_str(), "verbosity": config.verbosity, "budgetUsd" ?: config.budget_usd, "effort" ?: config.effort.map(Effort::as_str),
        "model" ?: config.model.clone(), "codexServiceTier" ?: config.codex_service_tier.map(|tier| tier.as_str()), "claudeFastMode" ?: config.claude_fast_mode,
        "ompServiceTier" ?: config.omp_service_tier.map(|tier| tier.as_str()), "elementStream" ?: config.element_stream,
        "disableRuntimeTimeout" ?: config.disable_runtime_timeout, "steerEnabled" ?: config.steer_enabled, "steerWindowSeconds" ?: config.steer_window_seconds,
        "timezone": config.timezone, "resume" ?: resume, "workspacePath" ?: config.workspace_path.clone(), "workspaceProfiles": profiles,
        "groupMode": json!({ "enabled": group.enabled, "allowedChatIds": group.allowed_chat_ids, "listenAllChatIds": group.listen_all_chat_ids }),
    };
    value.as_object().unwrap().clone()
}

#[test]
fn reads_every_recorded_config_like_the_original() {
    local(async {
        let root = temp("read");
        let path = root.join("config.json");
        let codex_env: Env = [("CODEX_HOME", root.join("none"))].into_iter().collect();
        let default = describe_config(&InstanceConfig::default());
        for case in vectors("read") {
            let [text, relaxed, log, loaded, strict, budget, budget_only] = case.as_array().unwrap().as_slice() else { panic!() };
            let text = text.as_str().unwrap();
            root.write("config.json", text);
            let options = |for_execution, require_valid_budget| ReadOptions { for_execution, require_valid_budget, codex_env: Some(&codex_env) };
            LOG.take();
            let config = read_validated_config_file(&path, options(false, false)).await.unwrap();
            assert_eq!(js_text(Value::Object(config.clone())), relaxed.as_str().unwrap(), "{text}");
            // A number beyond the range is already `null` here, see `parse_config`.
            assert_eq!(take_log(&path).to_string(), log.to_string().replace("received Infinity", "received null"), "{text}");
            let mut expected = default.clone();
            tb_js::json::assign(&mut expected, loaded.as_object().unwrap());
            assert_eq!(plain(Value::Object(describe_config(&instance_config(&config)))), plain(Value::Object(expected)), "{text}");
            for (options, wanted) in [(options(true, false), strict), (options(true, true), budget), (options(false, true), budget_only)] {
                let actual = match read_validated_config_file(&path, options).await {
                    Ok(config) => js_text(Value::Object(config)),
                    Err(error) => {
                        assert!(error.is("EngineConfigError"));
                        if error.message().contains("budget") { "budget" } else { "configuration is unreadable" }.to_owned()
                    }
                };
                assert_eq!(actual, wanted.as_str().or(relaxed.as_str()).unwrap(), "{text}");
            }
        }
    });
}

fn change(config: &mut ConfigFile, kind: &str, args: &[Value]) -> Res<Value> {
    let key = args[0].as_str().unwrap();
    match kind {
        "engine" => return apply_engine_selection(config, Engine::from_name(key).unwrap()).map(|done| done.cleared_model.into()),
        "set" => drop(config.insert(key.to_owned(), args[1].clone())),
        _ => drop(config.shift_remove(key)),
    }
    Ok(Value::Null)
}

#[test]
fn leaves_the_same_file_after_every_recorded_change() {
    local(async {
        for case in vectors("write") {
            let root = temp("write");
            let path = root.join("config.json");
            if let Some(text) = case[0].as_str() {
                root.write("config.json", text);
            }
            LOG.take();
            for step in case[1].as_array().unwrap() {
                let [kind, args, wanted, file, backups, log] = step.as_array().unwrap().as_slice() else { panic!() };
                let (kind, args) = (kind.as_str().unwrap().to_owned(), args.as_array().unwrap().clone());
                let result = if kind == "approval" {
                    let mode = ApprovalMode::from_name(args[0].as_str().unwrap()).unwrap();
                    update_instance_approval_mode(root.path(), mode).await.map(|engine| engine.as_str().into())
                } else {
                    update_instance_config(root.path(), move |config| change(config, &kind, &args)).await
                };
                let result = result.map_or_else(|error| describe(&error).into(), |value| json!([value]));
                assert_eq!(result, *wanted, "{case}");
                assert_eq!(std::fs::read_to_string(&path).ok().map_or(Value::Null, Value::from), *file, "{case}");
                assert_eq!(root.names().iter().filter(|name| name.ends_with(".bak")).count() as i64, backups.as_i64().unwrap(), "{case}");
                assert!(!root.names().iter().any(|name| name.ends_with(".tmp")));
                assert_eq!(take_log(&path), *log, "{case}");
            }
        }
    });
}

#[test]
fn knows_the_same_efforts() {
    for case in vectors("effort") {
        let (engine, model) = (Engine::from_name(case[0].as_str().unwrap()).unwrap(), opt(&case[1]));
        let errors: Vec<Option<&str>> = Effort::ALL.iter().map(|effort| engine_effort_validation_error(engine, Some(*effort), model)).collect();
        assert_eq!(json!(errors), case[2], "{case}");
        let messages: Vec<String> = ["max", "x"].iter().map(|effort| unsupported_engine_effort_error(engine, effort, model).message().to_owned()).collect();
        assert_eq!(json!(messages), case[3], "{case}");
    }
    for case in vectors("overrides") {
        let engine = Engine::from_name(case[0].as_str().unwrap()).unwrap();
        let text = |value: &Value, key: &str| value.str_prop(key).map(str::to_owned);
        let requested = case[2].is_object().then(|| EngineOverride {
            model: text(&case[2], "model"),
            effort: case[2].str_prop("effort").and_then(Effort::from_name),
            ..EngineOverride::default()
        });
        let wanted = match case[3].prop("ok") {
            Some(ok) => Ok((text(ok, "model"), text(ok, "effort"))),
            None => Err(text(&case[3], "error").unwrap()),
        };
        let actual = resolve_engine_override(engine, (text(&case[1], "model"), text(&case[1], "effort")), requested.as_ref());
        assert_eq!(actual.map_err(|error| describe(&error)), wanted, "{case}");
    }
    for case in vectors("inputs") {
        assert_eq!(normalize_model_command_input(opt(&case[0]).and_then(Engine::from_name), opt(&case[1]).unwrap()), opt(&case[2]).unwrap());
    }
    assert_eq!(
        tb_protocol::config_file_schema::config_file_schema().keys(),
        vectors("keys").iter().map(|key| key.as_str().unwrap().to_owned()).collect::<Vec<_>>()
    );
}

struct Disk(HashSet<String>);
impl Files for Disk {
    fn runnable(&self, file: &str, _: Platform) -> bool {
        self.0.contains(file)
    }
    fn stat(&self, _: &str) -> Option<FileInfo> {
        None
    }
    fn read(&self, _: &str, _: usize) -> Option<Vec<u8>> {
        None
    }
}

fn env_of(value: &Value) -> Env {
    value.as_object().unwrap().iter().map(|(name, value)| (name.as_str(), value.as_str().unwrap())).collect()
}

fn disk_of(value: &Value) -> Disk {
    Disk(value.as_array().unwrap().iter().map(|file| file.as_str().unwrap().to_owned()).collect())
}

#[test]
fn finds_the_same_programs_on_every_platform() {
    for case in vectors("programs") {
        let (platform, env, disk) = (Platform::from_name(case[0].as_str().unwrap()), env_of(&case[1]), disk_of(&case[2]));
        let found = [
            tb_engine_kit::pi_executable::resolve_pi_executable_in(&disk, &env, platform),
            tb_engine_kit::omp_executable::resolve_omp_executable_in(&disk, &env, platform),
            tb_engine_kit::opencode_executable::resolve_opencode_executable_in(&disk, &env, platform),
            tb_engine_kit::deepseek_executable::resolve_deepseek_executable_in(&disk, &env, platform),
        ];
        assert_eq!(json!(found), case[3], "{case}");
    }
    for case in vectors("launches") {
        let (platform, env, disk) = (Platform::from_name(case[0].as_str().unwrap()), env_of(&case[1]), disk_of(&case[2]));
        let found = tb_engine_kit::engine_process::resolve_launch_command(&disk, case[3].as_str().unwrap(), &env, platform);
        assert_eq!(json!([found, found, found]), case[4], "{case}");
    }
}

#[cfg(unix)]
#[test]
fn places_an_instance_like_the_original() {
    use crate::config::{resolve_bridge_config, resolve_config};
    let describe_app = |config: Res<crate::config::AppConfig>| match config {
        Err(error) => json!({ "error": describe(&error) }),
        Ok(app) => json!({ "ok": {
            "instanceName": app.instance_name, "telegramBotToken": app.telegram_bot_token, "stateDir": app.state_dir, "inboxDir": app.inbox_dir,
            "accessStatePath": app.access_state_path, "sessionStatePath": app.session_state_path, "runtimeLogPath": app.runtime_log_path,
            "codexExecutable": app.codex_executable, "deepseekExecutable": app.deepseek_executable, "deepseekHome": app.deepseek_home,
            "kimiExecutable": app.kimi_executable, "antigravityExecutable": app.antigravity_executable,
        } }),
    };
    // The other programs depend on what this computer has installed; the search itself is checked above.
    let comparable = |value: &Value| {
        let mut value = value.clone();
        if let Some(Value::Object(app)) = value.get_mut("ok") {
            ["piExecutable", "ompExecutable", "opencodeExecutable"].iter().for_each(|key| drop(app.shift_remove(*key)));
        }
        value
    };
    for case in vectors("apps").iter().filter(|case| case[1] == json!(0)) {
        let env = env_of(&case[0]);
        assert_eq!(describe_app(resolve_config(&env)), comparable(&case[2]), "{case}");
        assert_eq!(describe_app(resolve_bridge_config(&env)), comparable(&case[3]), "{case}");
    }
    let root = temp("kimi");
    let home: Env = [("HOME", root.path())].into_iter().collect();
    assert_eq!(crate::config::resolve_default_kimi_executable(&home), "kimi");
    let installed = root.write(".kimi-code/bin/kimi", "");
    assert_eq!(crate::config::resolve_default_kimi_executable(&home), installed);
    for case in vectors("dirs") {
        let (env, cwd) = (env_of(&case[0]), opt(&case[1]));
        let found = [
            tb_engine_kit::omp_executable::omp_agent_dir(&env, "/home/a", cwd),
            tb_engine_kit::omp_executable::omp_native_sessions_dir(&env, "/home/a", cwd),
            tb_engine_kit::opencode_executable::opencode_config_dir(&env, "/home/a", cwd),
        ];
        assert_eq!(json!(found), json!([case[2], case[3], case[4]]), "{case}");
    }
}

#[test]
fn recognises_the_same_paths() {
    use crate::file_paths::*;
    for case in vectors("names") {
        let name = case[0].as_str().unwrap();
        let found = json!([name, is_absolute_file_path(name), is_static_placeholder_file_path(name), is_likely_copied_placeholder_file_path(name)]);
        assert_eq!(found, case);
    }
}
