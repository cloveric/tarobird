//! `src/state/approval-mode.ts`
use tb_js::{Value, names};
use tb_locale::{LocaleArg, host_t};

names! {
    ApprovalMode { Normal = "normal", FullAuto = "full-auto", Bypass = "bypass" }
}

pub const DEFAULT_APPROVAL_MODE: ApprovalMode = ApprovalMode::Bypass;
/// `value` is whatever the settings file holds.
pub fn normalize_approval_mode(value: Option<&Value>) -> Option<ApprovalMode> {
    ApprovalMode::from_name(value?.as_str()?)
}

pub fn resolve_approval_mode(value: Option<&Value>) -> ApprovalMode {
    normalize_approval_mode(value).unwrap_or(DEFAULT_APPROVAL_MODE)
}

/// `kimi_auto_acknowledged`: `kimiAutoNeverAskAcknowledged === true`.
pub fn resolve_approval_mode_for_engine(engine: &str, value: Option<&Value>, kimi_auto_acknowledged: bool) -> ApprovalMode {
    let mode = normalize_approval_mode(value);
    match engine {
        // Pi, omp, and OpenCode have no workspace sandbox. A legacy "full-auto" selection must not
        // silently turn into unattended unrestricted execution.
        "pi" | "omp" | "opencode" | "custom-acp" => match mode {
            Some(ApprovalMode::FullAuto) => ApprovalMode::Normal,
            Some(mode) => mode,
            None if engine == "custom-acp" => ApprovalMode::Normal,
            None => DEFAULT_APPROVAL_MODE,
        },
        "kimi" => match mode {
            Some(ApprovalMode::Bypass) if !kimi_auto_acknowledged => ApprovalMode::FullAuto,
            other => other.unwrap_or(ApprovalMode::FullAuto),
        },
        _ => mode.unwrap_or(DEFAULT_APPROVAL_MODE),
    }
}

pub fn render_approval_mode_status(engine: &str, value: Option<&Value>, locale: impl LocaleArg, kimi_auto_acknowledged: bool) -> String {
    let mode = resolve_approval_mode_for_engine(engine, value, kimi_auto_acknowledged);
    let normal = mode == ApprovalMode::Normal;
    let key = match (engine, mode) {
        ("pi", _) => {
            if normal {
                "Pi：主机工具审批；无 OS 沙箱"
            } else {
                "Pi 原生访问；无 OS 沙箱"
            }
        }
        ("omp", _) => {
            if normal {
                "omp：主机工具审批；无 OS 沙箱"
            } else {
                "omp 原生访问；无 OS 沙箱"
            }
        }
        ("opencode", _) => {
            if normal {
                "OpenCode：工具审批；无 OS 沙箱"
            } else {
                "OpenCode 自动允许；无 OS 沙箱"
            }
        }
        ("kimi", ApprovalMode::FullAuto) => "Kimi YOLO（普通工具自动批准；敏感命令仍可能询问；无 OS 沙箱）",
        ("kimi", ApprovalMode::Bypass) => "Kimi Auto（完全无人值守；高危及无法分析的命令也会直接执行；无 OS 沙箱）",
        (_, ApprovalMode::Bypass) => return "YOLO unsafe/bypass".to_owned(),
        (_, ApprovalMode::FullAuto) => return "YOLO/full-auto".to_owned(),
        _ => "普通审批",
    };
    host_t!(locale, key)
}

/// Commands outside the legacy whole-turn approval contract: `/compact` and `/swarm`.
pub fn render_antigravity_legacy_command_unavailable(locale: impl LocaleArg, command: &str) -> String {
    host_t!(locale, "Antigravity 旧版普通审批模式不支持 {0}。", command)
}
