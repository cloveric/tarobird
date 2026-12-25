//! `src/tools`: the reminder tools that an engine calls in its answer.
//!
//! The original also registers `send.file`, `send.image` and `send.batch`
//! (`send-file-tool.ts`, `core/shared/artifact-delivery.ts`) and runs tags with
//! `processCoreToolTags` and `processCronAddTags`. Only the removed Telegram
//! connection reached those: delivery to the App handles every `send.*` itself
//! and hands over `cron.*` only.

pub mod cron_add_tool;
pub mod cron_management_tools;
pub mod tool_executor;
pub mod tool_registry;
pub mod tool_types;

pub use tool_types::{CoreToolContext, CoreToolResult};
