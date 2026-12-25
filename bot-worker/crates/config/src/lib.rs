//! What a Bot is set to: its `config.json`, the programs and model lists of
//! the engines, and the settings the App reads and writes. The Hub, the
//! command line and the TypeScript background use the same files at the same
//! time, so locks, checks and the text written are the original's.
//!
//! One module per TypeScript file. `state/config-file-schema.ts`,
//! `state/approval-mode.ts` and `state/permission-options.ts` are in
//! `tb-protocol` and only passed on here.

mod config_text;
mod effort_rules;
mod files;
mod program;
mod read_cache;
mod settings;

pub mod antigravity_acp_support;
pub mod antigravity_models;
pub mod antigravity_turn_model;
pub mod bot_instructions;
pub mod chrome_settings;
pub mod cli_model_discovery;
pub mod config;
pub mod custom_catalog_max;
pub mod deepseek_config_source;
pub mod deepseek_models;
pub mod effort_settings;
pub mod engine_settings_display;
pub mod file_paths;
pub mod instance;
pub mod instance_config;
pub mod kimi_models;
pub mod model_catalog;
pub mod model_choice;
pub mod model_discovery_cache;
pub mod model_settings;
pub mod model_sources;
pub mod omp_model_discovery;
pub mod opencode_model_discovery;
pub mod permissions_settings;
pub mod persona_settings;
pub mod pi_model_discovery;
pub mod pi_models;
pub mod settings_write;
pub mod speed_settings;
mod speed_snapshot;
pub mod workspace_settings;

#[cfg(test)]
mod discovery_tests;
#[cfg(test)]
mod instance_config_tests;
#[cfg(test)]
mod model_vectors_tests;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod settings_vectors_tests;
#[cfg(test)]
mod testing;
#[cfg(test)]
mod vectors_tests;

pub use settings::{ActiveTurns, DeepSeekRead};
pub use tb_protocol::{approval_mode, config_file_schema, permission_options};
