//! Replays the results that bot-worker/vectors/kit-quota.ts recorded from the
//! TypeScript original.
mod common;

use common::{Check, TempDir, run, vectors};
use tb_engine_api::{Engine, Locale};
use tb_engine_kit::account_quota::{self as quota, CatalogModel};
use tb_engine_kit::adapter_account_quota::{AdapterQuotaCache, QuotaCacheOptions, codex_catalog_credential_layers, read_platform_env, resolve_platform_home};
use tb_engine_kit::deepseek_account_quota::{normalize_balance_decimal, parse_deepseek_account_balance};
use tb_engine_kit::engine_quota_scope::{prove_quota_account, quota_account_proof_reply_schema, quota_account_proof_request_schema};
use tb_engine_kit::kimi_account_quota::{normalize_loopback_origin, parse_kimi_managed_usage};
use tb_engine_kit::toml_text::parse_toml;
use tb_engine_kit::user_defaults::{load_codex_user_defaults, render_codex_effort_setting, render_codex_model_setting};
use tb_engine_kit::{Env, Platform};
use tb_js::json::ValueExt;
use tb_js::{Res, Value, json, obj};

fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn engine(value: &Value) -> Engine {
    serde_json::from_value(value.clone()).unwrap()
}

fn env_of(value: &Value) -> Env {
    value.as_object().unwrap().iter().map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned())).collect()
}

fn outcome<T: serde::Serialize>(result: Res<T>) -> Value {
    match result {
        Ok(value) => json!({ "ok": value }),
        Err(error) => json!({ "failed": error.message() }),
    }
}

#[test]
fn native_replies_become_the_same_snapshots() {
    let recorded = vectors("kit-quota");
    let now = recorded["now"].as_i64().unwrap();
    let mut check = Check::default();
    let show = |value: &Value| tb_js::json::stringify(value);
    for row in list(&recorded["codexModes"]) {
        let mode = quota::codex_account_mode(Some(&row[0])).map(|mode| json!([mode.auth_mode, mode.identity, mode.user_id, mode.account_id]));
        check.same(&show(&row[0]), outcome(mode), &row[1]);
    }
    for row in list(&recorded["codex"]) {
        check.same(&show(&row[1]), outcome(quota::parse_codex_quota(Some(&row[0]), Some(&row[1]), now)), &row[2]);
    }
    let mut previous: Option<Value> = None;
    for row in list(&recorded["claudeEvents"]) {
        if row.is_null() {
            previous = None;
            continue;
        }
        assert_eq!(previous.is_some(), row[0] == 1);
        let result = quota::apply_claude_quota_event(previous.as_ref(), &row[1], row[2].as_i64().unwrap()).map(|next| {
            previous = next.or(previous.take());
            previous.clone()
        });
        check.same(&show(&row[1]), outcome(result), &row[3]);
    }
    for row in list(&recorded["claudeUsages"]) {
        check.same(&show(&row[0]), outcome(quota::parse_claude_usage(Some(&row[0]), now)), &row[1]);
    }
    for row in list(&recorded["claudeModels"]) {
        check.same(&show(&row[1]), quota::claude_quota_for_model(&row[0], row[1].as_str()), &row[2]);
    }
    for row in list(&recorded["antigravity"]) {
        check.same(&show(&row[0]), outcome(quota::parse_antigravity_quota(Some(&row[0]), now)), &row[1]);
    }
    for row in list(&recorded["withIds"]) {
        let text = |model: &Value, key: &str| model.str_prop(key).map(str::to_owned);
        let catalog: Vec<_> = list(&row[1]).iter().map(|model| CatalogModel { id: text(model, "id").unwrap(), label: text(model, "label") }).collect();
        check.same("model ids", quota::with_antigravity_model_ids(&row[0], &catalog), &row[2]);
    }
    for row in list(&recorded["versions"]) {
        check.same(row[0].as_str().unwrap(), json!(quota::antigravity_quota_args(row[0].as_str().unwrap())), &row[1]);
    }
    for row in list(&recorded["kimi"]) {
        check.same(&show(&row[0]), outcome(parse_kimi_managed_usage(&row[0], now)), &row[1]);
    }
    for row in list(&recorded["deepseek"]) {
        check.same(&show(&row[0]), outcome(parse_deepseek_account_balance(Some(&row[0]), now, row[1] == true)), &row[2]);
    }
    check.finish(3000);
}

#[test]
fn numbers_origins_and_proofs_match() {
    let recorded = vectors("kit-quota");
    let mut check = Check::default();
    for row in list(&recorded["decimals"]) {
        let text = row[0].as_str().unwrap();
        check.same(text, json!(normalize_balance_decimal(text)), &row[1]);
    }
    for row in list(&recorded["origins"]) {
        let text = row[0].as_str().unwrap();
        check.same(text, json!(normalize_loopback_origin(text)), &row[1]);
    }
    for row in list(&recorded["proofs"]) {
        let [engine_name, account, user, stamp, expected] = list(row) else { panic!() };
        let proof = prove_quota_account(&[7; 32], engine(engine_name), stamp.as_str().unwrap(), account.as_str(), user.as_str());
        let expected_key = expected["ok"].get("accountKey").cloned().unwrap_or(Value::Null);
        check.same("proof", json!(proof.unwrap().map(|proof| proof.account_key)), &expected_key);
    }
    assert!(prove_quota_account(&[7; 31], Engine::Codex, "stamp", Some("a"), Some("u")).is_err());
    for row in list(&recorded["schemas"]) {
        check.same("request", json!(quota_account_proof_request_schema().ok(&row[0]).is_some()), &row[1]);
        check.same("reply", json!(quota_account_proof_reply_schema().ok(&row[0]).is_some()), &row[2]);
    }
    check.finish(1000);
}

