//! The Pi engine: `pi --mode rpc` behind the adapter interface of the Bot
//! worker. From `src/codex/pi-*.ts`; module names follow the file names.
pub mod pi_bridge_extension;
pub mod pi_bridge_host;
pub mod pi_native_commands;
pub mod pi_native_types;
pub mod pi_question_identity;
pub mod pi_rpc_adapter;
pub mod pi_rpc_client;
pub mod pi_rpc_protocol;
pub mod pi_search_mcp;
pub mod pi_session_store;
pub mod pi_title;
mod pi_tree_reply;
pub mod pi_turn_mapper;
