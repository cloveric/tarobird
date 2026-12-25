//! `src/core/question-feedback.ts`: what a question card says after its answer.
use tb_engine_api::{AnswerPhase, AnswerProgress};
use tb_locale::{LocaleArg, host_t};
use tb_protocol::run_tools::{ToolAction, run_tool_action};

/// `AnswerFollowup["phase"]`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AsyncAnswerPhase {
    Queued,
    Sent,
    Processing,
    Finished,
    Interrupted,
    Failed,
    Skipped,
    Blocked,
}

impl AsyncAnswerPhase {
    pub const ALL: [Self; 8] = [Self::Queued, Self::Sent, Self::Processing, Self::Finished, Self::Interrupted, Self::Failed, Self::Skipped, Self::Blocked];

    /// The phase as an answer follow-up names it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Sent => "sent",
            Self::Processing => "processing",
            Self::Finished => "finished",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Blocked => "blocked",
        }
    }
}

/// Host-observed answer lifecycle, independent of the engine or task outcome.
pub fn async_answer_feedback(phase: AsyncAnswerPhase, locale: impl LocaleArg) -> String {
    match phase {
        AsyncAnswerPhase::Queued => host_t!(locale, "答案已排队，等待处理，无需重复提交。"),
        AsyncAnswerPhase::Sent => host_t!(locale, "答案已送达当前任务，后续进展会显示在对话中。"),
        AsyncAnswerPhase::Processing => host_t!(locale, "正在处理你的补充答案，后续进展会显示在对话中。"),
        AsyncAnswerPhase::Finished => host_t!(locale, "已生成后续回复，请查看对话中的结果。"),
        AsyncAnswerPhase::Interrupted => host_t!(locale, "后续处理已停止，你的补充答案保留在此。"),
        AsyncAnswerPhase::Failed => host_t!(locale, "后续处理失败，你的答案保留在此，请查看对话后再决定是否重试。"),
        AsyncAnswerPhase::Skipped => host_t!(locale, "排队中的答案未送达，任务或会话已变化，你的答案保留在此。"),
        AsyncAnswerPhase::Blocked => host_t!(locale, "后续处理未能开始，你的答案保留在此，请查看对话中的原因。"),
    }
}

/// A receipt is evidence of submission, not proof that the whole task succeeded.
pub fn question_feedback(progress: Option<&AnswerProgress>, locale: impl LocaleArg) -> String {
    let Some(progress) = progress else {
        return host_t!(locale, "答案已收到，无需重复提交。后续进展会显示在对话中。");
    };
    match progress.phase {
        AnswerPhase::Sent => host_t!(locale, "答案已发送给 Claude，等待后续回复，无需重复提交。"),
        AnswerPhase::Thinking => host_t!(locale, "后续进展：Claude 正在处理你的答案。"),
        AnswerPhase::Working => match run_tool_action(progress.tool_name.as_deref().unwrap_or_default(), None) {
            ToolAction::Read => host_t!(locale, "后续进展：Claude 正在读取文件。"),
            ToolAction::Edit => host_t!(locale, "后续进展：Claude 正在修改文件。"),
            ToolAction::Search => host_t!(locale, "后续进展：Claude 正在检索信息。"),
            ToolAction::Execute => host_t!(locale, "后续进展：Claude 正在执行命令。"),
            ToolAction::Plan => host_t!(locale, "后续进展：Claude 正在更新计划。"),
            ToolAction::Delegate => host_t!(locale, "后续进展：Claude 正在调用子代理。"),
            ToolAction::Other => host_t!(locale, "后续进展：Claude 正在执行工具。"),
        },
        AnswerPhase::Replying => host_t!(locale, "后续进展：Claude 正在整理回复。"),
        AnswerPhase::Finished => host_t!(locale, "Claude 已生成后续回复，请查看对话中的结果。"),
        AnswerPhase::Interrupted => host_t!(locale, "后续处理已中断。你的答案保留在此，请核实任务状态后再决定是否重试。"),
        AnswerPhase::Unknown => host_t!(locale, "后续处理状态未确认。你的答案保留在此，请查看对话后再决定是否重试。"),
        AnswerPhase::WaitingInput => host_t!(locale, "Claude 需要进一步确认，请查看新的问题或审批。"),
    }
}
