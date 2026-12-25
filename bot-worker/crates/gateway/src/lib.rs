//! The Bot worker of `gateway run`: its connection to the Hub, the App tools
//! and everything that turns Hub frames into engine turns.

pub mod activity;
pub mod agent_bus;
pub mod agent_instructions;
pub mod antigravity_commands;
pub mod bot_capabilities;
pub mod bridge_layer;
pub mod commands;
pub mod config;
pub mod context_usage;
pub mod conversation_history;
pub mod conversation_title;
pub mod engine_quota;
pub mod engine_tasks;
pub mod environment;
pub mod group_mode;
pub mod group_schedules;
pub mod group_workspaces;
pub mod isolated_answer;
pub mod media;
pub mod operations;
pub mod pi_commands;
pub mod pi_session;
pub mod schedules;
pub mod service;
pub mod session_binding;
pub mod side;
pub mod side_attachments;
pub mod side_audio;
pub mod side_delivery;
pub mod side_sessions;
pub mod steering;
pub mod teamwork_stop;

pub mod app_batch;
pub mod app_channel;
pub mod app_delivery;
pub mod app_tool_definitions;
pub mod app_tool_registration;
pub mod app_tools;
pub mod app_widget;
pub mod card_translator;
pub mod channel;
pub mod control;
pub mod control_channel;
pub mod design_guidance;
pub mod group_discussion;
pub mod idle_watch;
pub mod platform_profile;
pub mod receipts;
pub mod route_alert;
pub mod run_writer;
pub mod socket;
pub mod supervision;
pub mod transport;
pub mod widget;
pub mod widget_guidance;
pub mod widget_policy;

/// Stack of the thread everything runs on. Cards may nest 64 levels deep and
/// their checks recurse several calls per level, which the 1 MiB that Windows
/// gives a main thread does not hold. Only touched pages take memory.
pub const STACK_BYTES: usize = 32 * 1024 * 1024;
