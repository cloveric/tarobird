//! The engines that speak ACP without an adapter of their own maker: OpenCode
//! (`opencode acp`) and any agent the owner added (`src/codex/
//! opencode-acp-adapter.ts`, `custom-acp-adapter.ts`).
pub mod custom_acp_adapter;
pub mod opencode_acp_adapter;
pub mod opencode_title;

mod js_values;
#[cfg(test)]
mod testing;
