//! What all engine adapters share: child processes, framing of their output,
//! finding executables, classifying their errors, reading account quotas.
//! One module per TypeScript file of `src/codex`, `src/runtime` and `src/core`,
//! plus the parts of Node they build on (`child`, `env`, `paths`, …).

pub mod abort_race;
pub mod account_quota;
pub mod acp_connection;
pub mod acp_extra_workspaces;
pub mod acp_history_replay;
pub mod acp_jsonl_stream;
pub mod acp_schema;
pub mod adapter_account_quota;
pub mod adapter_usage;
pub mod app_artifact_args;
pub mod background_processes;
pub mod bounded_jsonl_decoder;
pub mod child;
pub mod codex_account_quota;
pub mod command_invocation;
pub mod credential_files;
pub mod custom_acp_agents;
pub mod deepseek_account_quota;
pub mod deepseek_executable;
pub mod engine_children;
pub mod engine_cli_fingerprint;
pub mod engine_config_error;
pub mod engine_process;
pub mod engine_quota_scope;
pub mod engine_recovery;
pub mod engine_session_restart;
pub mod engine_timeouts;
pub mod env;
pub mod env_parser;
pub mod error_classification;
pub mod executable_scan;
pub mod file_times;
pub mod generated_files;
pub mod http;
pub mod image_mime;
pub mod kimi_account_quota;
pub mod literal_command_output;
pub mod model_capabilities;
pub mod native_app_pipe;
pub mod omp_executable;
pub mod opencode_config;
pub mod opencode_executable;
pub mod opencode_models;
pub mod paths;
pub mod pi_executable;
pub mod process_tree;
pub mod recorded_diff;
pub mod retry_tools;
pub mod runtime_timeout_message;
pub mod secret_redaction;
pub mod side_attachments;
pub mod side_instructions;
pub mod stdout_line_buffer;
pub mod subagent_activity;
pub mod task_input;
pub mod text_decoder;
pub mod thread_writer_lock;
pub mod toml_text;
pub mod turn_cancellation;
pub mod turn_env;
pub mod turn_instructions;
pub mod turn_retry;
pub mod usage_pricing;
pub mod user_defaults;

mod text;

pub use bounded_jsonl_decoder::BoundedJsonlDecoder;
pub use child::{ChildProcess, Exit, Listener, Pipe, Signal, SpawnFn, SpawnOptions, Stdio};
pub use engine_process::{resolve_engine_executable, spawn_engine, spawn_engine_fn};
pub use env::{Env, Platform};
pub use process_tree::{KillOptions, kill_process_tree, settle_process_tree_kills};
pub use stdout_line_buffer::StdoutLineBuffer;
pub use text_decoder::{TextTail, Utf8Decoder};
