//! `/fast`
use tb_config::instance_config::InstanceConfig;
use tb_engine_api::{Engine, Locale};
use tb_engine_kit::user_defaults::load_codex_user_defaults;
use tb_js::json::ValueExt;
use tb_js::string::{is_space, trim};
use tb_js::{Res, Value, json};
use tb_locale::host_t;
use tb_protocol::speed::normalize_codex_service_tier;

use super::super::outside;
use super::super::status::{codex_fast_mode_label, on_off};
use super::{change_config, revision, settings_of};
use crate::settings::settings;

fn tier<'a>(settings: &'a Value, id: &str) -> Option<&'a Value> {
    settings.arr_prop("tiers").into_iter().flatten().find(|tier| tier.str_prop("id") == Some(id))
}

/// Why the tier cannot be chosen.
fn refusal(settings: &Value, tier: Option<&Value>, locale: Locale) -> String {
    let reason = tier.and_then(|tier| tier.str_prop("reason")).or_else(|| settings.str_prop("reason"));
    reason.map_or_else(|| host_t!(locale, "未通过原生能力检查"), str::to_owned)
}

pub(crate) async fn handle_core_fast_command(state_dir: &str, config: &InstanceConfig, action: &str, locale: Locale) -> Res<String> {
    let action = trim(action).to_lowercase();
    let words: Vec<&str> = action.split(is_space).filter(|word| !word.is_empty()).collect();
    let usage = || Ok(host_t!(locale, "用法: /fast [on|off|status]"));
    let (primary, confirmed) = match words.as_slice() {
        [] => ("status", false),
        [primary] => (*primary, false),
        [primary, "confirm" | "--confirm"] => (*primary, true),
        _ => return usage(),
    };
    // Without the second word; an empty command is the status.
    let alone = words.len() == 1;
    let on = matches!(primary, "on" | "enable" | "fast");
    let off = alone && matches!(primary, "off" | "disable" | "standard" | "default");
    match config.engine {
        Engine::Claude if on => enable_claude(state_dir, confirmed, locale).await,
        Engine::Claude if off => {
            change_config(state_dir, |config| {
                config.insert("claudeFastMode".to_owned(), false.into());
            })
            .await?;
            Ok(host_t!(locale, "Claude Fast Mode 已关闭。"))
        }
        Engine::Claude if primary == "ultrafast" => Ok(host_t!(locale, "Claude Code 不提供 Ultrafast 档位，仅支持 Fast 模式（/fast on|off|status）。")),
        Engine::Claude if alone && primary == "status" => Ok(host_t!(locale, "Claude Fast Mode：{0}", on_off(config.claude_fast_mode == Some(true), locale))),
        Engine::Claude => usage(),
        Engine::Codex if alone && on => {
            set_codex_tier(state_dir, "fast").await?;
            Ok(host_t!(locale, "Codex Fast Mode 已开启。支持的模型会更快，但会消耗更多 credits。"))
        }
        Engine::Codex if matches!(primary, "priority" | "ultrafast") => enable_codex(state_dir, primary, confirmed, locale).await,
        Engine::Codex if alone && primary == "flex" => {
            set_codex_tier(state_dir, "flex").await?;
            Ok(host_t!(locale, "Codex 速度模式已设为 Flex（低成本、较高延迟）。"))
        }
        Engine::Codex if off => {
            let defaults = load_codex_user_defaults(&outside::env()).await;
            let inherited = normalize_codex_service_tier(defaults.service_tier.as_deref().map(Value::from).as_ref());
            if inherited.is_some_and(|tier| tier.as_str() != "default") {
                // Override inherited CODEX_HOME/config.toml service_tier without modifying global CLI config.
                set_codex_tier(state_dir, "default").await?;
            } else {
                change_config(state_dir, |config| {
                    config.shift_remove("codexServiceTier");
                })
                .await?;
            }
            Ok(host_t!(locale, "Codex Fast Mode 已关闭。"))
        }
        Engine::Codex if alone && primary == "status" => {
            let defaults = if config.codex_service_tier.is_some() { None } else { Some(load_codex_user_defaults(&outside::env()).await) };
            Ok(host_t!(locale, "Codex Fast Mode：{0}", codex_fast_mode_label(config, defaults.as_ref(), locale)))
        }
        Engine::Codex => usage(),
        engine => Ok(host_t!(locale, "当前引擎（{0}）不支持原生 Fast Mode。", engine.as_str())),
    }
}

async fn set_codex_tier(state_dir: &str, tier: &'static str) -> Res {
    change_config(state_dir, move |config| {
        config.insert("codexServiceTier".to_owned(), tier.into());
    })
    .await
}

