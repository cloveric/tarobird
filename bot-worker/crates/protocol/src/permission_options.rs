//! `src/state/permission-options.ts`
use serde::Serialize;
use tb_js::{Map, Res, Value, bail, names};

use crate::approval_mode::{ApprovalMode, resolve_approval_mode_for_engine};

/// Pure data shared by the host and clients. IDs describe saved behavior, not a
/// universal CLI flag: notably Claude Auto and Kimi Auto have opposite meanings.
pub const PERMISSION_CHOICES: [&str; 5] = ["bypass", "full-auto", "normal", "claude-auto", "claude-accept-edits"];

names! {
    PermissionChoice {
        Bypass = "bypass", FullAuto = "full-auto", Normal = "normal", ClaudeAuto = "claude-auto",
        ClaudeAcceptEdits = "claude-accept-edits",
    }
}

use PermissionChoice as Choice;

/// `label` and `description` are Chinese source texts that clients translate.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct PermissionOption {
    pub id: PermissionChoice,
    pub label: &'static str,
    pub description: &'static str,
}

fn option(id: PermissionChoice, label: &'static str, description: &'static str) -> PermissionOption {
    PermissionOption { id, label, description }
}

pub fn default_permission(engine: &str) -> PermissionChoice {
    match engine {
        "kimi" => Choice::FullAuto,
        "custom-acp" => Choice::Normal,
        _ => Choice::Bypass,
    }
}

/// The saved runtime that changes what a choice means: Codex process/app-server, Antigravity print/acp.
pub fn permission_runtime<'a>(engine: &str, config: &'a Map<String, Value>) -> Option<&'a str> {
    let text = |key: &str| config.get(key).and_then(Value::as_str);
    if engine != "antigravity" {
        text("codexRuntime")
    } else if config.get("antigravityAcpLegacyTurnApproval") == Some(&Value::Bool(true)) {
        Some("print")
    } else {
        text("antigravityRuntime")
    }
}

