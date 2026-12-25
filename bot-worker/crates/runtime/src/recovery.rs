//! `src/core/recovery.ts`: closes the turns a stopped background left open.
use std::collections::HashSet;

use indexmap::IndexMap;
use tb_js::json::{Map, Value};
use tb_js::string::trim;
use tb_js::time::{self, now_ms};
use tb_js::{Res, blocking, fs, json};
use tb_state::log_rotation::DEFAULT_ROTATE_OPTIONS;
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType, parse_timeline_events, resolve_timeline_log_path};

use crate::timeline_events::append_timeline_event_best_effort;

pub const ROTATED_LOG_TAIL_DEFAULT_MAX_BYTES: usize = 12 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default)]
pub struct LogTailOptions {
    /// [`ROTATED_LOG_TAIL_DEFAULT_MAX_BYTES`] when left out.
    pub max_bytes: Option<usize>,
    pub since_ms: Option<i64>,
    /// Minimum number of existing files to read before any stop rule applies.
    /// Defaults to 2 (current + newest rotation) so a turn whose start rotated
    /// out is still paired with its terminal event — the whole reason the
    /// unbounded reader existed.
    pub min_files: Option<usize>,
}

/// The retained parts of a rotated structured log, oldest first: walks the
/// rotations NEWEST-first and stops as soon as `max_bytes` is covered (or, with
/// `since_ms`, as soon as the files read reach back past that instant).
///
/// Callers that only care about recent activity (boot recovery) must use this:
/// an unbounded reader parsed all retained rotations — 62 MB / ~165k events on
/// a busy instance — to answer a question about the last few hours.
async fn rotated_log_file_tail(file_path: &str, options: LogTailOptions) -> Res<Vec<String>> {
    let max_bytes = options.max_bytes.unwrap_or(ROTATED_LOG_TAIL_DEFAULT_MAX_BYTES);
    let min_files = options.min_files.unwrap_or(2);
    let rotations = (1..=DEFAULT_ROTATE_OPTIONS.keep_count).map(|index| format!("{file_path}.{index}"));
    let (mut parts, mut bytes) = (Vec::new(), 0);
    for candidate in std::iter::once(file_path.to_owned()).chain(rotations) {
        let Some(content) = fs::optional(fs::read_text(&candidate).await)? else { continue };
        bytes += content.len();
        parts.push(content);
        if parts.len() < min_files {
            continue;
        }
        // Coverage BEFORE budget: stopping on bytes first meant a busy instance
        // could return a window shorter than `since_ms`, so a long turn whose
        // start record had rotated into .2+ looked idle. The byte budget only
        // applies when no window was requested.
        let enough = match options.since_ms {
            Some(since_ms) => parts.last().is_some_and(|content| reaches_back(content, since_ms)),
            None => bytes >= max_bytes,
        };
        if enough {
            break;
        }
    }
    parts.reverse();
    Ok(parts)
}

/// The text of the recent rotations, oldest first; `None` when no file exists
/// yet.
pub async fn read_rotated_log_file_tail(file_path: &str, options: LogTailOptions) -> Res<Option<String>> {
    let parts = rotated_log_file_tail(file_path, options).await?;
    Ok((!parts.is_empty()).then(|| parts.join("\n")))
}

/// True when this log chunk's earliest event is at or before `since_ms`. Only
/// the first line that is not empty counts, readable or not.
fn reaches_back(content: &str, since_ms: i64) -> bool {
    let Some(line) = content.split('\n').map(trim).find(|line| !line.is_empty()) else { return false };
    let parsed = json::parse(line).ok();
    let timestamp = parsed.as_ref().and_then(|event| event.get("timestamp")).and_then(Value::as_str);
    timestamp.and_then(time::parse).is_some_and(|ms| ms <= since_ms)
}

/// How far back boot recovery looks for unpaired turns.
pub const CORE_PENDING_TURN_LOOKBACK_MS: i64 = 6 * 60 * 60_000;