async fn enable_claude(state_dir: &str, confirmed: bool, locale: Locale) -> Res<String> {
    let port = settings()?;
    let before = port.speed_settings(state_dir.to_owned(), Engine::Claude, None).await?;
    let Ok(before) = settings_of(&before) else {
        return Ok(host_t!(locale, "当前引擎或 CLI 版本暂不支持开启 Claude Fast Mode。"));
    };
    let fast = tier(before, "fast");
    let eligible = before.bool_prop("supported") == Some(true) && fast.is_some_and(|tier| tier.bool_prop("eligible") == Some(true));
    if !eligible {
        return Ok(host_t!(locale, "当前模型或账号暂不支持开启 Claude Fast Mode：{0}", refusal(before, fast, locale)));
    }
    if !confirmed {
        return Ok(host_t!(
            locale,
            "启用 Claude Fast Mode 会按更高单价消耗额度并使用独立 prompt cache（仅对支持的模型生效），本次尚未修改设置。请在聊天内打开「速度模式」确认，或发送 `/fast on confirm` 确认启用。"
        ));
    }
    let patch = json!({ "revision": revision(before), "tier": "fast" });
    let written = port.speed_settings(state_dir.to_owned(), Engine::Claude, Some(patch)).await?;
    Ok(match settings_of(&written) {
        Err((error, detail)) => host_t!(locale, "当前模型或账号暂不支持开启 Claude Fast Mode：{0}", detail.unwrap_or(error)),
        Ok(_) => host_t!(locale, "Claude Fast Mode 已开启（通过 --settings fastMode=true 应用；支持的模型输出更快，会消耗更多额度并使用独立 prompt cache）。"),
    })
}

async fn enable_codex(state_dir: &str, wanted: &str, confirmed: bool, locale: Locale) -> Res<String> {
    let port = settings()?;
    let before = port.speed_settings(state_dir.to_owned(), Engine::Codex, None).await?;
    let Ok(before) = settings_of(&before) else {
        return Ok(host_t!(locale, "当前模型或 CLI 暂不支持设置该 Codex 速度档位。"));
    };
    let option = tier(before, wanted);
    let label = option.and_then(|option| option.str_prop("label")).unwrap_or(if wanted == "ultrafast" { "Ultrafast" } else { "Fast" });
    if option.is_none_or(|option| option.bool_prop("eligible") != Some(true)) {
        return Ok(host_t!(locale, "当前模型或 CLI 暂不支持启用 {0}：{1}", label, refusal(before, option, locale)));
    }
    if !confirmed {
        return Ok(host_t!(
            locale,
            "启用 Codex {0} 会消耗更多额度或 credits（仅对支持的模型生效），本次尚未修改设置。请在聊天内打开「速度模式」确认，或发送 `/fast {1} confirm` 确认启用。",
            label,
            wanted
        ));
    }
    let patch = json!({ "revision": revision(before), "tier": wanted });
    let written = port.speed_settings(state_dir.to_owned(), Engine::Codex, Some(patch)).await?;
    Ok(match settings_of(&written) {
        Err((error, detail)) => host_t!(locale, "当前模型或 CLI 暂不支持启用 {0}：{1}", label, detail.unwrap_or(error)),
        Ok(_) if wanted == "ultrafast" => {
            host_t!(locale, "Codex 速度模式已设为 Ultrafast（仅支持该档位的模型生效，不支持的模型会回退到标准速度；会消耗更多 credits）。")
        }
        Ok(_) => host_t!(locale, "Codex Fast Mode 已开启。支持的模型会更快，但会消耗更多 credits。"),
    })
}

/// A slash command can race a settings panel on another device. Re-read the
/// committed value under the same lock and apply only a real change.
pub(crate) async fn apply_changed_speed(input: &crate::commands::CommandInput, before: &InstanceConfig) {
    use tb_config::instance_config::{ReadOptions, config_path, instance_config, read_validated_config_file};
    use tb_core_api::BridgeSetSpeed;
    use tb_engine_api::SpeedTier;
    use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};

    let path = config_path(&input.state_dir);
    let (engine, codex, claude) = (before.engine, before.codex_service_tier, before.claude_fast_mode);
    let bridge = input.bridge.clone();
    let apply = {
        let path = path.clone();
        move || async move {
            let saved = instance_config(&read_validated_config_file(&path, ReadOptions::default()).await?);
            if saved.engine != engine {
                return Ok(());
            }
            let tier = match engine {
                Engine::Codex if saved.codex_service_tier != codex => saved.codex_service_tier.unwrap_or(SpeedTier::Default),
                Engine::Claude if saved.claude_fast_mode != claude => {
                    if saved.claude_fast_mode == Some(true) {
                        SpeedTier::Fast
                    } else {
                        SpeedTier::Default
                    }
                }
                _ => return Ok(()),
            };
            let _ = bridge.set_speed_state(BridgeSetSpeed { scope: None, tier, cancel: None, expected_model: None }).await?;
            Ok(())
        }
    };
    let _ = with_file_mutex(&path, apply, FileMutexOptions::default()).await;
}
