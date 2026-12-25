//! `src/core/card-renderer.ts`: the state of a run as its card shows it, and
//! the cards of runs, notifications, approvals and queued messages.
//!
//! Text and tool calls are kept as an ordered block stream (interleaved
//! exactly as the engine emitted them) so the card reads like the Claude Code
//! / Codex terminal.
//!
//! What only Feishu or Lark needed is gone, because the App has no limit on
//! elements, tables or bytes: `truncateBytes` and `constrainCoreCardTables`
//! change nothing there, `exceedsCardAnswerBudget` is always false and
//! `splitCoreAnswerIntoCardChunks(text)` is the text itself (nothing for an
//! empty text). So there are no continuation cards, no rolling tail and no
//! updates of single elements.
mod answer;
mod notices;
mod run_card;
mod state;
mod text;
mod tools;

pub use answer::{StreamProgress, resolve_core_final_answer_text, retained_stream_progress};
pub use notices::{
    ApprovalCardInput, BackgroundNotice, QueueLifecycle, QueueWaitCardInput, render_core_approval_card, render_core_notification_card,
    render_core_queue_cancelled_card, render_core_queue_lifecycle_card, render_core_queue_wait_card, render_core_reminder_card,
};
pub use run_card::{render_core_run_card, render_core_run_card_compact, render_core_run_card_minimal, stream_text_count};
pub use state::{
    CoreRunBlock, CoreRunState, CoreToolEntry, Footer, RunStatus, TextBlock, ToolStatus, apply_core_engine_event, initial_core_run_state,
    mark_stream_text_boundary,
};
pub use text::{CleanOptions, clean_card_text, clean_card_text_with, has_core_file_block_directive, normalize_core_markdown, normalize_rich_markdown};

/// Per-element cap for texts that are only a preview: error notices and
/// reminders. Answers are never cut on the App.
pub const CORE_CARD_ANSWER_MAX: usize = 5000;
