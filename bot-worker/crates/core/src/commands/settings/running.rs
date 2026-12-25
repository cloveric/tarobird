//! `/stream`, `/timeout` and `/steer`: how a running turn is shown, limited and
//! influenced.
use tb_config::instance_config::{DEFAULT_STEER_WINDOW_SECONDS, InstanceConfig};
use tb_engine_api::{Engine, Locale};
use tb_engine_kit::runtime_timeout_message::{RuntimeTimeoutAction, render_runtime_timeout_message};
use tb_js::string::trim;
use tb_js::{Res, re};
use tb_locale::host_t;

use super::super::outside;
use super::super::status::on_off;
use super::change_config;

/// /stream toggles the native typewriter on run cards. Off = every update goes
/// through the full-card patch path — the pre-v0.1.160 behavior. Instance-level,
/// persisted; applies from the NEXT turn (the running turn's controller already
/// captured the flag).
pub(crate) async fn handle_core_stream_command(state_dir: &str, config: &InstanceConfig, action: &str, locale: Locale) -> Res<String> {
    let env = outside::env();
    let forced = env.get("TAROBOT_ELEMENT_STREAM").or_else(|| env.get("CCTB_LARK_ELEMENT_STREAM")).unwrap_or_default();
    let env_off = matches!(trim(forced).to_lowercase().as_str(), "off" | "0" | "false");
    let env_note = |shown: bool| {
        if shown {
            host_t!(locale, "\n注意：环境变量 TAROBOT_ELEMENT_STREAM=off 当前强制关闭流式，此设置暂不生效。")
        } else {
            String::new()
        }
    };
    Ok(match action {
        "on" | "enable" => {
            change_config(state_dir, |config| {
                config.shift_remove("elementStream");
            })
            .await?;
            host_t!(locale, "流式打字机已开启，下一轮回答生效。") + &env_note(env_off)
        }
        "off" | "disable" => {
            change_config(state_dir, |config| {
                config.insert("elementStream".to_owned(), false.into());
            })
            .await?;
            host_t!(locale, "流式打字机已关闭，回答改回整卡刷新模式（打字机之前的行为），下一轮回答生效。")
        }
        "status" => {
            let configured = config.element_stream != Some(false);
            host_t!(locale, "流式打字机：{0}{1}", on_off(configured && !env_off, locale), env_note(configured && env_off))
        }
        _ => host_t!(locale, "用法: /stream [on|off|status]"),
    })
}

pub(crate) async fn handle_core_timeout_command(state_dir: &str, config: &InstanceConfig, action: &str, locale: Locale) -> Res<String> {
    let engine = Some(config.engine);
    Ok(match action {
        "off" | "disable" | "long" | "unlimited" => {
            change_config(state_dir, |config| {
                config.insert("disableRuntimeTimeout".to_owned(), true.into());
            })
            .await?;
            render_runtime_timeout_message(engine, false, RuntimeTimeoutAction::Off, locale)
        }
        "on" | "enable" | "default" => {
            change_config(state_dir, |config| {
                config.shift_remove("disableRuntimeTimeout");
            })
            .await?;
            render_runtime_timeout_message(engine, true, RuntimeTimeoutAction::On, locale)
        }
        "status" => render_runtime_timeout_message(engine, config.disable_runtime_timeout != Some(true), RuntimeTimeoutAction::Status, locale),
        _ => host_t!(locale, "用法: /timeout [on|off|status]"),
    })
}

/// What a `/steer` command asks for.
#[derive(Clone, Copy)]
enum Steer {
    Off,
    On,
    Default,
    /// `0` is without limit.
    Window(u64),
    Refused,
    Status,
    Usage,
}

