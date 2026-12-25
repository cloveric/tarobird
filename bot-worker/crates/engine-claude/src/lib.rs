//! The Claude Code engine: `src/codex/claude-*.ts`.
pub mod app_mcp;
mod clock;
pub mod errors;
pub mod history;
pub mod instructions_file;
pub mod isolated_answer;
mod kill;
pub mod native_control;
pub mod native_goal;
pub mod scoped_events;
pub mod side_question;
pub mod stream_adapter;
mod task_list;
pub mod text;
pub mod turn_recovery;
mod visible_text;

// OpenCode counts its sessions with the same store.
pub use tb_state::session_usage;

#[cfg(test)]
mod tests;
