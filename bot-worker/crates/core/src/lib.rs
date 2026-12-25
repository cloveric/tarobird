//! What a Bot does with a message, a command, a card action or a scheduled
//! job: `src/core/message-handler.ts`, `commands.ts`, `card-actions.ts`,
//! `cron.ts` and the files only they use.
//!
//! The modules build on each other in this order: `run_card`, `card_actions`,
//! `commands`, `turn`, `message_handler`; `cron` uses the first two.

pub mod account_card;
pub mod card_actions;
pub mod commands;
pub mod cron;
pub mod message_handler;
pub mod restart_command;
pub mod run_card;
pub mod settings;
pub mod shared;
pub mod shared_turn;
pub mod turn;