fn parse_steer(action: &str) -> Steer {
    match action {
        "off" | "disable" => return Steer::Off,
        "on" | "enable" => return Steer::On,
        // Zero in ANY spelling (0s / 0秒 / 0m / 0分 / 0分钟) means unlimited, same
        // as the bare "0": `/steer 0s` used to error while `/steer 0` lifted the
        // window, which read as arbitrary.
        "unlimited" | "always" | "不限" => return Steer::Window(0),
        "default" | "reset" => return Steer::Default,
        "status" => return Steer::Status,
        _ => {}
    }
    let seconds = re!(r"^(\d+)\s*(?:s|秒)?$").exec(action).map(|found| (found.at(1).to_owned(), 1.0));
    let minutes = || re!(r"^(\d+)\s*(?:m|分|分钟)$").exec(action).map(|found| (found.at(1).to_owned(), 60.0));
    let Some((digits, unit)) = seconds.or_else(minutes) else { return Steer::Usage };
    let window = digits.parse().unwrap_or(f64::INFINITY) * unit;
    if window <= 86_400.0 { Steer::Window(window as u64) } else { Steer::Refused }
}

/// /steer — mid-turn steering policy (instance-level, like /stream and /timeout).
/// A running turn accepts injected follow-ups only within its eligibility window
/// (default 30s); later messages queue as their own turn. `off` disables steering
/// entirely, `<seconds>` tunes the window, `unlimited` (=0) restores steer-any-time.
pub(crate) async fn handle_core_steer_command(state_dir: &str, config: &InstanceConfig, action: &str, locale: Locale) -> Res<String> {
    // Codex app-server and DeepSeek Harness can steer active turns. The setting
    // still persists on engines without injection support, so explain that their
    // messages continue to queue instead of implying this toggle changes them.
    let engine_note = match config.engine {
        Engine::Claude => {
            host_t!(locale, "（注意：当前是 Claude 引擎，不支持任务中途注入——进行中收到的消息本就一律排队；此设置仅在切换到 Codex 或 DeepSeek 引擎后生效。）")
        }
        Engine::Kimi => {
            host_t!(locale, "（注意：Kimi ACP 不支持任务中途注入——进行中收到的消息会排队成为独立 turn；此设置仅在切换到 Codex 或 DeepSeek 后生效。）")
        }
        _ => String::new(),
    };
    let current = config.steer_window_seconds.unwrap_or(DEFAULT_STEER_WINDOW_SECONDS);
    let (enabled, window) = match parse_steer(action) {
        Steer::Off => {
            change_config(state_dir, |config| {
                config.insert("steerEnabled".to_owned(), false.into());
            })
            .await?;
            (false, current)
        }
        Steer::On => {
            change_config(state_dir, |config| {
                config.shift_remove("steerEnabled");
            })
            .await?;
            (true, current)
        }
        Steer::Default => {
            change_config(state_dir, |config| {
                config.shift_remove("steerEnabled");
                config.shift_remove("steerWindowSeconds");
            })
            .await?;
            (true, DEFAULT_STEER_WINDOW_SECONDS)
        }
        Steer::Window(seconds) => {
            change_config(state_dir, move |config| {
                config.shift_remove("steerEnabled");
                config.insert("steerWindowSeconds".to_owned(), seconds.into());
            })
            .await?;
            (true, seconds)
        }
        Steer::Status => (config.steer_enabled != Some(false), current),
        Steer::Refused => return Ok(host_t!(locale, "窗口需在 1 秒～24 小时之间（或用 `unlimited` 不限时）。")),
        Steer::Usage => return Ok(host_t!(locale, "用法: /steer [on|off|<秒数>|unlimited|default|status]")),
    };
    let described = match (enabled, window) {
        (false, _) => host_t!(locale, "引导：已关闭——任务进行中发的消息一律排队作为独立任务执行（/steer on 重新开启）。"),
        (true, 0) => host_t!(locale, "引导：开启，不限时——任何时刻发消息都注入当前任务（/steer 30 可恢复窗口限制）。"),
        (true, seconds) => host_t!(
            locale,
            "引导：开启，资格窗口 {0} 秒——任务开跑 {0} 秒内的消息注入当前任务，之后的消息排队独立执行。（/steer <秒数> 调整，/steer unlimited 不限时，/steer off 关闭）",
            seconds
        ),
    };
    Ok(described + &engine_note)
}
