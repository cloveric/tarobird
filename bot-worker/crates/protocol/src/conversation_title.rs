//! `src/client-protocol/conversation-title.ts`
use tb_js::names;

/// A Bot worker that knows whether its engine can write a title says so at
/// hello with exactly one of these. A worker that sends neither predates the
/// report: its Bot's ability stays unknown rather than "no".
pub const TITLE_SUMMARY_CAPABILITY: &str = "conversations.title-summary.v1";
pub const TITLE_SUMMARY_UNSUPPORTED_CAPABILITY: &str = "conversations.title-summary.none.v1";

names! {
    /// Why a title request ended without a title. Fixed codes only: never model
    /// text, a path or an engine message.
    TitleUnavailableReason {
        /// This Bot's engine has no tool-free way to write one.
        EngineUnsupported = "engine_unsupported",
        /// A USD budget is set and the title turn could go unmetered.
        Budget = "budget",
        /// The host limits concurrent engine turns; optional turns do not queue.
        TurnLimit = "turn_limit",
        /// The Bot has no settled native session for this chat yet.
        NoSession = "no_session",
        /// No finished question and answer to summarize.
        NoContent = "no_content",
        /// The Bot's worker is not connected.
        BotOffline = "bot_offline",
        /// The model answered without a usable title.
        NoTitle = "no_title",
        /// The engine did not finish the request.
        Failed = "failed",
    }
}
