//! Replays what `bot-worker/vectors/config-models.ts` recorded from the
//! original, with the same fake programs.
use tb_engine_api::{Effort, Engine, EngineOverride, Locale};
use tb_engine_kit::Env;
use tb_engine_kit::env::Platform;
use tb_engine_kit::user_defaults::CodexUserDefaults;
use tb_js::json::ValueExt;
use tb_js::{Value, json, obj};

use crate::antigravity_acp_support::*;
use crate::antigravity_models::*;
use crate::antigravity_turn_model::resolve_antigravity_turn_model;
use crate::cli_model_discovery::*;
use crate::custom_catalog_max::*;
use crate::deepseek_models::*;
use crate::engine_settings_display::*;
use crate::kimi_models::read_kimi_model_config;
use crate::model_catalog::*;
use crate::model_choice::ModelChoice;
use crate::omp_model_discovery::{OmpDefaultState, OmpModelCatalog, discover_omp_models};
use crate::opencode_model_discovery::*;
use crate::pi_model_discovery::discover_pi_models;
use crate::pi_models::*;
use crate::testing::{Programs, local, outcome, plain, sources, temp};

thread_local!(static VECTORS: Value = tb_js::json::parse(include_str!("../../../vectors/config-models.json")).unwrap());

/// Every case of a section, as the list of its parts.
fn each(section: &str, check: impl Fn(&[Value])) {
    let cases = VECTORS.with(|all| all.arr_prop(section).unwrap().clone());
    assert!(!cases.is_empty());
    for case in cases {
        check(case.as_array().unwrap());
    }
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn owned(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn engine(value: &Value) -> Engine {
    Engine::from_name(text(value)).unwrap()
}

fn environment(value: &Value) -> Env {
    value.as_object().unwrap().iter().map(|(name, value)| (name.as_str(), text(value))).collect()
}

/// The recorded rows of a picker as this crate holds them.
fn choices(value: &Value) -> Vec<ModelChoice> {
    let known = |effort: &Value| Effort::from_name(text(effort)).map_or("", Effort::as_str);
    let row = |row: &Value| ModelChoice {
        id: row.str_prop("id").unwrap().to_owned(),
        label: row.str_prop("label").map(str::to_owned),
        provider: row.str_prop("provider").map(str::to_owned),
        model_id: row.str_prop("modelId").map(str::to_owned),
        efforts: row.arr_prop("efforts").unwrap().iter().map(known).collect(),
    };
    value.as_array().unwrap().iter().map(row).collect()
}

#[test]
fn names_pi_models_like_the_original() {
    each("piEncode", |case| assert_eq!(encode_pi_model(text(&case[0]), text(&case[1])), text(&case[2])));
    each("piDecode", |case| {
        let decoded = decode_pi_model(text(&case[0])).map(|(provider, model)| json!({ "provider": provider, "modelId": model }));
        assert_eq!(decoded.unwrap_or_default(), case[1], "{case:?}");
    });
    each("piParse", |case| {
        let rows = case[0].as_array().cloned().unwrap_or_default();
        assert_eq!(json!(parse_pi_models(&rows)), case[1], "{case:?}");
    });
}

fn describe_deepseek(catalog: &DeepSeekModelCatalog) -> Value {
    obj! {
        "status": catalog.status.as_str(), "models": choice_rows(&catalog.models), "failureReason" ?: catalog.failure_reason.map(DeepSeekCatalogFailure::as_str),
        "sourceUnavailable" ?: catalog.source_unavailable.then_some(true), "defaultModel" ?: catalog.default_model.as_ref(), "defaultEffort" ?: catalog.default_effort.as_ref(),
    }
}

#[test]
fn reads_deepseek_catalogs_like_the_original() {
    each("deepseekEncode", |case| assert_eq!(outcome(encode_deep_seek_model(text(&case[0]), text(&case[1])).map(Value::from)), case[2], "{case:?}"));
    each("deepseekDecode", |case| {
        let decoded = decode_deep_seek_model(text(&case[0])).map(|(provider, model)| json!({ "provider": provider, "modelId": model }));
        assert_eq!(decoded.unwrap_or_default(), case[1], "{case:?}");
    });
    each("deepseekParse", |case| {
        let catalog = parse_deep_seek_model_catalog(&case[0]);
        assert_eq!(describe_deepseek(&catalog), case[1], "{case:?}");
        for wanted in case[2].as_array().unwrap() {
            assert_eq!(find_deep_seek_model(&catalog.models, text(&wanted[0])).map(|model| model.id.clone()), owned(&wanted[1]), "{case:?}");
        }
    });
}

#[test]
fn reads_kimi_configurations_like_the_original() {
    local(async {
        let home = temp("kimi");
        let env: Env = [("HOME", home.path())].into_iter().collect();
        for case in VECTORS.with(|all| all.arr_prop("kimi").unwrap().clone()) {
            home.write(".kimi-code/config.toml", text(&case[0]));
            assert_eq!(read_kimi_model_config(&env, None).await.to_value(), case[1], "{case}");
        }
    });
}

#[test]
fn reads_antigravity_answers_like_the_original() {
    let asked =
        ["", "gemini-4-argon", "gemini-4-argon-high", "gemini-4-argon-xhigh", "gemini-3.8-flash", "gemini-pro-orchestrator", "unknown", "id/with/slash"];
    each("antigravityParse", |case| {
        let models = parse_antigravity_models(text(&case[0]));
        assert_eq!(json!(models), case[1], "{case:?}");
        assert_eq!(json!(asked.map(|model| antigravity_effort_choices(&models, model))), case[2], "{case:?}");
    });
    each("antigravityPreset", |case| assert_eq!(antigravity_preset_effort(case[0].as_str()), case[1].as_str()));
    each("antigravityVersion", |case| {
        let version = text(&case[0]);
        assert_eq!(json!([version, antigravity_version_supports_acp(version), antigravity_version_supports_swarm(version)]), json!(case));
    });
    each("antigravityEnv", |case| {
        let platform = match text(&case[1]) {
            "darwin" => Platform::Darwin,
            "win32" => Platform::Win32,
            _ => Platform::Linux,
        };
        assert_eq!(apply_antigravity_child_env(&environment(&case[0]), platform), environment(&case[2]), "{case:?}");
    });
}

fn describe_models(found: &DiscoveredModels) -> Value {
    let tier = |tier: &DiscoveredServiceTier| obj! { "id": tier.id, "name": tier.name, "description" ?: tier.description.as_ref() };
    let model = |model: &DiscoveredModel| {
        obj! {
            "id": model.id, "label" ?: model.label.as_ref(), "resolvedModel" ?: model.resolved_model.as_ref(), "supportsFastMode" ?: model.supports_fast_mode, "efforts": model.efforts,
            "serviceTiers" ?: model.service_tiers.as_ref().map(|tiers| tiers.iter().map(tier).collect::<Vec<_>>()), "defaultServiceTier" ?: model.default_service_tier.as_ref(),
        }
    };
    obj! {
        "models": found.models.iter().map(model).collect::<Vec<_>>(), "defaultLabel" ?: found.default_label.as_ref(), "defaultModel" ?: found.default_model.as_ref(),
        "fastModeState" ?: found.fast_mode_state_on.map(|on| if on { "on" } else { "off" }), "fastModeDisabledReason" ?: found.fast_mode_disabled_reason.as_ref(),
        "defaultSupportsFastMode" ?: found.default_supports_fast_mode, "hasSpeedMetadata" ?: found.has_speed_metadata.then_some(true),
    }
}

#[test]
fn reads_the_answers_of_the_command_lines_like_the_original() {
    each("claudeParse", |case| assert_eq!(describe_models(&parse_claude_models(&case[0])), case[1], "{case:?}"));
    each("codexParse", |case| assert_eq!(describe_models(&parse_codex_models(case[0].as_array().unwrap())), case[1], "{case:?}"));
    each("codexPages", |case| {
        let mut pages = CodexModelPages::default();
        let steps = case[1].as_array().unwrap();
        for (page, step) in case[0].as_array().unwrap().iter().zip(steps) {
            let params = pages.params();
            let answer = match pages.accept(page) {
                Ok(found) => found.map_or(Value::Null, |found| json!({ "found": describe_models(&found) })),
                Err(error) => error.message().into(),
            };
            assert_eq!(json!([params, answer]), *step, "{case:?}");
        }
    });
    each("opencodeEffort", |case| assert_eq!(json!([case[0], to_opencode_effort(case[0].as_str()), from_opencode_effort(case[0].as_str())]), json!(case)));
    each("opencodeOptions", |case| assert_eq!(json!(parse_opencode_effort_options(case[0].as_array().unwrap())), case[1], "{case:?}"));
}

#[test]
fn offers_and_shows_the_same_efforts() {
    each("efforts", |case| assert_eq!(json!(model_effort_choices(engine(&case[0]), text(&case[1]), &choices(&case[2]))), case[3], "{case:?}"));
    each("display", |case| {
        let defaults = case[2].is_object().then(|| CodexUserDefaults {
            config_path: case[2].str_prop("configPath").unwrap().to_owned(),
            model: case[2].str_prop("model").map(str::to_owned),
            effort: case[2].str_prop("effort").map(str::to_owned),
            service_tier: None,
            warning: case[2].str_prop("warning").map(str::to_owned),
        });
        let (engine, explicit, defaults, locale) = (engine(&case[0]), case[1].as_str(), defaults.as_ref(), Locale::from_name(text(&case[3])).unwrap());
        assert_eq!(render_engine_model_setting(engine, explicit, defaults, locale), text(&case[4]), "{case:?}");
        assert_eq!(render_engine_effort_setting(engine, explicit, defaults, locale), text(&case[5]), "{case:?}");
    });
}

#[test]
fn reads_every_engine_s_list_like_the_original() {
    local(async {
        let sources = sources();
        for case in VECTORS.with(|all| all.arr_prop("catalog").unwrap().clone()) {
            let [name, plan, options, files, extra, cwd, wanted, log] = case.as_array().unwrap().as_slice() else { panic!() };
            let mut programs = Programs::new(plan, files);
            for (name, value) in extra.as_object().unwrap() {
                programs.env.set(name, text(value));
            }
            let cwd = Some(text(cwd)).filter(|cwd| !cwd.is_empty()).map(|cwd| programs.root.join(cwd));
            let opencode_models = options.arr_prop("openCodeModels").into_iter().flatten().filter_map(owned).collect();
            let options = ModelCatalogOptions { opencode_models, ..ModelCatalogOptions::default() };
            let read = read_model_catalog(&sources, engine(name), &programs.env, cwd.as_deref(), false, options).await.unwrap();
            assert_eq!(plain(read.to_value()), *wanted, "{case}");
            if let Some(log) = log.as_str() {
                assert_eq!(programs.log(), log, "{case}");
            }
        }
    });
}

fn describe_omp(catalog: &OmpModelCatalog) -> Value {
    let state = |state: &OmpDefaultState| {
        obj! {
            "fastModeSupported" ?: state.fast_mode_supported, "fastModeEnabled" ?: state.fast_mode_enabled, "fastModeActive" ?: state.fast_mode_active,
            "slowModeSupported" ?: state.slow_mode_supported, "slowModeEnabled" ?: state.slow_mode_enabled, "slowModeScope" ?: state.slow_mode_scope.as_ref(),
        }
    };
    let speeds: serde_json::Map<String, Value> = catalog
        .speed_by_model
        .iter()
        .map(|(id, speed)| {
            let costs: serde_json::Map<String, Value> = speed.service_tier_cost.iter().map(|(tier, cost)| (tier.clone(), json!(cost))).collect();
            (id.clone(), obj! { "serviceTiers" ?: speed.service_tiers.as_ref(), "serviceTierCost" ?: (!costs.is_empty()).then_some(costs) })
        })
        .collect();
    obj! {
        "status": catalog.status.as_str(), "models": catalog.models, "defaultModel" ?: catalog.default_model.as_ref(),
        "speedByModel" ?: (!speeds.is_empty()).then_some(speeds), "defaultState" ?: catalog.default_state.as_ref().map(state),
    }
}

#[test]
fn reads_what_pi_and_omp_say_like_the_original() {
    local(async {
        let sources = sources();
        for case in VECTORS.with(|all| all.arr_prop("discovered").unwrap().clone()) {
            let programs = Programs::new(&case[1], &Value::Null);
            let cwd = Some(text(&case[2])).filter(|cwd| !cwd.is_empty()).map(|cwd| programs.root.join(cwd));
            let read = if case[0] == "pi" {
                discover_pi_models(&sources.pi, &programs.env, cwd.as_deref(), false).await.unwrap().to_value()
            } else {
                describe_omp(&discover_omp_models(&sources.omp, &programs.env, cwd.as_deref(), false, None).await.unwrap())
            };
            assert_eq!(plain(read), case[3], "{case}");
        }
    });
}

#[test]
fn resolves_antigravity_turns_like_the_original() {
    local(async {
        for case in VECTORS.with(|all| all.arr_prop("turnModel").unwrap().clone()) {
            let mut programs = Programs::new(&case[2], &Value::Null);
            let executable = programs.env.get("ANTIGRAVITY_EXECUTABLE").unwrap().to_owned();
            programs.env.set("ANTIGRAVITY_EXECUTABLE", "/nowhere");
            let model = |value: &Value| value.str_prop("model").map(str::to_owned);
            let requested = case[1].is_object().then(|| EngineOverride {
                model: model(&case[1]),
                effort: case[1].str_prop("effort").and_then(Effort::from_name),
                antigravity_conversation: case[1].bool_prop("antigravityConversation") == Some(true),
            });
            let configured = (model(&case[0]), case[0].str_prop("effort").map(str::to_owned));
            let resolved = resolve_antigravity_turn_model(configured, requested.as_ref(), &executable, &programs.env).await;
            assert_eq!(outcome(resolved.map(|(model, effort)| obj! { "model" ?: model, "effort" ?: effort })), case[3], "{case}");
        }
    });
}

#[test]
fn asks_antigravity_for_its_version_like_the_original() {
    local(async {
        for case in VECTORS.with(|all| all.arr_prop("probe").unwrap().clone()) {
            let mut programs = Programs::new(&obj! { "version" ?: case[0].as_str() }, &Value::Null);
            let executable = programs.env.get("ANTIGRAVITY_EXECUTABLE").unwrap().to_owned();
            let swarm_env = programs.env.clone();
            programs.env.set("TELEGRAM_BOT_TOKEN", "x");
            let status = probe_antigravity_acp_version(&executable, &programs.env).await;
            let swarm = antigravity_supports_swarm(&executable, &swarm_env).await;
            assert_eq!(json!([format!("{status:?}").to_lowercase(), swarm]), case[1], "{case}");
            assert_eq!(programs.log(), text(&case[2]));
        }
    });
}

#[test]
fn checks_a_custom_max_like_the_original() {
    local(async {
        for case in VECTORS.with(|all| all.arr_prop("customMax").unwrap().clone()) {
            let programs = Programs::new(&case[3], &case[0]);
            let (model, effort, env) = (case[1].as_str(), case[2].as_str(), &programs.env);
            let work = programs.root.join("work");
            let answers = [
                is_custom_codex_max(model, effort),
                declares_codex_max(model, effort, Some(env)).await,
                verify_custom_codex_max(model, effort, env, Some(&work)).await,
            ];
            assert_eq!(json!(answers), case[4], "{case}");
        }
    });
}

#[test]
fn keeps_a_reader_s_answer_until_it_is_old() {
    // A second read within the time joins or repeats the first one.
    local(async {
        let programs = Programs::new(&json!({ "models": "gemini-4-argon-high\tArgon\n" }), &Value::Null);
        let read = |reread| discover_antigravity_models(&programs.env, reread);
        let (first, second) = (read(false), read(true));
        assert!(first.same(&second));
        first.await.unwrap();
        read(false).await.unwrap();
        assert_eq!(programs.log().lines().count(), 1);
        read(true).await.unwrap();
        assert_eq!(programs.log().lines().count(), 2);
    });
}
