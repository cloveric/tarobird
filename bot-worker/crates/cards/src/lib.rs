//! Run cards, notices, settings cards and tool tags of the Bot worker, ported
//! one module per file from `src/core` and `src/tools`.
//!
//! The program serves only the App, so what the original does for Feishu, Lark
//! or Telegram is gone wherever the channel profile decides it.

mod elements;
mod write_queue;

pub mod account_card;
pub mod approval_scopes;
pub mod async_user_input;
pub mod background_task_notice;
pub mod board_card;
pub mod card_renderer;
pub mod command_cards;
pub mod config_card;
pub mod delivery_preflight;
pub mod env_parser;
pub mod group_mode_store;
pub mod id_map;
pub mod known_chats;
pub mod managed_card;
pub mod question_feedback;
pub mod restart_command;
pub mod run_record;
pub mod scoped_run_presentation;
pub mod shared;
pub mod speed_settings;
pub mod steer_split;
pub mod teamwork_question;
pub mod timeline;
pub mod tools;
pub mod turn_termination;

pub use tb_locale::core_locale as locale;
pub use tb_protocol::slash_command_registry;
