//! `src/client-protocol/pi-commands.ts`
use std::collections::HashSet;

use tb_js::json::ValueExt;
use tb_js::string::head16;
use tb_js::{Value, obj, re, schema, z};

schema! {
    fn pi_command_name_schema() = z::string().min(1).max(128).regex(r"^[^\s/\\\x00-\x1f\x7f]+$", "");
    pub fn pi_session_command_schema() = z::object([
        ("name", pi_command_name_schema()),
        ("description", z::string().max(1000).optional()),
        ("source", z::choice(["extension", "prompt", "skill"])),
    ])
    .strict();
}

pub const PI_LIVE_COMMANDS: [&str; 6] = ["model", "thinking", "name", "session", "copy", "settings"];

/// Only reviewed metadata crosses the client boundary, never source paths.
pub fn pi_session_commands(raw: &[Value]) -> Vec<Value> {
    let (mut commands, mut names) = (Vec::new(), HashSet::new());
    for item in raw.iter().filter(|item| item.is_object() || item.is_array()) {
        let description = item.str_prop("description").map(|text| head16(&re!(r"[\x00-\x1f\x7f]").replace_all(text, " "), 1000).to_owned());
        let candidate = obj! { "name" ?: item.prop("name"), "source" ?: item.prop("source"), "description" ?: description };
        if let Some(command) = pi_session_command_schema().ok(&candidate)
            && names.insert(command.str_prop("name").unwrap_or("").to_owned())
        {
            commands.push(command);
        }
        if commands.len() >= 2000 {
            break;
        }
    }
    commands
}
