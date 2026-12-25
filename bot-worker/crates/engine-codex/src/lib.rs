//! The Codex engine of the Bot worker: `codex app-server` over JSON-RPC (one
//! shared process per Bot) and the `codex exec` adapter a Bot can be set to.
//!
//! Port of `src/codex/{app-server,process}-adapter.ts` and what only these use, plus `src/runtime/codex-picker-catalog.ts`.
//! `src/runtime/turn-config-context.ts` is left out: its values also travel with the input of the turn.

pub mod agent_states;
pub mod app_server;
pub mod codex_mcp_elicitation;
pub mod codex_permissions;
pub mod codex_picker_catalog;
pub mod codex_quota_process;
pub mod codex_user_input;
pub mod interaction;
pub mod name_watch;
pub mod process_adapter;

use tb_config::instance_config::{ReadOptions, read_validated_config_file};
use tb_engine_kit::Env;
use tb_js::{Res, Value};

/// `readValidatedConfigFile` with `forExecution`: damage stops the turn.
async fn read_config_for_execution(config_path: &str, codex_env: Option<&Env>) -> Res<Value> {
    read_validated_config_file(config_path, ReadOptions { codex_env, ..ReadOptions::execution() }).await.map(Value::Object)
}

#[cfg(test)]
mod replay;
#[cfg(test)]
mod test_peer;
#[cfg(test)]
mod values_tests;
