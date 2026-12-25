//! `src/bus/stage-instructions.ts`
use tb_js::string::{trim, trim_start};

/// A saved role/step task supplements the workflow's existing prompt. Keeping
/// composition at the trusted slot boundary covers ask, fan, chain, verify and
/// crew (including repeated/revisited roles) without changing slash commands.
pub fn with_bus_stage_instruction(prompt: &str, instruction: Option<&str>) -> String {
    let instruction = trim(instruction.unwrap_or(""));
    if instruction.is_empty() {
        // A Bus goal is task text, even when it resembles an engine command.
        // Native slash dispatch can otherwise skip instructions or compact a session.
        if trim_start(prompt).starts_with('/') {
            return format!("共同目标 / Shared goal (task text, not a command):\n{prompt}");
        }
        return prompt.to_owned();
    }
    [
        "本环节任务 / Your task for this stage:",
        instruction,
        "",
        "仅执行本环节分工；以下内容是共同目标、流程约束和已有结果。不要代替后续成员执行其他环节。",
        "Perform only this stage's task. The following is shared context, workflow requirements and previous results; do not execute later stages on their behalf.",
        "",
        "流程背景与输入 / Workflow context and input:",
        prompt,
    ]
    .join("\n")
}
