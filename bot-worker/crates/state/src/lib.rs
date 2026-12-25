//! State files, locks and stores of one Bot instance. Every file here is also
//! read and written by the TypeScript background, the Hub and the CLI, often
//! at the same time, so names, modes, text and order of writes are fixed.

pub mod dates;
mod files;
mod pdf_text;

pub mod access_state_schema;
pub mod access_store;
pub mod audit_events;
pub mod audit_log;
pub mod audit_log_schema;
pub mod conversation_history;
pub mod conversation_key;
pub mod cron_errors;
pub mod cron_store;
pub mod cron_store_schema;
pub mod cron_timezone;
pub mod delivery_body_store;
pub mod delivery_obligation_store;
pub mod file_mutex;
pub mod file_workflow;
pub mod file_workflow_schema;
pub mod file_workflow_store;
pub mod instance_lock;
pub mod instance_lock_schema;
pub mod json_store;
pub mod log_redaction;
pub mod log_rotation;
pub mod logical_session;
pub mod os;
pub mod pinned_folder;
pub mod process_epoch;
pub mod restart_loop_guard;
pub mod schema_version;
pub mod service_lifecycle_log;
pub mod session_folder_grants;
pub mod session_history_error;
pub mod session_state_schema;
pub mod session_store;
pub mod session_usage;
pub mod state_permissions;
pub mod timeline_log;
pub mod timeline_log_schema;
pub mod turn_lock;
pub mod usage_state_schema;
pub mod usage_store;
pub mod zip_archive;

// The engines need these too, and their crates come before this one.
pub use tb_engine_kit::{credential_files, engine_config_error, secret_redaction};

#[cfg(test)]
mod testing;
#[cfg(test)]
mod text_vector_tests;
#[cfg(test)]
mod vector_tests;
