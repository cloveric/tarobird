//! The DeepSeek Harness engine: `src/codex/deepseek-*.ts` and
//! `src/runtime/deepseek-*.ts`, one module per file, with the long ones split
//! by topic.

pub mod deepseek_app_tools;
pub mod deepseek_assistant_stream;
pub mod deepseek_goal_usage;
pub mod deepseek_harness_adapter;
pub mod deepseek_harness_failure;
pub mod deepseek_harness_host;
pub mod deepseek_harness_profile;
pub mod deepseek_harness_protocol;
pub mod deepseek_model_discovery;
pub mod deepseek_office_fonts;
pub mod deepseek_parent_guard;
pub mod deepseek_settings_catalog;
pub mod deepseek_source_settings;
pub mod deepseek_title;
#[cfg(windows)]
pub mod junction;
pub mod shared_text;

mod clock;
mod disk;
#[cfg(test)]
mod testing;
mod yaml;