pub fn permission_options(engine: &str, runtime: Option<&str>) -> Vec<PermissionOption> {
    match engine {
        "pi" => vec![
            option(Choice::Bypass, "原生访问 · Pi", "按 Pi 原生方式运行工具；没有系统沙箱。扩展请求确认时仍会询问。"),
            option(Choice::Normal, "工具审批 · Pi", "由 TaroBird 在写入、执行命令和扩展工具前询问；Pi 本身没有系统沙箱。"),
        ],
        "omp" => vec![
            option(Choice::Bypass, "原生访问 · omp", "按 oh-my-pi 原生方式运行工具；没有系统沙箱。扩展或工具请求确认时仍会询问。"),
            option(Choice::Normal, "工具审批 · omp", "由 TaroBird 在写入、执行命令和扩展工具前询问；oh-my-pi 本身没有系统沙箱。"),
        ],
        "opencode" => vec![
            option(Choice::Bypass, "自动允许 · OpenCode", "自动同意 OpenCode 工具权限请求；没有系统沙箱。"),
            option(Choice::Normal, "工具审批 · OpenCode", "写入、执行命令等操作通过 OpenCode 在对话中逐项确认；没有系统沙箱。"),
        ],
        "custom-acp" => vec![
            option(Choice::Normal, "工具审批 · ACP", "当自定义 ACP Agent 发起权限请求时，在对话中由你逐项确认；无 TaroBird 沙箱。"),
            option(Choice::Bypass, "自动允许 · ACP", "自动同意自定义 ACP Agent 发出的工具权限请求；无 TaroBird 沙箱。"),
        ],
        "claude" => vec![
            option(Choice::Bypass, "完全访问 · Bypass", "跳过工具权限确认；不提供系统沙箱。"),
            option(Choice::ClaudeAuto, "自动审批 · Claude Auto", "由 Claude CLI 自动评估操作；仍需人工确认的请求显示在对话中。不等于沙箱。"),
            option(Choice::ClaudeAcceptEdits, "自动批准编辑 · Accept edits", "自动批准文件编辑；其他需要权限的操作在对话中请求批准。不等于沙箱。"),
            option(Choice::Normal, "普通审批 · Manual", "由 Claude CLI 的权限规则决定哪些操作需批准，并在对话中确认。不等于沙箱。"),
        ],
        "kimi" => vec![
            option(Choice::FullAuto, "YOLO · 按需询问", "普通工具自动批准；敏感操作仍可能询问。没有系统沙箱。"),
            option(Choice::Bypass, "完全访问 · Kimi Auto", "Never Ask：高危和无法分析的命令也会自动执行，没有系统沙箱。"),
            option(Choice::Normal, "普通审批 · Default", "使用 Kimi 的普通审批模式；需要批准的操作显示在对话中。没有系统沙箱。"),
        ],
        "antigravity" => vec![
            option(Choice::Bypass, "完全访问 · Bypass", "跳过工具权限确认，不启用终端沙箱。"),
            option(Choice::FullAuto, "沙箱自动执行", "自动批准工具操作，并启用 Antigravity 的终端沙箱。沙箱会保护部分敏感目录，但不阻止在工作区以外写入文件。"),
            if runtime == Some("acp") {
                option(Choice::Normal, "普通审批 · 逐项确认", "执行命令、修改文件等需要批准的操作会逐项在对话中请求批准，只能允许或拒绝本次；不启用终端沙箱。")
            } else {
                option(
                    Choice::Normal,
                    "每轮批准 · 终端沙箱",
                    "每轮开始前在对话中批准整轮任务；批准后在终端沙箱内自动执行，并非逐条命令审批，也不阻止在工作区以外写入文件。",
                )
            },
        ],
        _ => vec![
            option(Choice::Bypass, "完全访问 · Bypass", "跳过工具权限确认，并允许工作区以外的访问。"),
            option(Choice::FullAuto, "工作区自动执行", "在工作区沙箱内自动执行，不请求工具批准；超出沙箱的操作可能失败。"),
            if runtime == Some("process") {
                option(Choice::Normal, "每轮批准 · 工作区沙箱", "旧版进程运行时先批准整轮任务，再在工作区沙箱内执行，并非逐条命令审批。")
            } else {
                option(Choice::Normal, "普通审批 · 工作区沙箱", "启用工作区沙箱，需要额外权限时在对话中请求批准。")
            },
        ],
    }
}

pub fn current_permission(engine: &str, config: &Map<String, Value>) -> PermissionChoice {
    let acknowledged = config.get("kimiAutoNeverAskAcknowledged") == Some(&Value::Bool(true));
    let mode = resolve_approval_mode_for_engine(engine, config.get("approvalMode"), acknowledged);
    if engine == "claude" {
        if mode != ApprovalMode::Normal {
            return Choice::Bypass; // Legacy full-auto also meant bypassPermissions.
        }
        match config.get("claudePermissionMode").and_then(Value::as_str) {
            Some("auto") => return Choice::ClaudeAuto,
            Some("acceptEdits") => return Choice::ClaudeAcceptEdits,
            _ => {}
        }
    }
    match mode {
        ApprovalMode::Normal => Choice::Normal,
        ApprovalMode::FullAuto => Choice::FullAuto,
        ApprovalMode::Bypass => Choice::Bypass,
    }
}

/// Writes a choice into the settings, or fails with `permissions_incompatible`.
pub fn apply_permission(config: &mut Map<String, Value>, engine: &str, choice: PermissionChoice) -> Res {
    if !permission_options(engine, None).iter().any(|option| option.id == choice) {
        bail!("permissions_incompatible");
    }
    let claude_mode = match choice {
        Choice::ClaudeAuto => "auto",
        Choice::ClaudeAcceptEdits => "acceptEdits",
        _ => "manual",
    };
    let mode = if claude_mode == "manual" { choice.as_str() } else { "normal" };
    config.insert("approvalMode".into(), mode.into());
    config.shift_remove("claudePermissionMode");
    config.shift_remove("kimiAutoNeverAskAcknowledged");
    if engine == "claude" {
        config.insert("claudePermissionMode".into(), claude_mode.into());
    }
    if engine == "kimi" && choice == Choice::Bypass {
        config.insert("kimiAutoNeverAskAcknowledged".into(), true.into());
    }
    Ok(())
}
