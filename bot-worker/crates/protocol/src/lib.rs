//! What the Bot worker shares with the Hub and the App, ported from
//! `src/client-protocol` and the few modules of `src/state` and `src/core` it
//! needs. One module per TypeScript file. Schemas are functions that return a
//! `tb_js::z::Schema` and work on `Value`; an item the worker never uses is
//! left out.

pub mod agent_bus;
pub mod answer_followup;
pub mod antigravity_presets;
pub mod approval_mode;
pub mod attachment_mime;
pub mod background_task;
pub mod background_task_group;
pub mod base64;
pub mod bot_message_delivery;
pub mod bot_messages;
pub mod bot_restart;
pub mod bots;
pub mod capabilities;
pub mod chrome;
pub mod config_file_schema;
pub mod context_usage;
pub mod conversation_history;
pub mod conversation_title;
pub mod custom_agents;
pub mod dashboard;
pub mod deepseek_catalog_timing;
pub mod deepseek_config_source;
pub mod diagnostics;
pub mod dispatch;
pub mod effort;
pub mod engine_quota;
pub mod engine_settings;
pub mod engine_tasks;
pub mod forwarding;
pub mod fragments;
pub mod fragments_node;
pub mod group_discussion;
pub mod group_discussion_peer;
pub mod group_handoff;
pub mod group_members;
pub mod group_recipients;
pub mod group_schedules;
pub mod group_turn_guidance;
pub mod group_workspaces;
pub mod index;
pub mod infinite_canvas;
pub mod instance;
pub mod isolated_answer;
pub mod links;
pub mod model;
pub mod native_input;
pub mod permission_options;
pub mod permissions;
pub mod persona;
pub mod pi_commands;
pub mod pi_session;
pub mod plugin_agent;
pub mod prompt_queue;
pub mod queue_notice;
pub mod report;
pub mod routes;
pub mod run;
pub mod run_changes;
pub mod run_plan;
pub mod run_steer_marks;
pub mod run_thinking;
pub mod run_tools;
pub mod saved_workspaces;
pub mod schedules;
pub mod side;
pub mod slash_command_registry;
pub mod speed;
pub mod steering;
pub mod steering_outcome;
pub mod swarm_member_status;
pub mod teamwork;
pub mod teamwork_progress;
pub mod teamwork_question;
pub mod teamwork_stop;
pub mod teamwork_turn;
pub mod voice_presentation;
pub mod voice_settings;
pub mod widget;
pub mod widget_settings;
pub mod workbench;
pub mod workbench_design;
pub mod workspace_diff;

use serde::{Serialize, Serializer};
use tb_js::z::Schema;
use tb_js::{Value, number};

pub use custom_agents::*;
pub use index::*;
pub use workbench::*;

/// `schema.shape[key]`. Only for keys written next to the call.
fn field(schema: &Schema, key: &str) -> Schema {
    schema.field(key).unwrap_or_else(|| panic!("no field {key}"))
}

/// The text a string schema passes to its refinement.
fn as_text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

/// The strings of an optional list.
fn texts(list: Option<&Value>) -> impl Iterator<Item = &str> {
    list.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)
}

/// Writes a whole number without a fraction, as `JSON.stringify` does.
fn js_number<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    number::to_value(*value).serialize(serializer)
}

fn js_option<S: Serializer>(value: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => js_number(value, serializer),
        None => serializer.serialize_none(),
    }
}
