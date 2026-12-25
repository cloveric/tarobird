//! `src/runtime`: the engine of one Bot with its sessions, turn locks,
//! recovery and access rules.

pub mod antigravity_runtime_migration;
pub mod bot_dashboard;
pub mod bounded_read;
pub mod bridge;
pub mod bridge_turn;
pub mod conversation_resume;
pub mod cron_scheduler;
pub mod diagnostics;
pub mod engine_recovery;
pub mod recovery;
pub mod session_manager;
pub mod timeline_events;

#[cfg(test)]
mod testing;

pub use bridge::{AccessSource, BridgeOptions, EngineBridge};
pub use session_manager::{SessionManager, Sessions};