/// Writes a terminal event for every accepted input without one and returns
/// how many there were. A turn accepted just before a 10 MB rotation has its
/// `input.received` in a rotated file while its terminal event (if any) lands
/// in the current file, so the retained files are paired together.
pub async fn recover_interrupted_core_turns(state_dir: &str, instance_name: &str) -> Res<usize> {
    let options = LogTailOptions { since_ms: Some(now_ms() - CORE_PENDING_TURN_LOOKBACK_MS), ..LogTailOptions::default() };
    let parts = rotated_log_file_tail(&resolve_timeline_log_path(state_dir), options).await?;
    if parts.is_empty() {
        return Ok(0);
    }
    // Megabytes of JSON: the other work of the Bot goes on meanwhile.
    let interrupted = blocking(move || interrupted_inputs(parts)).await?;
    let recovered = interrupted.len();
    for event in interrupted {
        let mut metadata = copy_core_timeline_metadata(event.metadata.as_ref());
        metadata.insert("phase".to_owned(), "startup-recovery".into());
        if let Some(accepted_at) = event.timestamp {
            metadata.insert("acceptedAt".to_owned(), accepted_at.into());
        }
        let closed = TimelineEvent {
            instance_name: Some(instance_name.to_owned()),
            channel: event.channel,
            chat_id: event.chat_id,
            user_id: event.user_id,
            conversation_key: event.conversation_key,
            outcome: Some("interrupted".to_owned()),
            detail: Some("service restarted before accepted turn reached a terminal state".to_owned()),
            metadata: Some(metadata),
            ..TimelineEvent::new(TimelineEventType::TurnCompleted)
        };
        append_timeline_event_best_effort(state_dir, closed, "Lark interrupted turn recovery timeline event").await;
    }
    Ok(recovered)
}

/// Whether a log line can matter for the pairing. Everything else, by far most
/// of the log, is not parsed at all. Both backgrounds write these names
/// literally.
fn may_open_or_close_a_turn(line: &str) -> bool {
    ["input.received", "turn.completed", "command.handled"].iter().any(|name| line.contains(name))
}

/// The open inputs of each conversation with their message ids, oldest first.
type Pending = IndexMap<String, Vec<(String, TimelineEvent)>>;

fn interrupted_inputs(parts: Vec<String>) -> Vec<TimelineEvent> {
    let mut pending = Pending::new();
    let mut terminal_message_ids = HashSet::new();
    for part in parts {
        let relevant: Vec<&str> = part.split('\n').filter(|line| may_open_or_close_a_turn(line)).collect();
        for event in parse_timeline_events(&relevant.join("\n")) {
            pair(event, &mut pending, &mut terminal_message_ids);
        }
    }
    let mut seen = HashSet::new();
    let unfinished = pending.into_values().flatten().filter(|(id, _)| !terminal_message_ids.contains(id) && seen.insert(id.clone()));
    unfinished.map(|(_, event)| event).collect()
}

fn pair(event: TimelineEvent, pending: &mut Pending, terminal_message_ids: &mut HashSet<String>) {
    if !matches!(event.channel, Some(TimelineChannel::Lark | TimelineChannel::Gateway)) {
        return;
    }
    let message_id = core_message_id(&event).map(str::to_owned);
    let key = event.conversation_key.as_deref().unwrap_or("");
    match (event.kind, message_id) {
        (TimelineEventType::InputReceived, Some(id)) => pending.entry(key.to_owned()).or_default().push((id, event)),
        (TimelineEventType::TurnCompleted | TimelineEventType::CommandHandled, message_id) => {
            let mut closed = None;
            if let Some(inputs) = pending.get_mut(key) {
                let position = match &message_id {
                    Some(id) => inputs.iter().position(|(open, _)| open == id),
                    // Older command timeline events did not include larkMessageId.
                    // They still complete the oldest pending input in the same
                    // conversation.
                    None => (!inputs.is_empty()).then_some(0),
                };
                closed = position.map(|index| inputs.remove(index).0);
                if inputs.is_empty() {
                    pending.shift_remove(key);
                }
            }
            terminal_message_ids.extend(message_id.or(closed));
        }
        _ => {}
    }
}

fn core_message_id(event: &TimelineEvent) -> Option<&str> {
    let metadata = event.metadata.as_ref()?;
    let present = |key: &str| metadata.get(key).filter(|value| !value.is_null());
    present("larkMessageId").or_else(|| present("messageId"))?.as_str().filter(|id| !trim(id).is_empty())
}

fn copy_core_timeline_metadata(metadata: Option<&Map<String, Value>>) -> Map<String, Value> {
    ["sourceChatId", "larkChatId", "larkMessageId", "bridgeChatType", "messageId", "attachments"]
        .iter()
        .filter_map(|key| Some(((*key).to_owned(), metadata?.get(*key)?.clone())))
        .collect()
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