#[test]
fn toml_is_read_like_smol_toml() {
    let recorded = vectors("kit-quota");
    let mut check = Check::default();
    for row in list(&recorded["toml"]) {
        let text = row[0].as_str().unwrap();
        let actual = match parse_toml(text) {
            Ok(table) => json!({ "ok": table }),
            Err(_) => json!({ "failed": true }),
        };
        let expected = if row[1].get("failed").is_some() { json!({ "failed": true }) } else { row[1].clone() };
        check.same(text, actual, &expected);
    }
    check.finish(45);
    assert!(parse_toml(&format!("a = {}", i64::MIN)).is_err());
}

/// The only test of this file that changes the process: the recorded digests
/// cover relative paths.
#[test]
fn scopes_have_the_same_digests() {
    let recorded = vectors("kit-quota");
    let directory = TempDir::new("scopes");
    std::env::set_current_dir(&directory.0).unwrap();
    let mut check = Check::default();
    for (index, row) in list(&recorded["scopes"]).iter().enumerate() {
        let spec = &row[0];
        let files = spec["files"].as_object().unwrap();
        for (file, text) in files {
            directory.write(file, text.as_str().unwrap());
        }
        let options = QuotaCacheOptions {
            cwd: spec.str_prop("cwd").map(str::to_owned),
            config_path: files.contains_key("bot/config.json").then(|| "bot/config.json".to_owned()),
            platform: Platform::from_name(spec["platform"].as_str().unwrap()),
            proof_key: vec![7; 32],
        };
        let cache = AdapterQuotaCache::new(engine(&spec["engine"]), "engine-program", env_of(&spec["env"]), options);
        let scope = cache.capture("generation-1");
        let actual = json!({
            "credentialRevision": scope.credential_revision, "accountIdentity": scope.account_identity, "revision": scope.revision,
            "verifiable": scope.verifiable, "authMode": scope.auth_mode,
        });
        let label = tb_js::json::stringify(spec);
        check.same(&format!("scope {index} {}", label.get(..400).unwrap_or(&label)), actual, &row[1]);
        for file in files.keys() {
            std::fs::remove_file(directory.path(file)).unwrap();
        }
    }
    for row in list(&recorded["layers"]) {
        directory.write("layer.toml", row[1].as_str().unwrap());
        let layers = codex_catalog_credential_layers(&["layer.toml".to_owned()], &env_of(&row[0]));
        // The recording has one name for every file outside the folder.
        let inside = format!("{}{}", directory.text(), std::path::MAIN_SEPARATOR);
        let catalogs: Vec<_> = layers.catalogs.iter().map(|file| file.strip_prefix(&inside).unwrap_or("/abs/c.json")).collect();
        let actual = json!({ "material": layers.material, "catalogs": catalogs, "reusable": layers.reusable });
        check.same("layers", actual, &row[2]);
    }
    for row in list(&recorded["platformEnvs"]) {
        let (env, platform) = (env_of(&row[0]), Platform::from_name(row[1].as_str().unwrap()));
        check.same("HOME", json!(read_platform_env(&env, "HOME", platform)), &row[2]);
        check.same("USERPROFILE", json!(read_platform_env(&env, "USERPROFILE", platform)), &row[3]);
        let home = resolve_platform_home(&env, platform);
        let known = ["/h", "/u", "/v"].contains(&home.as_str());
        check.same("home", json!({ "ok": if known { &home } else { "(home)" } }), &row[4]);
    }
    for row in list(&recorded["defaults"]) {
        directory.write("defaults/config.toml", row[0].as_str().unwrap());
        let env: Env = [("CODEX_HOME", "defaults")].into_iter().collect();
        let found = run(load_codex_user_defaults(&env));
        let mut actual = vec![row[0].clone(), json!(found.model), json!(found.effort), json!(found.service_tier)];
        for locale in [Locale::Zh, Locale::En, Locale::Ja] {
            actual.push(json!([
                render_codex_model_setting(None, Some(&found), locale),
                render_codex_effort_setting(Some(""), Some(&found), locale),
                render_codex_model_setting(Some("explicit"), Some(&found), locale),
                render_codex_effort_setting(None, None, locale),
            ]));
        }
        check.same("defaults", Value::Array(actual), row);
    }
    let missing = run(load_codex_user_defaults(&[("CODEX_HOME", "nowhere")].into_iter().collect::<Env>()));
    let actual = obj! { "warning" ?: missing.warning, "path": missing.config_path };
    let file = format!("nowhere{}config.toml", std::path::MAIN_SEPARATOR);
    check.same("missing defaults", actual, &json!({ "warning": format!("ENOENT: no such file or directory, open '{file}'"), "path": file }));
    check.finish(200);
}
