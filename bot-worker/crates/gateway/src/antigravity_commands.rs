//! `src/gateway/antigravity-commands.ts`
use crate::commands::{AppCommand, bilingual_command};

/// Commands of the Antigravity CLI and desktop app that the App never offers,
/// even if the engine advertises them.
pub const ANTIGRAVITY_EXCLUDED_COMMANDS: [&str; 1] = ["remote-control"];

/// Built-in commands offered before the first session of the engine has
/// advertised its own, ahead of the skills of the workspace. Commands the Host
/// handles itself (`/goal`, `/compact`, `/btw`, …) stay in the core list.
pub static ANTIGRAVITY_APP_COMMANDS: [AppCommand; 10] = [
    bilingual_command(
        "swarm",
        "Run a multi-agent swarm coordinated on a shared message board (Preview & Quota Heavy)",
        "启动多代理协同编排（共享消息板与分工核验，Preview & Quota Heavy · 预览 · 高配额消耗）",
    ),
    bilingual_command(
        "grill-me",
        "Interview me to align on a plan, one question at a time with suggested answers",
        "动手前逐题访谈对齐需求并附建议答案，再进入规划",
    ),
    bilingual_command("plan", "Plan carefully and produce a written plan for sign-off before changing files", "先产出书面方案供确认，批准后再修改文件"),
    bilingual_command(
        "teamwork",
        "Project-lead mode: break long tasks into milestones with reviewer sign-off",
        "项目负责人模式：拆解阶段里程碑并由审校代理逐段把关",
    ),
    bilingual_command(
        "run-workflow",
        "Run a repeatable Python workflow script to fan out or pipeline multiple agents",
        "用可复用 Python 工作流脚本并行或分阶段编排多代理",
    ),
    bilingual_command("browser", "Invoke a browser agent to open pages, interact with UI, and verify results", "调用浏览器代理打开网页、操作交互与截图验证"),
    bilingual_command(
        "learn",
        "Turn session corrections into reusable rules or skills after your approval",
        "从本轮纠偏中提炼可复用规则或 Skill（确认后保存）",
    ),
    bilingual_command(
        "automation",
        "Map scheduled automation requests to TaroBird /cron schedules or Antigravity /schedule",
        "将定时自动化需求映射到 TaroBird 原生 /cron 定时任务或 /schedule",
    ),
    bilingual_command("schedule", "Run an instruction on an in-session recurring schedule or one-time timer", "在当前会话内设置单次或周期定时提醒与执行"),
    bilingual_command("boost", "Invoke the Boost multi-agent orchestrator for complex tasks", "调用 Boost 多代理编排器处理复杂任务"),
];
