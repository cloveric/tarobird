//! `src/core/shared`: commands that do not know the channel they answer on.
use tb_delivery::shared::turn_bookkeeping::TurnContext;
pub use tb_delivery::shared::turn_bookkeeping::{CommandMessage, SendMessage as Reply};

pub mod antigravity_commands;
pub mod cron_commands;
pub mod engine_commands;
pub mod session_commands;

fn turn_context(instance_name: &str, reply: &Reply) -> TurnContext {
    TurnContext { send_message: reply.clone(), instance_name: Some(instance_name.to_owned()), update_id: None, on_handle_outcome: None }
}
