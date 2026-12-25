//! The Kimi engine: `kimi acp` behind the adapter interface of the Bot worker.
//! From `src/codex/kimi-*.ts`; module names follow the file names.
mod loopback_http;

pub mod kimi_acp_adapter;
pub mod kimi_history;
pub mod kimi_hook_relay;
pub mod kimi_plan_wire;
pub mod kimi_title;
pub mod kimi_workspace;
