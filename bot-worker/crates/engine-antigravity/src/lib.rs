//! The Antigravity engine: `agy acp` and the older print mode behind the
//! adapter interface of the Bot worker. From `src/codex/antigravity-*.ts`;
//! module names follow the file names.
pub mod antigravity_account_quota;
pub mod antigravity_acp_adapter;
pub mod antigravity_adapter;
pub mod antigravity_local_server;
pub mod antigravity_scoped_events;
pub mod antigravity_side;
pub mod antigravity_swarm;
pub mod antigravity_task_plan;
pub mod antigravity_tasks;
pub mod antigravity_title;
pub mod antigravity_windows_listeners;

mod fields;
mod start_failure;
mod values;
