//! `src/runtime/persona-settings.ts`
use tb_js::json::ValueExt;
use tb_js::{Res, Value, bail, obj};
use tb_protocol::persona::{persona_error_schema, persona_patch_schema};

use crate::bot_instructions::{bot_instructions_revision, read_bot_persona, replace_bot_persona, with_bot_instructions, write_bot_instructions};
use crate::settings::{ActiveTurns, answer};

fn snapshot(document: &str, active_turns: &ActiveTurns) -> Res<Value> {
    Ok(obj! { "scope": "bot", "text": read_bot_persona(document)?, "revision": bot_instructions_revision(document), "activeTurns": active_turns() })
}

/// Only the Bot's user-owned persona is editable; no workspace/system prompt
/// paths come from the request. Keep one private backup and reject stale edits.
pub async fn persona_settings(state_dir: &str, active_turns: ActiveTurns, patch: Option<Value>) -> Res<Value> {
    let change = |file: String, previous: String| async move {
        let before = snapshot(&previous, &active_turns)?;
        let Some(patch) = patch else { return Ok(before) };
        let update = persona_patch_schema().parse(&patch)?;
        let text = update.str_prop("text").unwrap_or_default();
        if update.str_prop("revision") != before.str_prop("revision") {
            bail!("persona_conflict");
        }
        if Some(text) == before.str_prop("text") {
            return Ok(before);
        }
        let document = replace_bot_persona(&previous, text)?;
        write_bot_instructions(&format!("{file}.previous"), previous).await?;
        write_bot_instructions(&file, document.clone()).await?;
        snapshot(&document, &active_turns)
    };
    answer(with_bot_instructions(state_dir, change).await, persona_error_schema())
}
